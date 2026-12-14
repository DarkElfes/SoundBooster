//! SoundBoosterSvc service (LocalSystem):
//! - owns the shared memory with parameters (survives audio service restarts);
//! - every few seconds checks output devices and adds our effect to new ones.

use crate::install;
use booster_core::shared::SharedParams;
use booster_core::{diag, SERVICE_NAME};
use std::sync::atomic::Ordering::Relaxed;
use std::ffi::OsString;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

define_windows_service!(ffi_service_main, service_main);

pub fn run_dispatcher() -> windows_service::Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
}

fn service_main(_args: Vec<OsString>) {
    let _ = run();
}

fn status(state: ServiceState) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    }
}

fn run() -> windows_service::Result<()> {
    let (tx, rx) = mpsc::channel::<()>();
    let handle = service_control_handler::register(SERVICE_NAME, move |ctrl| match ctrl {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    handle.set_service_status(status(ServiceState::Running))?;

    // while the service is alive, boost parameters persist
    let shared = SharedParams::create_or_open().ok();
    install::enable_privileges();

    // safety valve: at most 3 audio restarts per 10 minutes
    let mut restarts: Vec<Instant> = Vec::new();
    let mut tick: u64 = 0;
    // crash protection: the APO records the audiodg.exe PID; if it changes often,
    // audiodg is crashing and restarting, so remove the effect and restore audio
    let mut host_pids: Vec<Instant> = Vec::new();
    let mut last_pid = shared.as_ref().map(|s| s.params().diag[diag::HOST_PID].load(Relaxed)).unwrap_or(0);
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if install::safe_mode() {
            continue;
        }
        if let Some(sh) = &shared {
            let pid = sh.params().diag[diag::HOST_PID].load(Relaxed);
            if pid != 0 && pid != last_pid {
                last_pid = pid;
                host_pids.push(Instant::now());
            }
            host_pids.retain(|t| t.elapsed() < Duration::from_secs(60));
            if host_pids.len() >= 4 {
                host_pids.clear();
                let _ = install::enter_safe_mode();
                continue;
            }
        }
        tick += 1;
        if !tick.is_multiple_of(3) {
            continue; // devices are checked every 3 s
        }
        let Ok(changed) = install::configure_endpoints() else { continue };
        if changed.iter().any(|e| e.active) {
            restarts.retain(|t| t.elapsed() < Duration::from_secs(600));
            if restarts.len() < 3 {
                restarts.push(Instant::now());
                let _ = install::restart_audio();
            }
        }
    }

    handle.set_service_status(status(ServiceState::Stopped))?;
    Ok(())
}

//! Встановлення/видалення APO в систему (потребує прав адміністратора).
//!
//! Що робиться:
//! 1. файли → %ProgramFiles%\SoundBooster (exe + APO-DLL, вшита в exe);
//! 2. реєстрація COM-класу та APO в HKLM\SOFTWARE\Classes;
//! 3. для кожного пристрою виводу в FxProperties додається наш Endpoint Effect (EFX).
//!    Попереднє значення (якщо було) зберігається в HKLM\SOFTWARE\SoundBooster\Backup;
//! 4. служба SoundBoosterSvc (SYSTEM) — підхоплює нові пристрої автоматично;
//! 5. перезапуск служби звуку Windows, щоб ефект завантажився.

use booster_core::{APO_CLSID_STR, APO_DLL_NAME, APP_EXE_NAME, APP_NAME, HKLM_KEY, SERVICE_NAME};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, REG_OPTION_BACKUP_RESTORE,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_service::service::{
    ServiceAccess, ServiceErrorControl, ServiceInfo, ServiceStartType, ServiceState, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use winreg::enums::*;
use winreg::{RegKey, RegValue};

const RENDER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";
/// PKEY_FX_EndpointEffectClsid
const FX_EFX: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7";
/// PKEY_EFX_ProcessingModes_Supported_For_Streaming
const FX_EFX_MODES: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},7";
/// AUDIO_SIGNALPROCESSINGMODE_DEFAULT
const MODE_DEFAULT: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";
const APO_REG: &str = r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects";
const CLSID_REG: &str = r"SOFTWARE\Classes\CLSID";
const UNINSTALL_REG: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\SoundBooster";
/// IID_IAudioProcessingObject
const IID_APO: &str = "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}";

static EMBEDDED_APO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/apo.dll"));

type Res<T> = Result<T, String>;

fn err<E: std::fmt::Display>(ctx: &str) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{ctx}: {e}")
}

// ------------------------------------------------------------ привілеї та реєстр

/// SeBackup/SeRestore дозволяють писати в ключі аудіопристроїв, якими володіє TrustedInstaller.
pub fn enable_privileges() {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        for name in ["SeBackupPrivilege", "SeRestorePrivilege", "SeTakeOwnershipPrivilege"] {
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let mut luid = LUID::default();
            if LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(wide.as_ptr()), &mut luid).is_ok() {
                let tp = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
                };
                let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(token);
    }
}

/// Відкриває/створює ключ HKLM у режимі backup/restore (в обхід ACL, потрібні привілеї).
fn hklm_backup(path: &str) -> Res<RegKey> {
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut h = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(wide.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_BACKUP_RESTORE,
            KEY_ALL_ACCESS,
            None,
            &mut h,
            None,
        )
        .ok()
        .map_err(|e| format!("реєстр {path}: {e}"))?;
    }
    Ok(RegKey::predef(h.0 as _))
}

fn hklm() -> RegKey {
    RegKey::predef(HKEY_LOCAL_MACHINE.0 as _)
}

fn multi_sz(items: &[&str]) -> RegValue {
    let mut bytes = Vec::new();
    for s in items {
        for u in s.encode_utf16().chain(Some(0)) {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);
    RegValue { bytes, vtype: REG_MULTI_SZ }
}

// ------------------------------------------------------------ стан

pub fn install_dir() -> PathBuf {
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| r"C:\Program Files".into());
    pf.join("SoundBooster")
}

pub fn installed_exe() -> PathBuf {
    install_dir().join(APP_EXE_NAME)
}

/// Встановлено, якщо зареєстровано APO і є запис про встановлення.
pub fn is_installed() -> bool {
    let apo = hklm().open_subkey(format!(r"{APO_REG}\{APO_CLSID_STR}")).is_ok();
    let dir: Option<String> = hklm().open_subkey(HKLM_KEY).and_then(|k| k.get_value("InstallDir")).ok();
    apo && dir.map(|d| Path::new(&d).join(APO_DLL_NAME).exists()).unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct Endpoint {
    pub id: String,
    pub active: bool,
}

fn endpoints() -> Res<Vec<Endpoint>> {
    let render = hklm().open_subkey(RENDER).map_err(err("MMDevices\\Audio\\Render"))?;
    Ok(render
        .enum_keys()
        .filter_map(Result::ok)
        .map(|id| {
            let state: u32 = render.open_subkey(&id).and_then(|k| k.get_value("DeviceState")).unwrap_or(0);
            Endpoint { id, active: state == 1 }
        })
        .collect())
}

/// Чи стоїть наш ефект на пристрої (читання доступне без прав адміністратора).
pub fn endpoint_has_apo(id: &str) -> bool {
    hklm()
        .open_subkey(format!(r"{RENDER}\{id}\FxProperties"))
        .and_then(|k| k.get_value::<String, _>(FX_EFX))
        .map(|v| v.eq_ignore_ascii_case(APO_CLSID_STR))
        .unwrap_or(false)
}

// ------------------------------------------------------------ пристрої

/// Додає наш EFX на всі пристрої виводу, де його ще немає. Повертає змінені пристрої.
pub fn configure_endpoints() -> Res<Vec<Endpoint>> {
    let mut changed = Vec::new();
    for ep in endpoints()? {
        if endpoint_has_apo(&ep.id) {
            continue;
        }
        let fx = hklm_backup(&format!(r"{RENDER}\{}\FxProperties", ep.id))?;

        // резервна копія того, що стояло в слоті EFX (лише перший раз)
        let backup_path = format!(r"{HKLM_KEY}\Backup\{}", ep.id);
        if hklm().open_subkey(&backup_path).is_err() {
            let b = hklm_backup(&backup_path)?;
            match fx.get_raw_value(FX_EFX) {
                Ok(v) => b.set_raw_value("efx", &v).map_err(err("backup"))?,
                Err(_) => b.set_value("efx_absent", &1u32).map_err(err("backup"))?,
            }
            if let Ok(v) = fx.get_raw_value(FX_EFX_MODES) {
                b.set_raw_value("efx_modes", &v).map_err(err("backup"))?;
            }
        }

        fx.set_value(FX_EFX, &APO_CLSID_STR).map_err(err("FxProperties"))?;
        fx.set_raw_value(FX_EFX_MODES, &multi_sz(&[MODE_DEFAULT])).map_err(err("FxProperties"))?;
        changed.push(ep);
    }
    Ok(changed)
}

/// Захисний режим: служба вимкнула ефект після збоїв audiodg.exe.
/// Поки він увімкнений, ефект не додається на пристрої; скидається повторним встановленням.
pub fn safe_mode() -> bool {
    hklm().open_subkey(HKLM_KEY).and_then(|k| k.get_value::<u32, _>("SafeMode")).unwrap_or(0) != 0
}

fn set_safe_mode(on: bool) -> Res<()> {
    let k = hklm_backup(HKLM_KEY)?;
    if on {
        k.set_value("SafeMode", &1u32).map_err(err("SafeMode"))
    } else {
        let _ = k.delete_value("SafeMode");
        Ok(())
    }
}

/// Аварійне вимкнення: прибрати ефект з усіх пристроїв і перезапустити звук.
pub fn enter_safe_mode() -> Res<()> {
    set_safe_mode(true)?;
    unconfigure_endpoints()?;
    restart_audio()
}

/// Прибирає наш EFX і повертає те, що було до встановлення.
fn unconfigure_endpoints() -> Res<()> {
    for ep in endpoints()? {
        let backup_path = format!(r"{HKLM_KEY}\Backup\{}", ep.id);
        let backup = hklm().open_subkey(&backup_path).ok();
        if endpoint_has_apo(&ep.id) {
            let fx = hklm_backup(&format!(r"{RENDER}\{}\FxProperties", ep.id))?;
            match backup.as_ref().and_then(|b| b.get_raw_value("efx").ok()) {
                Some(v) => fx.set_raw_value(FX_EFX, &v).map_err(err("restore"))?,
                None => {
                    let _ = fx.delete_value(FX_EFX);
                }
            }
            match backup.as_ref().and_then(|b| b.get_raw_value("efx_modes").ok()) {
                Some(v) => fx.set_raw_value(FX_EFX_MODES, &v).map_err(err("restore"))?,
                None => {
                    let _ = fx.delete_value(FX_EFX_MODES);
                }
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------ файли та COM

fn write_files(dir: &Path) -> Res<()> {
    std::fs::create_dir_all(dir).map_err(err("створення папки"))?;

    // APO-DLL: з exe (вшита) або поруч з exe
    let dll_bytes = if !EMBEDDED_APO.is_empty() {
        EMBEDDED_APO.to_vec()
    } else {
        let near = std::env::current_exe().map_err(err("exe"))?.with_file_name(APO_DLL_NAME);
        std::fs::read(&near).map_err(err("SoundBoosterApo.dll не знайдено"))?
    };
    let dll = dir.join(APO_DLL_NAME);
    if std::fs::write(&dll, &dll_bytes).is_err() {
        // стара DLL завантажена в audiodg.exe — перейменовуємо (це дозволено) і пишемо нову
        let old = dir.join(format!("{APO_DLL_NAME}.{}.old", std::process::id()));
        std::fs::rename(&dll, &old).map_err(err("заміна DLL"))?;
        std::fs::write(&dll, &dll_bytes).map_err(err("запис DLL"))?;
    }
    // прибираємо старі копії, які вже ніхто не тримає
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".old") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    let me = std::env::current_exe().map_err(err("exe"))?;
    let target = dir.join(APP_EXE_NAME);
    if !same_file(&me, &target) && std::fs::copy(&me, &target).is_err() {
        // старий трей-застосунок ще запущений із Program Files — перейменовуємо його exe
        // (Windows це дозволяє для запущених файлів) і кладемо новий
        let old = dir.join(format!("{APP_EXE_NAME}.{}.old", std::process::id()));
        std::fs::rename(&target, &old).map_err(err("заміна exe"))?;
        std::fs::copy(&me, &target).map_err(err("копіювання exe"))?;
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn register_com(dir: &Path) -> Res<()> {
    let dll = dir.join(APO_DLL_NAME).to_string_lossy().into_owned();

    let clsid = hklm_backup(&format!(r"{CLSID_REG}\{APO_CLSID_STR}"))?;
    clsid.set_value("", &format!("{APP_NAME} APO")).map_err(err("CLSID"))?;
    let inproc = hklm_backup(&format!(r"{CLSID_REG}\{APO_CLSID_STR}\InprocServer32"))?;
    inproc.set_value("", &dll).map_err(err("InprocServer32"))?;
    inproc.set_value("ThreadingModel", &"Both").map_err(err("InprocServer32"))?;

    let apo = hklm_backup(&format!(r"{APO_REG}\{APO_CLSID_STR}"))?;
    let set = |n: &str, v: u32| apo.set_value(n, &v).map_err(err("APO"));
    apo.set_value("FriendlyName", &APP_NAME).map_err(err("APO"))?;
    apo.set_value("Copyright", &"Sound Booster").map_err(err("APO"))?;
    set("MajorVersion", 1)?;
    set("MinorVersion", 0)?;
    set("Flags", 0x0F)?; // INPLACE | SAMPLESPERFRAME/FRAMESPERSECOND/BITSPERSAMPLE_MUST_MATCH
    set("MinInputConnections", 1)?;
    set("MaxInputConnections", 1)?;
    set("MinOutputConnections", 1)?;
    set("MaxOutputConnections", 1)?;
    set("MaxInstances", u32::MAX)?;
    set("NumAPOInterfaces", 1)?;
    apo.set_value("APOInterface0", &IID_APO).map_err(err("APO"))?;
    Ok(())
}

fn register_uninstall(dir: &Path) -> Res<()> {
    let exe = dir.join(APP_EXE_NAME).to_string_lossy().into_owned();
    let k = hklm_backup(UNINSTALL_REG)?;
    k.set_value("DisplayName", &APP_NAME).map_err(err("Uninstall"))?;
    k.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION")).map_err(err("Uninstall"))?;
    k.set_value("Publisher", &"Sound Booster").map_err(err("Uninstall"))?;
    k.set_value("DisplayIcon", &exe).map_err(err("Uninstall"))?;
    k.set_value("InstallLocation", &dir.to_string_lossy().into_owned()).map_err(err("Uninstall"))?;
    k.set_value("UninstallString", &format!("\"{exe}\" --uninstall")).map_err(err("Uninstall"))?;
    k.set_value("NoModify", &1u32).map_err(err("Uninstall"))?;
    k.set_value("NoRepair", &1u32).map_err(err("Uninstall"))?;

    let me = hklm_backup(HKLM_KEY)?;
    me.set_value("InstallDir", &dir.to_string_lossy().into_owned()).map_err(err("SoundBooster"))?;
    Ok(())
}

// ------------------------------------------------------------ служби

fn wait_state(svc: &windows_service::service::Service, want: ServiceState, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        match svc.query_status() {
            Ok(s) if s.current_state == want => return true,
            Err(_) => return false,
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    false
}

fn stop_our_service() {
    let Ok(mgr) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT) else { return };
    if let Ok(svc) = mgr.open_service(SERVICE_NAME, ServiceAccess::STOP | ServiceAccess::QUERY_STATUS) {
        let _ = svc.stop();
        wait_state(&svc, ServiceState::Stopped, Duration::from_secs(10));
    }
}

fn install_service(dir: &Path) -> Res<()> {
    let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)
        .map_err(err("диспетчер служб"))?;
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(format!("{APP_NAME} Service")),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: dir.join(APP_EXE_NAME),
        launch_arguments: vec![OsString::from("--service")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP | ServiceAccess::CHANGE_CONFIG;
    let svc = match mgr.open_service(SERVICE_NAME, access) {
        Ok(svc) => {
            svc.change_config(&info).map_err(err("оновлення служби"))?;
            svc
        }
        Err(_) => mgr.create_service(&info, access).map_err(err("створення служби"))?,
    };
    let _ = svc.set_description("Додає ефект Sound Booster на нові аудіопристрої та зберігає параметри підсилення.");
    if !matches!(svc.query_status().map(|s| s.current_state), Ok(ServiceState::Running)) {
        svc.start::<&str>(&[]).map_err(err("запуск служби"))?;
    }
    Ok(())
}

fn remove_service() {
    let Ok(mgr) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT) else { return };
    if let Ok(svc) = mgr.open_service(SERVICE_NAME, ServiceAccess::STOP | ServiceAccess::QUERY_STATUS | ServiceAccess::DELETE) {
        let _ = svc.stop();
        wait_state(&svc, ServiceState::Stopped, Duration::from_secs(10));
        let _ = svc.delete();
    }
}

/// Перезапуск аудіостеку Windows, щоб audiodg.exe завантажив нові ефекти.
///
/// Налаштування FxProperties кешує служба AudioEndpointBuilder, тому перезапуску
/// лише Audiosrv недостатньо: зупиняємо Audiosrv → AudioEndpointBuilder,
/// потім запускаємо у зворотному порядку.
pub fn restart_audio() -> Res<()> {
    let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(err("диспетчер служб"))?;
    let access = ServiceAccess::STOP | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
    let audio = mgr.open_service("Audiosrv", access).map_err(err("Audiosrv"))?;
    let builder = mgr.open_service("AudioEndpointBuilder", access).map_err(err("AudioEndpointBuilder"))?;

    let _ = audio.stop();
    wait_state(&audio, ServiceState::Stopped, Duration::from_secs(15));
    let _ = builder.stop();
    wait_state(&builder, ServiceState::Stopped, Duration::from_secs(15));

    // запуск може бути вже ініційовано самою системою — помилку start() ігноруємо
    let _ = builder.start::<&str>(&[]);
    let builder_ok = wait_state(&builder, ServiceState::Running, Duration::from_secs(20));
    let _ = audio.start::<&str>(&[]);
    let audio_ok = wait_state(&audio, ServiceState::Running, Duration::from_secs(20));
    match (builder_ok, audio_ok) {
        (true, true) => Ok(()),
        (false, _) => Err("служба AudioEndpointBuilder не запустилася після перезапуску".into()),
        (_, false) => Err("служба звуку не запустилася після перезапуску".into()),
    }
}

// ------------------------------------------------------------ публічні дії

pub fn install() -> Res<()> {
    enable_privileges();
    prepare_log_dir();
    let dir = install_dir();
    stop_our_service(); // інакше exe служби заблоковано
    write_files(&dir)?;
    register_com(&dir)?;
    register_uninstall(&dir)?;
    set_safe_mode(false)?;
    configure_endpoints()?;
    install_service(&dir)?;
    restart_audio()?;
    Ok(())
}

pub fn uninstall() -> Res<()> {
    enable_privileges();
    remove_service();
    unconfigure_endpoints()?;
    let _ = hklm().delete_subkey_all(format!(r"{APO_REG}\{APO_CLSID_STR}"));
    let _ = hklm().delete_subkey_all(format!(r"{CLSID_REG}\{APO_CLSID_STR}"));
    let _ = hklm().delete_subkey_all(UNINSTALL_REG);
    let _ = hklm().delete_subkey_all(HKLM_KEY);
    let _ = crate::settings::apply_autostart(false);
    restart_audio()?; // audiodg відпускає DLL

    // файли: DLL вже вільна; exe може бути запущеним — видаляємо через cmd з паузою
    let dir = install_dir();
    let _ = std::fs::remove_file(dir.join(APO_DLL_NAME));
    let cmd = format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("cmd").args(["/C", &cmd]).creation_flags(0x0800_0000).spawn();
    Ok(())
}

/// Папка журналу APO: audiodg.exe (LOCAL SERVICE) має право в ній писати.
fn prepare_log_dir() {
    use std::os::windows::process::CommandExt;
    let dir = booster_core::LOG_DIR;
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::remove_file(Path::new(dir).join("apo.log")); // свіжий журнал після встановлення
    let _ = std::process::Command::new("icacls")
        .args([dir, "/grant", "*S-1-1-0:(OI)(CI)M", "/grant", "*S-1-5-19:(OI)(CI)M", "/Q"])
        .creation_flags(0x0800_0000)
        .status();
}

/// Вшита в цей exe DLL відрізняється від встановленої (потрібне оновлення).
pub fn update_available() -> bool {
    if EMBEDDED_APO.is_empty() {
        return false;
    }
    match std::fs::read(install_dir().join(APO_DLL_NAME)) {
        Ok(installed) => installed != EMBEDDED_APO,
        Err(_) => true,
    }
}

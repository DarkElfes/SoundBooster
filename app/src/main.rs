#![windows_subsystem = "windows"]

extern crate native_windows_gui as nwg;

mod gfx;
mod glyph;
mod hotkeys;
mod icon;
mod install;
mod service;
mod settings;
mod ui;

use booster_core::APP_NAME;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, IDYES};

fn msg(text: &str, flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(APP_NAME), flags) == IDYES }
}

fn single_instance(wait: bool) -> Option<HANDLE> {
    // right after installation the previous instance holds the mutex for a few more ms
    for _ in 0..if wait { 50 } else { 1 } {
        let h = unsafe { CreateMutexW(None, true, w!("Local\\SoundBooster.SingleInstance")) }.ok()?;
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            return Some(h);
        }
        unsafe {
            let _ = CloseHandle(h);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);

    if has("--service") {
        let _ = service::run_dispatcher();
        return;
    }
    if has("--install") {
        // launched elevated from the tray app
        if let Err(e) = install::install() {
            msg(&format!("Failed to install the audio effect:\n\n{e}"), MB_OK | MB_ICONERROR);
            std::process::exit(1);
        }
        return;
    }
    if has("--uninstall") {
        if !has("--quiet")
            && !msg("Remove Sound Booster from the system?\nAudio devices will be restored to their original settings.", MB_YESNO | MB_ICONQUESTION)
        {
            return;
        }
        match install::uninstall() {
            Ok(()) => {
                if !has("--quiet") {
                    msg("Sound Booster has been removed.", MB_OK | MB_ICONINFORMATION);
                }
            }
            Err(e) => {
                msg(&format!("Error while uninstalling:\n\n{e}"), MB_OK | MB_ICONERROR);
                std::process::exit(1);
            }
        }
        return;
    }

    // --preview: show the windows without changing anything in the system (UI development)
    let preview = has("--preview") || has("--preview-offscreen");
    let _mutex = if preview { None } else { Some(single_instance(has("--after-install"))) };
    if matches!(_mutex, Some(None)) {
        return;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    nwg::init().expect("Failed to initialize the GUI");
    let mut font = nwg::Font::default();
    if nwg::Font::builder().family("Segoe UI").size(16).build(&mut font).is_ok() {
        let _ = nwg::Font::set_global_default(Some(font));
    }

    let app = ui::App::build(preview, has("--preview-offscreen")).expect("Failed to create windows");
    if app.should_quit() {
        return;
    }
    nwg::dispatch_thread_events();
    drop(app);
    let _ = PCWSTR::null();
}

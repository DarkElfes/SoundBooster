#![windows_subsystem = "windows"]

extern crate native_windows_gui as nwg;

mod gfx;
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
    // після встановлення попередній екземпляр ще кілька мс тримає м'ютекс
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
        // запускається з правами адміністратора з трей-програми
        if let Err(e) = install::install() {
            msg(&format!("Не вдалося встановити аудіоефект:\n\n{e}"), MB_OK | MB_ICONERROR);
            std::process::exit(1);
        }
        return;
    }
    if has("--uninstall") {
        if !has("--quiet")
            && !msg("Видалити Sound Booster із системи?\nЗвукові пристрої повернуться до початкових налаштувань.", MB_YESNO | MB_ICONQUESTION)
        {
            return;
        }
        match install::uninstall() {
            Ok(()) => {
                if !has("--quiet") {
                    msg("Sound Booster видалено.", MB_OK | MB_ICONINFORMATION);
                }
            }
            Err(e) => {
                msg(&format!("Помилка під час видалення:\n\n{e}"), MB_OK | MB_ICONERROR);
                std::process::exit(1);
            }
        }
        return;
    }

    // --preview: показати вікна без жодних змін у системі (розробка інтерфейсу)
    let preview = has("--preview") || has("--preview-offscreen");
    let _mutex = if preview { None } else { Some(single_instance(has("--after-install"))) };
    if matches!(_mutex, Some(None)) {
        return;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    nwg::init().expect("Не вдалося ініціалізувати GUI");
    let mut font = nwg::Font::default();
    if nwg::Font::builder().family("Segoe UI").size(16).build(&mut font).is_ok() {
        let _ = nwg::Font::set_global_default(Some(font));
    }

    let app = ui::App::build(preview, has("--preview-offscreen")).expect("Не вдалося створити вікна");
    if app.should_quit() {
        return;
    }
    nwg::dispatch_thread_events();
    drop(app);
    let _ = PCWSTR::null();
}

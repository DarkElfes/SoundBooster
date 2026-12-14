//! Інтерфейс: іконка в треї, меню, спливаюче вікно зі слайдером, OSD, налаштування.
//! Сам звук обробляє APO в audiodg.exe — тут лише керування через спільну пам'ять.

use crate::settings::{self, Settings};
use crate::{hotkeys, icon, install};
use booster_core::dsp::BoostMode;
use booster_core::shared::SharedParams;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::*;

const HK_UP: i32 = 1;
const HK_DOWN: i32 = 2;
const HK_TOGGLE: i32 = 3;
const PRESETS: [u32; 8] = [100, 150, 200, 300, 500, 700, 850, 1000];
const MIN_LEVEL: u32 = 100;
const MAX_LEVEL: u32 = 1000;
const APP: &str = "Sound Booster";

struct State {
    s: Settings,
    shared: Option<SharedParams>,
    icon: HICON,
    status: String,
    popup_hidden_at: Instant,
    osd_until: Option<Instant>,
    save_at: Option<Instant>,
    next_status: Instant,
    last_heartbeat: u64,
    exiting: bool,
}

#[derive(Default)]
pub struct App {
    host: nwg::Window,
    tray: nwg::TrayNotification,
    timer: nwg::AnimationTimer,

    menu: nwg::Menu,
    mi_enabled: nwg::MenuItem,
    mi_levels_menu: nwg::Menu,
    mi_levels: Vec<nwg::MenuItem>,
    mi_modes_menu: nwg::Menu,
    mi_modes: Vec<nwg::MenuItem>,
    mi_settings: nwg::MenuItem,
    mi_sound: nwg::MenuItem,
    mi_reinstall: nwg::MenuItem,
    mi_uninstall: nwg::MenuItem,
    mi_exit: nwg::MenuItem,
    seps: Vec<nwg::MenuSeparator>,

    font_big: nwg::Font,
    font_title: nwg::Font,
    font_small: nwg::Font,

    popup: nwg::Window,
    p_labels: Vec<nwg::Label>,
    p_value: nwg::Label,
    p_status: nwg::Label,
    p_gr: nwg::Label,
    p_slider: nwg::TrackBar,
    p_meter: nwg::ProgressBar,
    p_enabled: nwg::CheckBox,
    p_settings: nwg::Button,

    osd: nwg::Window,
    osd_label: nwg::Label,

    sw: nwg::Window,
    sw_labels: Vec<nwg::Label>,
    sw_mode: nwg::ComboBox<String>,
    sw_step: nwg::TextInput,
    sw_hk_up: nwg::TextInput,
    sw_hk_down: nwg::TextInput,
    sw_hk_toggle: nwg::TextInput,
    sw_autostart: nwg::CheckBox,
    sw_osd: nwg::CheckBox,
    sw_ok: nwg::Button,
    sw_cancel: nwg::Button,

    handlers: RefCell<Vec<nwg::EventHandler>>,
    raw: RefCell<Vec<nwg::RawEventHandler>>,
    st: RefCell<Option<State>>,
    busy: Cell<bool>,
    updating: Cell<bool>,
    quit: Cell<bool>,
}

fn hwnd(h: &nwg::ControlHandle) -> HWND {
    HWND(h.hwnd().map(|p| p as *mut core::ffi::c_void).unwrap_or(std::ptr::null_mut()))
}

fn font(family: &str, size: u32, weight: u32) -> nwg::Font {
    let mut f = nwg::Font::default();
    let _ = nwg::Font::builder().family(family).size(size).weight(weight).build(&mut f);
    f
}

fn checked(c: &nwg::CheckBox) -> bool {
    c.check_state() == nwg::CheckBoxState::Checked
}

fn check_state(v: bool) -> nwg::CheckBoxState {
    if v {
        nwg::CheckBoxState::Checked
    } else {
        nwg::CheckBoxState::Unchecked
    }
}

fn shell_open(file: &str, args: Option<&str>) {
    let a = args.map(HSTRING::from);
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(file),
            a.as_ref().map(|a| PCWSTR(a.as_ptr())).unwrap_or(PCWSTR::null()),
            None,
            SW_SHOWNORMAL,
        );
    }
}

/// Запускає себе з правами адміністратора й чекає завершення. Some(код виходу) або None, якщо UAC скасовано.
fn run_elevated(args: &str) -> Option<u32> {
    let exe = HSTRING::from(std::env::current_exe().ok()?.as_os_str());
    let params = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).ok()?;
        if info.hProcess.is_invalid() {
            return Some(0);
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Some(code)
    }
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        s.chars().take(n - 1).collect::<String>() + "…"
    } else {
        s.to_owned()
    }
}

fn work_area(pt: POINT, primary: bool) -> RECT {
    unsafe {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let flag = if primary { MONITOR_DEFAULTTOPRIMARY } else { MONITOR_DEFAULTTONEAREST };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, flag), &mut mi);
        mi.rcWork
    }
}

fn ask(title: &str, text: &str) -> bool {
    nwg::message(&nwg::MessageParams {
        title,
        content: text,
        buttons: nwg::MessageButtons::YesNo,
        icons: nwg::MessageIcons::Question,
    }) == nwg::MessageChoice::Yes
}

impl App {
    pub fn build() -> Result<Rc<App>, nwg::NwgError> {
        let mut app = App::default();
        let s = Settings::load();

        app.font_big = font("Segoe UI Semibold", 40, 600);
        app.font_title = font("Segoe UI Semibold", 18, 600);
        app.font_small = font("Segoe UI", 14, 400);

        nwg::Window::builder()
            .flags(nwg::WindowFlags::WINDOW)
            .title("SoundBooster.Host")
            .size((10, 10))
            .build(&mut app.host)?;

        let first_icon = icon::make(s.boost_percent, s.enabled);
        let mut ic = nwg::Icon::default();
        ic.handle = first_icon.0 as _;
        nwg::TrayNotification::builder()
            .parent(&app.host)
            .icon(Some(&ic))
            .tip(Some(APP))
            .build(&mut app.tray)?;

        nwg::AnimationTimer::builder()
            .parent(&app.host)
            .interval(Duration::from_millis(33))
            .active(true)
            .build(&mut app.timer)?;

        app.build_menu()?;
        app.build_popup()?;
        app.build_osd()?;
        app.build_settings()?;

        *app.st.borrow_mut() = Some(State {
            s,
            shared: None,
            icon: first_icon,
            status: String::new(),
            popup_hidden_at: Instant::now() - Duration::from_secs(1),
            osd_until: None,
            save_at: None,
            next_status: Instant::now(),
            last_heartbeat: 0,
            exiting: false,
        });

        let app = Rc::new(app);
        app.bind_events()?;

        if !app.ensure_installed() {
            app.quit.set(true);
            app.shutdown();
            return Ok(app);
        }

        let autostart = app.with(|st| st.s.start_with_windows);
        let _ = settings::apply_autostart(autostart);
        app.register_hotkeys();
        app.refresh_status();
        app.update_ui();
        Ok(app)
    }

    pub fn should_quit(&self) -> bool {
        self.quit.get()
    }

    /// Перший запуск: пропонує встановити APO (UAC), а потім перезапускає програму з Program Files.
    fn ensure_installed(&self) -> bool {
        let installed = install::is_installed();
        if installed && !install::update_available() {
            return true;
        }
        let yes = if installed {
            ask(
                APP,
                "Ця версія Sound Booster новіша за встановлену в системі.\n\n\
                 Оновити аудіоефект зараз? (потрібні права адміністратора, звук на секунду зникне)",
            )
        } else {
            ask(
                APP,
                "Щоб підсилювати весь звук Windows, Sound Booster встановлює системний аудіоефект \
                 (APO) на ваші пристрої виводу та невелику службу, яка підхоплює нові пристрої.\n\n\
                 Потрібні права адміністратора, звук на секунду зникне під час перезапуску аудіосервісу.\n\n\
                 Встановити зараз?",
            )
        };
        if installed && !yes {
            return true; // працюємо зі старою версією
        }
        if !yes {
            return false;
        }
        match run_elevated("--install") {
            None => false, // UAC скасовано
            Some(0) => {
                let target = install::installed_exe();
                let me = std::env::current_exe().ok();
                let same = me.and_then(|m| m.canonicalize().ok()) == target.canonicalize().ok();
                if !same {
                    // далі працює копія з Program Files
                    let _ = std::process::Command::new(&target).arg("--after-install").spawn();
                    return false;
                }
                true
            }
            Some(_) => false, // помилку вже показав процес встановлення
        }
    }

    fn build_menu(&mut self) -> Result<(), nwg::NwgError> {
        nwg::Menu::builder().popup(true).parent(&self.host).build(&mut self.menu)?;
        nwg::MenuItem::builder().text("Увімкнено").parent(&self.menu).build(&mut self.mi_enabled)?;
        nwg::Menu::builder().text("Рівень").parent(&self.menu).build(&mut self.mi_levels_menu)?;
        for p in PRESETS {
            let mut item = nwg::MenuItem::default();
            nwg::MenuItem::builder().text(&format!("{p}%")).parent(&self.mi_levels_menu).build(&mut item)?;
            self.mi_levels.push(item);
        }
        nwg::Menu::builder().text("Режим").parent(&self.menu).build(&mut self.mi_modes_menu)?;
        for m in BoostMode::ALL {
            let mut item = nwg::MenuItem::default();
            nwg::MenuItem::builder().text(m.label()).parent(&self.mi_modes_menu).build(&mut item)?;
            self.mi_modes.push(item);
        }
        self.separator()?;
        nwg::MenuItem::builder().text("Налаштування…").parent(&self.menu).build(&mut self.mi_settings)?;
        nwg::MenuItem::builder().text("Звук Windows…").parent(&self.menu).build(&mut self.mi_sound)?;
        nwg::MenuItem::builder().text("Перевстановити аудіоефект…").parent(&self.menu).build(&mut self.mi_reinstall)?;
        nwg::MenuItem::builder().text("Видалити з системи…").parent(&self.menu).build(&mut self.mi_uninstall)?;
        self.separator()?;
        nwg::MenuItem::builder().text("Вихід").parent(&self.menu).build(&mut self.mi_exit)?;
        Ok(())
    }

    fn separator(&mut self) -> Result<(), nwg::NwgError> {
        let mut s = nwg::MenuSeparator::default();
        nwg::MenuSeparator::builder().parent(&self.menu).build(&mut s)?;
        self.seps.push(s);
        Ok(())
    }

    fn popup_label(&mut self, text: &str, pos: (i32, i32), size: (i32, i32), center: bool) -> Result<(), nwg::NwgError> {
        let mut l = nwg::Label::default();
        nwg::Label::builder()
            .text(text)
            .position(pos)
            .size(size)
            .h_align(if center { nwg::HTextAlign::Center } else { nwg::HTextAlign::Left })
            .parent(&self.popup)
            .build(&mut l)?;
        self.p_labels.push(l);
        Ok(())
    }

    fn build_popup(&mut self) -> Result<(), nwg::NwgError> {
        const W: i32 = 200;
        nwg::Window::builder()
            .flags(nwg::WindowFlags::POPUP)
            .ex_flags((WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_DLGMODALFRAME).0)
            .size((W, 370))
            .title(APP)
            .build(&mut self.popup)?;

        self.popup_label(APP, (0, 8), (W, 24), true)?;
        self.popup_label("1000%", (8, 92), (46, 18), false)?;
        self.popup_label("550%", (14, 167), (40, 18), false)?;
        self.popup_label("100%", (14, 242), (40, 18), false)?;
        self.p_labels[0].set_font(Some(&self.font_title));

        nwg::Label::builder()
            .text("200%")
            .position((0, 34))
            .size((W, 50))
            .font(Some(&self.font_big))
            .h_align(nwg::HTextAlign::Center)
            .parent(&self.popup)
            .build(&mut self.p_value)?;

        nwg::TrackBar::builder()
            .flags(
                nwg::TrackBarFlags::VISIBLE
                    | nwg::TrackBarFlags::VERTICAL
                    | nwg::TrackBarFlags::AUTO_TICK
                    | nwg::TrackBarFlags::TICK_RIGHT,
            )
            .range(Some(MIN_LEVEL as usize..MAX_LEVEL as usize))
            .position((56, 86))
            .size((44, 175))
            .parent(&self.popup)
            .build(&mut self.p_slider)?;
        unsafe {
            let h = hwnd(&self.p_slider.handle);
            const TBM_SETRANGEMIN: u32 = 0x0400 + 7;
            const TBM_SETRANGEMAX: u32 = 0x0400 + 8;
            const TBM_SETTICFREQ: u32 = 0x0400 + 20;
            const TBM_SETPAGESIZE: u32 = 0x0400 + 21;
            const TBM_SETLINESIZE: u32 = 0x0400 + 23;
            SendMessageW(h, TBM_SETRANGEMIN, WPARAM(0), LPARAM(MIN_LEVEL as isize));
            SendMessageW(h, TBM_SETRANGEMAX, WPARAM(1), LPARAM(MAX_LEVEL as isize));
            SendMessageW(h, TBM_SETTICFREQ, WPARAM(100), LPARAM(0));
            SendMessageW(h, TBM_SETPAGESIZE, WPARAM(0), LPARAM(100));
            SendMessageW(h, TBM_SETLINESIZE, WPARAM(0), LPARAM(5));
        }

        nwg::ProgressBar::builder()
            .flags(nwg::ProgressBarFlags::VISIBLE | nwg::ProgressBarFlags::VERTICAL)
            .range(0..600)
            .position((130, 94))
            .size((22, 160))
            .parent(&self.popup)
            .build(&mut self.p_meter)?;

        nwg::Label::builder()
            .text("Лімітер: —")
            .position((0, 266))
            .size((W, 18))
            .font(Some(&self.font_small))
            .h_align(nwg::HTextAlign::Center)
            .parent(&self.popup)
            .build(&mut self.p_gr)?;

        nwg::CheckBox::builder()
            .text("Увімкнено")
            .position((16, 288))
            .size((W - 32, 22))
            .parent(&self.popup)
            .build(&mut self.p_enabled)?;

        nwg::Label::builder()
            .text("")
            .position((8, 312))
            .size((W - 16, 18))
            .font(Some(&self.font_small))
            .h_align(nwg::HTextAlign::Center)
            .parent(&self.popup)
            .build(&mut self.p_status)?;

        nwg::Button::builder()
            .text("Налаштування…")
            .position((16, 334))
            .size((W - 32, 28))
            .parent(&self.popup)
            .build(&mut self.p_settings)?;
        Ok(())
    }

    fn build_osd(&mut self) -> Result<(), nwg::NwgError> {
        nwg::Window::builder()
            .flags(nwg::WindowFlags::POPUP)
            .ex_flags((WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED).0)
            .size((280, 70))
            .title("OSD")
            .build(&mut self.osd)?;
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd(&self.osd.handle), COLORREF(0), 225, LWA_ALPHA);
        }
        nwg::Label::builder()
            .text("")
            .position((0, 10))
            .size((280, 50))
            .font(Some(&self.font_big))
            .h_align(nwg::HTextAlign::Center)
            .parent(&self.osd)
            .build(&mut self.osd_label)?;
        Ok(())
    }

    fn build_settings(&mut self) -> Result<(), nwg::NwgError> {
        nwg::Window::builder()
            .flags(nwg::WindowFlags::WINDOW)
            .title("Sound Booster — налаштування")
            .size((480, 340))
            .center(true)
            .build(&mut self.sw)?;

        let rows = ["Режим:", "Крок гарячих клавіш, %:", "Гучніше:", "Тихіше:", "Увімк./вимк.:"];
        let y = |i: usize| 16 + i as i32 * 36;
        for (i, text) in rows.iter().enumerate() {
            let mut l = nwg::Label::default();
            nwg::Label::builder().text(text).position((16, y(i) + 3)).size((180, 22)).parent(&self.sw).build(&mut l)?;
            self.sw_labels.push(l);
        }
        let cx = 200;
        nwg::ComboBox::builder()
            .position((cx, y(0)))
            .size((260, 26))
            .collection(BoostMode::ALL.iter().map(|m| m.label().to_string()).collect())
            .parent(&self.sw)
            .build(&mut self.sw_mode)?;
        nwg::TextInput::builder().position((cx, y(1))).size((80, 24)).parent(&self.sw).build(&mut self.sw_step)?;
        nwg::TextInput::builder().position((cx, y(2))).size((180, 24)).parent(&self.sw).build(&mut self.sw_hk_up)?;
        nwg::TextInput::builder().position((cx, y(3))).size((180, 24)).parent(&self.sw).build(&mut self.sw_hk_down)?;
        nwg::TextInput::builder().position((cx, y(4))).size((180, 24)).parent(&self.sw).build(&mut self.sw_hk_toggle)?;

        nwg::CheckBox::builder()
            .text("Запускати разом з Windows")
            .position((16, y(5)))
            .size((440, 22))
            .parent(&self.sw)
            .build(&mut self.sw_autostart)?;
        nwg::CheckBox::builder()
            .text("Показувати рівень на екрані (OSD) при гарячих клавішах")
            .position((16, y(5) + 26))
            .size((440, 22))
            .parent(&self.sw)
            .build(&mut self.sw_osd)?;

        let mut hint = nwg::Label::default();
        nwg::Label::builder()
            .text("Клавіші: Ctrl+Alt+Up, Shift+Win+F9, Ctrl+Add …  (порожньо = вимкнено)")
            .position((16, y(5) + 56))
            .size((440, 20))
            .font(Some(&self.font_small))
            .parent(&self.sw)
            .build(&mut hint)?;
        self.sw_labels.push(hint);

        nwg::Button::builder().text("OK").position((250, 290)).size((100, 30)).parent(&self.sw).build(&mut self.sw_ok)?;
        nwg::Button::builder()
            .text("Скасувати")
            .position((360, 290))
            .size((100, 30))
            .parent(&self.sw)
            .build(&mut self.sw_cancel)?;
        Ok(())
    }

    fn bind_events(self: &Rc<Self>) -> Result<(), nwg::NwgError> {
        for h in [&self.host.handle, &self.popup.handle, &self.sw.handle] {
            let weak: Weak<App> = Rc::downgrade(self);
            let handler = nwg::full_bind_event_handler(h, move |evt, data, handle| {
                if let Some(app) = weak.upgrade() {
                    app.on_event(evt, &data, handle);
                }
            });
            self.handlers.borrow_mut().push(handler);
        }

        let weak = Rc::downgrade(self);
        let raw = nwg::bind_raw_event_handler(&self.host.handle, 0x10000, move |_h, msg, wparam, _l| {
            if let Some(app) = weak.upgrade() {
                match msg {
                    hotkeys::WM_HOTKEY => app.on_hotkey(wparam as i32),
                    0x0016 /* WM_ENDSESSION */ if wparam != 0 => app.shutdown(),
                    _ => {}
                }
            }
            None
        })?;
        self.raw.borrow_mut().push(raw);

        // спливаюче вікно ховається, щойно втрачає фокус
        let weak = Rc::downgrade(self);
        let raw = nwg::bind_raw_event_handler(&self.popup.handle, 0x10001, move |_h, msg, wparam, _l| {
            if msg == 0x0006 /* WM_ACTIVATE */ && (wparam & 0xFFFF) == 0 {
                if let Some(app) = weak.upgrade() {
                    app.popup.set_visible(false);
                    if let Ok(mut st) = app.st.try_borrow_mut() {
                        if let Some(st) = st.as_mut() {
                            st.popup_hidden_at = Instant::now();
                        }
                    }
                }
            }
            None
        })?;
        self.raw.borrow_mut().push(raw);
        Ok(())
    }

    // ------------------------------------------------------------ стан

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(self.st.borrow_mut().as_mut().expect("state"))
    }

    /// Передає рівень/режим у спільну пам'ять, звідки їх читає APO.
    fn push_params(&self) {
        self.with(|st| {
            if let Some(sh) = &st.shared {
                let fl = if st.s.small_speakers { booster_core::dsp::flags::SMALL_SPEAKERS } else { 0 };
                sh.params().apply(st.s.boost_percent, st.s.enabled && !st.exiting, st.s.mode, fl);
            }
        });
    }

    fn set_level(&self, percent: u32, osd: bool) {
        let p = percent.clamp(MIN_LEVEL, MAX_LEVEL);
        self.with(|st| {
            st.s.boost_percent = p;
            st.save_at = Some(Instant::now() + Duration::from_secs(1));
        });
        self.push_params();
        self.update_ui();
        if osd {
            self.show_osd(&format!("{p}%"));
        }
    }

    fn set_enabled(&self, on: bool, osd: bool) {
        let p = self.with(|st| {
            st.s.enabled = on;
            st.s.save();
            st.s.boost_percent
        });
        self.push_params();
        self.update_ui();
        if osd {
            self.show_osd(&if on { format!("{p}%") } else { "Вимк.".into() });
        }
    }

    fn set_mode(&self, m: BoostMode) {
        self.with(|st| {
            st.s.mode = m;
            st.s.save();
        });
        self.push_params();
        self.update_ui();
    }

    /// Підключення до спільної пам'яті + текст стану ефекту.
    fn refresh_status(&self) {
        let need_connect = self.with(|st| st.shared.is_none());
        if need_connect {
            if let Ok(sh) = SharedParams::open() {
                self.with(|st| st.shared = Some(sh));
                self.push_params();
            }
        }
        let safe = install::safe_mode();
        let status = self.with(|st| match &st.shared {
            _ if safe => "Ефект вимкнено після збою звуку (захист)".to_string(),
            None if !install::is_installed() => "Аудіоефект не встановлено".to_string(),
            None => "Служба Sound Booster не запущена".to_string(),
            Some(sh) => {
                let p = sh.params();
                let hb = p.heartbeat.load(Relaxed);
                let n = p.instances.load(Relaxed);
                let running = hb != st.last_heartbeat;
                st.last_heartbeat = hb;
                let last_lock = p.diag[booster_core::diag::LAST_LOCK].load(Relaxed);
                if running && n > 0 {
                    format!("Ефект активний ({n} пристр.)")
                } else if n > 0 && last_lock != 0 && last_lock & (1 << 16) == 0 {
                    "Формат пристрою не float — без підсилення".to_string()
                } else if n > 0 {
                    "Ефект готовий, немає звуку".to_string()
                } else {
                    use booster_core::diag as d;
                    let c = |i: usize| p.diag[i].load(Relaxed);
                    if c(d::GET_CLASS_OBJECT) == 0 {
                        "Windows не завантажив ефект".to_string()
                    } else if c(d::LOCK_CALLS) == 0 && c(d::IN_FORMAT_REJECTS) + c(d::OUT_FORMAT_REJECTS) > 0 {
                        "Ефект відхилено (формат)".to_string()
                    } else if c(d::LOCK_FAILS) > 0 {
                        "Помилка запуску ефекту".to_string()
                    } else {
                        "Очікування звуку…".to_string()
                    }
                }
            }
        });
        let changed = self.with(|st| {
            let c = st.status != status;
            st.status = status;
            c
        });
        if changed {
            self.update_ui();
        }
    }

    fn update_ui(&self) {
        let (p, en, mode, status) = self.with(|st| (st.s.boost_percent, st.s.enabled, st.s.mode, st.status.clone()));

        let new_icon = icon::make(p, en);
        let mut ic = nwg::Icon::default();
        ic.handle = new_icon.0 as _;
        self.tray.set_icon(&ic);
        let old = self.with(|st| std::mem::replace(&mut st.icon, new_icon));
        icon::destroy(old);

        let state = if en { format!("{p}%") } else { "вимкнено".into() };
        self.tray.set_tip(&short(&format!("{APP}: {state}\n{status}"), 120));

        self.mi_enabled.set_checked(en);
        for (item, lvl) in self.mi_levels.iter().zip(PRESETS) {
            item.set_checked(lvl == p);
        }
        for (item, m) in self.mi_modes.iter().zip(BoostMode::ALL) {
            item.set_checked(m == mode);
        }

        // у вертикального TrackBar мінімум зверху — інвертуємо;
        // TBM_SETPOS без NOTIFY, бо nwg::TrackBar::set_pos шле WM_VSCROLL (рекурсія)
        self.updating.set(true);
        unsafe {
            const TBM_SETPOS: u32 = 0x0400 + 5;
            SendMessageW(hwnd(&self.p_slider.handle), TBM_SETPOS, WPARAM(1), LPARAM((MIN_LEVEL + MAX_LEVEL - p) as isize));
        }
        self.p_value.set_text(&if en { format!("{p}%") } else { "Вимк.".into() });
        self.p_enabled.set_check_state(check_state(en));
        self.p_status.set_text(&short(&status, 34));
        self.updating.set(false);
    }

    fn show_osd(&self, text: &str) {
        if !self.with(|st| st.s.show_osd) {
            return;
        }
        self.osd_label.set_text(text);
        let r = work_area(POINT::default(), true);
        unsafe {
            let h = hwnd(&self.osd.handle);
            let _ = SetWindowPos(h, HWND_TOPMOST, r.left + (r.right - r.left - 280) / 2, r.bottom - 160, 280, 70, SWP_NOACTIVATE);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        self.with(|st| st.osd_until = Some(Instant::now() + Duration::from_millis(1500)));
    }

    fn register_hotkeys(&self) {
        let h = hwnd(&self.host.handle);
        let specs = self.with(|st| {
            [
                (HK_UP, st.s.hotkey_up.clone()),
                (HK_DOWN, st.s.hotkey_down.clone()),
                (HK_TOGGLE, st.s.hotkey_toggle.clone()),
            ]
        });
        let mut failed = Vec::new();
        for (id, spec) in specs {
            hotkeys::unregister(h, id);
            if !spec.trim().is_empty() && !hotkeys::register(h, id, &spec) {
                failed.push(spec);
            }
        }
        if !failed.is_empty() {
            self.tray.show(
                &format!("Не вдалося зареєструвати клавіші (зайняті?): {}", failed.join(", ")),
                Some(APP),
                Some(nwg::TrayNotificationFlags::WARNING_ICON),
                None,
            );
        }
    }

    fn on_hotkey(&self, id: i32) {
        let (p, step, en) = self.with(|st| (st.s.boost_percent, st.s.step, st.s.enabled));
        match id {
            HK_UP => self.set_level(p + step, true),
            HK_DOWN => self.set_level(p.saturating_sub(step), true),
            HK_TOGGLE => self.set_enabled(!en, true),
            _ => {}
        }
    }

    // ------------------------------------------------------------ події

    fn on_event(&self, evt: nwg::Event, data: &nwg::EventData, h: nwg::ControlHandle) {
        use nwg::Event as E;
        match evt {
            E::OnTimerTick if h == self.timer.handle => self.tick(),
            E::OnMousePress(nwg::MousePressEvent::MousePressLeftUp) if h == self.tray.handle => self.toggle_popup(),
            E::OnContextMenu if h == self.tray.handle => self.show_menu(),
            E::OnMenuItemSelected => {
                if h == self.mi_enabled.handle {
                    let en = self.with(|st| st.s.enabled);
                    self.set_enabled(!en, false);
                } else if let Some(i) = self.mi_levels.iter().position(|m| m.handle == h) {
                    self.set_level(PRESETS[i], false);
                } else if let Some(i) = self.mi_modes.iter().position(|m| m.handle == h) {
                    self.set_mode(BoostMode::ALL[i]);
                } else if h == self.mi_settings.handle {
                    self.open_settings();
                } else if h == self.mi_sound.handle {
                    shell_open("control.exe", Some("mmsys.cpl"));
                } else if h == self.mi_reinstall.handle {
                    self.reinstall();
                } else if h == self.mi_uninstall.handle {
                    self.uninstall();
                } else if h == self.mi_exit.handle {
                    self.exit();
                }
            }
            E::OnVerticalScroll if h == self.p_slider.handle && !self.updating.get() => {
                let pos = self.p_slider.pos() as u32;
                self.set_level(MIN_LEVEL + MAX_LEVEL - pos, false);
            }
            E::OnButtonClick => {
                if h == self.p_enabled.handle && !self.updating.get() {
                    self.set_enabled(checked(&self.p_enabled), false);
                } else if h == self.p_settings.handle {
                    self.popup.set_visible(false);
                    self.open_settings();
                } else if h == self.sw_ok.handle {
                    self.apply_settings();
                } else if h == self.sw_cancel.handle {
                    self.sw.set_visible(false);
                }
            }
            E::OnWindowClose if h == self.sw.handle => {
                if let nwg::EventData::OnWindowClose(d) = data {
                    d.close(false);
                }
                self.sw.set_visible(false);
            }
            _ => {}
        }
    }

    fn tick(&self) {
        if self.busy.get() || self.with(|st| st.exiting) {
            return;
        }
        let now = Instant::now();

        if self.popup.visible() {
            let meter = self.with(|st| st.shared.as_ref().map(|s| (s.params().meter_peak.get(), s.params().meter_gr_db.get())));
            let (pk, gr) = meter.unwrap_or((0.0, 0.0));
            let db = if pk > 1e-5 { 20.0 * pk.log10() } else { -60.0 };
            self.p_meter.set_pos(((db + 60.0) * 10.0).clamp(0.0, 600.0) as u32);
            self.p_gr.set_text(&if gr > 0.1 { format!("Лімітер: −{gr:.1} dB") } else { "Лімітер: —".into() });
        }

        let (status_due, save_due, osd_due) = self.with(|st| {
            (
                now >= st.next_status,
                st.save_at.map(|t| now >= t).unwrap_or(false),
                st.osd_until.map(|t| now >= t).unwrap_or(false),
            )
        });
        if status_due {
            self.with(|st| st.next_status = now + Duration::from_secs(1));
            self.refresh_status();
        }
        if save_due {
            self.with(|st| {
                st.save_at = None;
                st.s.save();
            });
        }
        if osd_due {
            self.with(|st| st.osd_until = None);
            self.osd.set_visible(false);
        }
    }

    fn toggle_popup(&self) {
        if self.popup.visible() {
            self.popup.set_visible(false);
            return;
        }
        if self.with(|st| st.popup_hidden_at.elapsed() < Duration::from_millis(250)) {
            return; // клік по трею, що щойно сховав вікно
        }
        unsafe {
            let h = hwnd(&self.popup.handle);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let wa = work_area(pt, false);
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let (w, hgt) = (r.right - r.left, r.bottom - r.top);
            let x = (pt.x - w / 2).clamp(wa.left + 8, wa.right - w - 8);
            let y = if pt.y > (wa.top + wa.bottom) / 2 { wa.bottom - hgt - 8 } else { wa.top + 8 };
            let _ = SetWindowPos(h, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE);
            self.popup.set_visible(true);
            let _ = SetForegroundWindow(h);
        }
        self.p_slider.set_focus();
    }

    fn show_menu(&self) {
        unsafe {
            let _ = SetForegroundWindow(hwnd(&self.host.handle));
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            self.menu.popup(pt.x, pt.y);
        }
    }

    // ------------------------------------------------------------ встановлення

    fn reinstall(&self) {
        self.busy.set(true);
        let code = run_elevated("--install");
        self.busy.set(false);
        self.with(|st| st.shared = None); // перепідключимось до нової пам'яті
        self.refresh_status();
        if code == Some(0) {
            self.tray.show("Аудіоефект перевстановлено.", Some(APP), Some(nwg::TrayNotificationFlags::INFO_ICON), None);
        }
    }

    fn uninstall(&self) {
        self.busy.set(true);
        let yes = ask(APP, "Видалити Sound Booster із системи?\nЗвукові пристрої повернуться до початкових налаштувань.");
        let code = if yes { run_elevated("--uninstall --quiet") } else { None };
        self.busy.set(false);
        if code == Some(0) {
            nwg::simple_message(APP, "Sound Booster видалено.");
            self.exit();
        }
    }

    // ------------------------------------------------------------ налаштування

    fn open_settings(&self) {
        let s = self.with(|st| st.s.clone());
        self.sw_mode.set_selection(BoostMode::ALL.iter().position(|m| *m == s.mode));
        self.sw_step.set_text(&s.step.to_string());
        self.sw_hk_up.set_text(&s.hotkey_up);
        self.sw_hk_down.set_text(&s.hotkey_down);
        self.sw_hk_toggle.set_text(&s.hotkey_toggle);
        self.sw_autostart.set_check_state(check_state(s.start_with_windows));
        self.sw_osd.set_check_state(check_state(s.show_osd));
        self.sw.set_visible(true);
        unsafe {
            let _ = SetForegroundWindow(hwnd(&self.sw.handle));
        }
    }

    fn settings_error(&self, msg: &str) {
        self.busy.set(true);
        nwg::modal_error_message(&self.sw, APP, msg);
        self.busy.set(false);
    }

    fn apply_settings(&self) {
        for t in [&self.sw_hk_up, &self.sw_hk_down, &self.sw_hk_toggle] {
            let v = t.text();
            if !v.trim().is_empty() && hotkeys::parse(&v).is_none() {
                return self.settings_error(&format!("Неправильна комбінація клавіш: «{v}»"));
            }
        }
        let Some(step) = self.sw_step.text().trim().parse::<u32>().ok().filter(|v| (1..=100).contains(v)) else {
            return self.settings_error("Крок має бути від 1 до 100.");
        };
        let mode = self.sw_mode.selection().map(|i| BoostMode::ALL[i]);
        let autostart = checked(&self.sw_autostart);
        let show_osd = checked(&self.sw_osd);
        let (up, down, toggle) = (
            self.sw_hk_up.text().trim().to_owned(),
            self.sw_hk_down.text().trim().to_owned(),
            self.sw_hk_toggle.text().trim().to_owned(),
        );
        self.with(|st| {
            let s = &mut st.s;
            if let Some(m) = mode {
                s.mode = m;
            }
            s.step = step;
            s.hotkey_up = up;
            s.hotkey_down = down;
            s.hotkey_toggle = toggle;
            s.start_with_windows = autostart;
            s.show_osd = show_osd;
            s.save();
        });
        self.sw.set_visible(false);
        if let Err(e) = settings::apply_autostart(autostart) {
            self.settings_error(&format!("Не вдалося змінити автозапуск: {e}"));
        }
        self.register_hotkeys();
        self.push_params();
        self.update_ui();
    }

    // ------------------------------------------------------------ вихід

    fn shutdown(&self) {
        let first = self.with(|st| !std::mem::replace(&mut st.exiting, true));
        if !first {
            return;
        }
        // як в оригіналі: програму закрито — звук повертається до звичайного рівня
        self.push_params();
        self.with(|st| st.s.save());
        let h = hwnd(&self.host.handle);
        for id in [HK_UP, HK_DOWN, HK_TOGGLE] {
            hotkeys::unregister(h, id);
        }
        self.tray.set_visibility(false);
    }

    fn exit(&self) {
        self.shutdown();
        nwg::stop_thread_dispatch();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(st) = self.st.get_mut() {
            icon::destroy(st.icon);
        }
    }
}

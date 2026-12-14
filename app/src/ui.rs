//! UI: tray icon, menu, popup, OSD, settings.
//! Windows are custom-drawn (Direct2D, see `gfx.rs`) in shadcn/ui style; nwg only provides
//! the bare windows, tray, menu and message loop. Audio is processed by the APO in audiodg.exe —
//! this side only controls it through shared memory.

use crate::gfx::{self, icon, Align, Canvas, Color, Font, Rect, Theme, Weight};
use crate::settings::{self, Settings};
use crate::{hotkeys, install};
use booster_core::dsp::{flags, BoostMode};
use booster_core::shared::SharedParams;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ValidateRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::*;

const HK_UP: i32 = 1;
const HK_DOWN: i32 = 2;
const HK_TOGGLE: i32 = 3;
const PRESETS: [u32; 8] = [100, 150, 200, 300, 500, 700, 850, 1000];
const POPUP_PRESETS: [u32; 5] = [100, 200, 300, 500, 1000];
const MIN_LEVEL: u32 = 100;
const MAX_LEVEL: u32 = 1000;
const APP: &str = "Sound Booster";

// window sizes, DIP
const POPUP_W: f32 = 320.0;
const POPUP_H: f32 = 444.0;
const SW_W: f32 = 460.0;
const SW_H: f32 = 572.0;
const OSD_W: f32 = 240.0;
const OSD_H: f32 = 78.0;
const PAD: f32 = 16.0;
const SLIDER: Rect = Rect::new(PAD, 120.0, POPUP_W - 2.0 * PAD, 20.0);
const THUMB_R: f32 = 8.0;

// Win32 messages
const WM_ACTIVATE_: u32 = 0x0006;
const WM_PAINT_: u32 = 0x000F;
const WM_CLOSE_: u32 = 0x0010;
const WM_ERASEBKGND_: u32 = 0x0014;
const WM_SIZE_: u32 = 0x0005;
const WM_ENDSESSION_: u32 = 0x0016;
const WM_SETTINGCHANGE_: u32 = 0x001A;
const WM_KEYDOWN_: u32 = 0x0100;
const WM_KEYUP_: u32 = 0x0101;
const WM_CHAR_: u32 = 0x0102;
const WM_SYSKEYDOWN_: u32 = 0x0104;
const WM_SYSKEYUP_: u32 = 0x0105;
const WM_SYSCHAR_: u32 = 0x0106;
const WM_MOUSEMOVE_: u32 = 0x0200;
const WM_LBUTTONDOWN_: u32 = 0x0201;
const WM_LBUTTONUP_: u32 = 0x0202;
const WM_MOUSEWHEEL_: u32 = 0x020A;
const WM_CAPTURECHANGED_: u32 = 0x0215;
const WM_MOUSELEAVE_: u32 = 0x02A3;
const WM_DPICHANGED_: u32 = 0x02E0;

/// Interactive elements of the drawn windows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    // popup
    Enabled,
    Slider,
    Preset(usize),
    Mode(usize),
    SmallSpeakers,
    Settings,
    Sound,
    // settings
    Autostart,
    Osd,
    StepDown,
    StepUp,
    Hotkey(usize),
    HotkeyClear(usize),
    Save,
    Cancel,
}

/// Interaction state of a drawn window: element regions from the last paint, hover, press.
#[derive(Default)]
struct View {
    regions: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    tracking: bool,
    /// The system rounds the corners itself (Windows 11) — don't draw our own border.
    rounded: bool,
}

impl View {
    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.regions.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Ok,
    Idle,
    Warn,
}

/// Settings draft while the window is open.
struct Draft {
    s: Settings,
    capture: Option<usize>,
    capture_mods: u32,
    error: Option<String>,
}

struct State {
    s: Settings,
    shared: Option<SharedParams>,
    icon: HICON,
    status: String,
    tone: Tone,
    theme: Theme,
    popup_hidden_at: Instant,
    osd_until: Option<Instant>,
    osd_text: String,
    save_at: Option<Instant>,
    next_status: Instant,
    last_heartbeat: u64,
    meter: (f32, f32),
    dragging: bool,
    exiting: bool,
    draft: Draft,
    pv: View,
    sv: View,
    ov: View,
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
    mi_small: nwg::MenuItem,
    mi_settings: nwg::MenuItem,
    mi_sound: nwg::MenuItem,
    mi_reinstall: nwg::MenuItem,
    mi_uninstall: nwg::MenuItem,
    mi_exit: nwg::MenuItem,
    seps: Vec<nwg::MenuSeparator>,

    popup: nwg::Window,
    osd: nwg::Window,
    sw: nwg::Window,
    surf_popup: RefCell<gfx::Surface>,
    surf_osd: RefCell<gfx::Surface>,
    surf_sw: RefCell<gfx::Surface>,

    handlers: RefCell<Vec<nwg::EventHandler>>,
    raw: RefCell<Vec<nwg::RawEventHandler>>,
    st: RefCell<Option<State>>,
    busy: Cell<bool>,
    /// `--preview`: only shows the windows, no effect on the system.
    preview: Cell<bool>,
    /// `--preview-offscreen`: windows off-screen and never activated (for PrintWindow screenshots).
    offscreen: Cell<bool>,
    quit: Cell<bool>,
}

// ------------------------------------------------------------------ Win32 helpers

fn hwnd(h: &nwg::ControlHandle) -> HWND {
    HWND(h.hwnd().map(|p| p as *mut core::ffi::c_void).unwrap_or(std::ptr::null_mut()))
}

fn invalidate(h: HWND) {
    unsafe {
        let _ = InvalidateRect(h, None, false);
    }
}

fn scale_of(h: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(h) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

fn monitor_scale(pt: POINT, primary: bool) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let flag = if primary { MONITOR_DEFAULTTOPRIMARY } else { MONITOR_DEFAULTTONEAREST };
        let _ = GetDpiForMonitor(MonitorFromPoint(pt, flag), MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x.max(96) as f32 / 96.0
}

/// Mouse coordinates from LPARAM in DIPs.
fn mouse_dip(h: HWND, l: isize) -> (f32, f32) {
    let s = scale_of(h);
    ((l & 0xFFFF) as i16 as f32 / s, ((l >> 16) & 0xFFFF) as i16 as f32 / s)
}

fn track_leave(h: HWND, view: &mut View) {
    if !view.tracking {
        let mut t = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: h,
            dwHoverTime: 0,
        };
        unsafe {
            let _ = TrackMouseEvent(&mut t);
        }
        view.tracking = true;
    }
}

fn key_down(vk: i32) -> bool {
    unsafe { GetKeyState(vk) < 0 }
}

fn current_mods() -> u32 {
    let mut m = 0;
    if key_down(0x11) {
        m |= 0x2;
    }
    if key_down(0x12) {
        m |= 0x1;
    }
    if key_down(0x10) {
        m |= 0x4;
    }
    if key_down(0x5B) || key_down(0x5C) {
        m |= 0x8;
    }
    m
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

/// Runs itself elevated and waits for it to finish. Some(exit code), or None if UAC was cancelled.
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

fn level_from_x(x: f32) -> u32 {
    let t = ((x - SLIDER.x - THUMB_R) / (SLIDER.w - 2.0 * THUMB_R)).clamp(0.0, 1.0);
    let v = MIN_LEVEL as f32 + t * (MAX_LEVEL - MIN_LEVEL) as f32;
    ((v / 10.0).round() * 10.0) as u32
}

fn flags_of(s: &Settings) -> u32 {
    if s.small_speakers {
        flags::SMALL_SPEAKERS
    } else {
        0
    }
}

// ------------------------------------------------------------------ shadcn/ui components

#[derive(Clone, Copy, PartialEq)]
enum Btn {
    Primary,
    Outline,
    Ghost,
}

fn switch(c: &Canvas, r: Rect, on: bool, hover: bool) {
    let t = c.t;
    let mut track = if on { t.primary } else { t.input };
    if hover {
        track = track.mix(t.foreground, if on { -0.0 } else { 0.08 }).mix(t.background, if on { 0.1 } else { 0.0 });
    }
    c.fill(r, r.h / 2.0, track);
    let cx = if on { r.right() - r.h / 2.0 } else { r.x + r.h / 2.0 };
    c.circle(cx, r.cy(), r.h / 2.0 - 2.0, t.background);
}

fn button(c: &Canvas, r: Rect, label: &str, kind: Btn, hover: bool, glyph: Option<&str>) {
    let t = c.t;
    let fg = match kind {
        Btn::Primary => {
            c.fill(r, 6.0, if hover { t.primary.mix(t.background, 0.12) } else { t.primary });
            t.primary_fg
        }
        Btn::Outline => {
            c.fill(r, 6.0, if hover { t.accent } else { t.background });
            c.stroke(r, 6.0, t.input, 1.0);
            t.foreground
        }
        Btn::Ghost => {
            if hover {
                c.fill(r, 6.0, t.accent);
            }
            t.foreground
        }
    };
    let tw = if label.is_empty() { 0.0 } else { c.measure(label, Font::Text, 13.0, Weight::Medium) };
    let iw = if glyph.is_some() { 14.0 } else { 0.0 };
    let gap = if glyph.is_some() && !label.is_empty() { 8.0 } else { 0.0 };
    let x0 = r.x + (r.w - tw - iw - gap) / 2.0;
    if let Some(g) = glyph {
        c.text(g, Rect::new(x0, r.y, iw, r.h), Font::Icon, 13.0, Weight::Normal, fg, Align::Center);
    }
    if !label.is_empty() {
        c.text(label, Rect::new(x0 + iw + gap, r.y, tw + 2.0, r.h), Font::Text, 13.0, Weight::Medium, fg, Align::Left);
    }
}

fn slider(c: &Canvas, r: Rect, t01: f32, active: bool) {
    let t = c.t;
    let track = Rect::new(r.x, r.cy() - 3.0, r.w, 6.0);
    c.fill(track, 3.0, t.muted);
    let cx = r.x + THUMB_R + (r.w - 2.0 * THUMB_R) * t01.clamp(0.0, 1.0);
    c.fill(Rect::new(r.x, track.y, cx - r.x, 6.0), 3.0, t.primary);
    if active {
        c.circle(cx, r.cy(), THUMB_R + 4.0, t.ring.alpha(0.25));
    }
    c.circle(cx, r.cy(), THUMB_R, t.background);
    c.ring(cx, r.cy(), THUMB_R - 1.0, t.primary, 2.0);
}

fn progress(c: &Canvas, r: Rect, t01: f32, color: Color) {
    c.fill(r, r.h / 2.0, c.t.muted);
    let w = r.w * t01.clamp(0.0, 1.0);
    if w > 0.5 {
        c.fill(Rect::new(r.x, r.y, w.max(r.h), r.h), r.h / 2.0, color);
    }
}

/// Tab list (shadcn Tabs). Returns the trigger regions.
fn tabs(c: &Canvas, r: Rect, labels: &[&str], active: usize, hover: Option<usize>) -> Vec<Rect> {
    let t = c.t;
    c.fill(r, 8.0, t.muted);
    let inner = r.inset(4.0);
    let w = inner.w / labels.len() as f32;
    labels
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let b = Rect::new(inner.x + w * i as f32, inner.y, w, inner.h);
            let fg = if i == active {
                c.fill(b, 6.0, t.background);
                if !t.dark {
                    c.stroke(b, 6.0, t.border, 1.0);
                }
                t.foreground
            } else if hover == Some(i) {
                t.foreground
            } else {
                t.muted_fg
            };
            c.text(l, b, Font::Text, 13.0, Weight::Medium, fg, Align::Center);
            b
        })
        .collect()
}

fn status_dot(c: &Canvas, x: f32, cy: f32, tone: Tone) {
    let col = match tone {
        Tone::Ok => c.t.success,
        Tone::Idle => c.t.muted_fg,
        Tone::Warn => c.t.warning,
    };
    if tone == Tone::Ok {
        c.circle(x, cy, 6.0, col.alpha(0.2));
    }
    c.circle(x, cy, 3.5, col);
}

// ------------------------------------------------------------------ window painting

fn paint_popup(c: &Canvas, st: &State, regions: &mut Vec<(Rect, Hit)>) {
    let t = c.t;
    let s = &st.s;
    let hov = st.pv.hover;
    let w = POPUP_W;
    let inner = w - 2.0 * PAD;

    // header + status + switch
    c.text(APP, Rect::new(PAD, 14.0, 220.0, 22.0), Font::Text, 15.0, Weight::Semibold, t.foreground, Align::Left);
    status_dot(c, PAD + 4.0, 47.0, st.tone);
    c.text(&short(&st.status, 38), Rect::new(PAD + 14.0, 38.0, inner - 60.0, 18.0), Font::Text, 12.0, Weight::Normal, t.muted_fg, Align::Left);
    let sw = Rect::new(w - PAD - 36.0, 22.0, 36.0, 20.0);
    switch(c, sw, s.enabled, hov == Some(Hit::Enabled));
    regions.push((sw.inset(-4.0), Hit::Enabled));

    // level
    let p = s.boost_percent;
    let (value, vcol) = if s.enabled { (format!("{p}%"), t.foreground) } else { ("Off".into(), t.muted_fg) };
    c.text(&value, Rect::new(PAD - 2.0, 62.0, 220.0, 50.0), Font::Display, 40.0, Weight::Semibold, vcol, Align::Left);
    let db = 20.0 * (p as f32 / 100.0).log10();
    c.text(&format!("+{db:.1} dB"), Rect::new(w - PAD - 120.0, 82.0, 120.0, 22.0), Font::Text, 13.0, Weight::Medium, t.muted_fg, Align::Right);

    let t01 = (p - MIN_LEVEL) as f32 / (MAX_LEVEL - MIN_LEVEL) as f32;
    slider(c, SLIDER, t01, st.dragging || hov == Some(Hit::Slider));
    regions.push((SLIDER.inset(-6.0), Hit::Slider));
    c.text("100%", Rect::new(PAD, 144.0, 60.0, 16.0), Font::Text, 11.0, Weight::Normal, t.muted_fg, Align::Left);
    c.text("1000%", Rect::new(w - PAD - 60.0, 144.0, 60.0, 16.0), Font::Text, 11.0, Weight::Normal, t.muted_fg, Align::Right);

    // presets (shadcn ToggleGroup, outline)
    let n = POPUP_PRESETS.len() as f32;
    let gap = 6.0;
    let bw = (inner - gap * (n - 1.0)) / n;
    for (i, lvl) in POPUP_PRESETS.iter().enumerate() {
        let r = Rect::new(PAD + i as f32 * (bw + gap), 168.0, bw, 30.0);
        let active = *lvl == p;
        let hover = hov == Some(Hit::Preset(i));
        if active {
            c.fill(r, 6.0, t.accent);
        } else if hover {
            c.fill(r, 6.0, t.accent.alpha(0.6));
        }
        c.stroke(r, 6.0, if active { t.ring.alpha(0.5) } else { t.input }, 1.0);
        let fg = if active || hover { t.foreground } else { t.muted_fg };
        c.text(&format!("{lvl}%"), r, Font::Text, 12.0, Weight::Medium, fg, Align::Center);
        regions.push((r, Hit::Preset(i)));
    }

    // mode
    c.text("Mode", Rect::new(PAD, 212.0, 120.0, 16.0), Font::Text, 12.0, Weight::Medium, t.muted_fg, Align::Left);
    let labels: Vec<&str> = BoostMode::ALL.iter().map(|m| m.label()).collect();
    let active = BoostMode::ALL.iter().position(|m| *m == s.mode).unwrap_or(0);
    let hover = match hov {
        Some(Hit::Mode(i)) => Some(i),
        _ => None,
    };
    for (i, r) in tabs(c, Rect::new(PAD, 232.0, inner, 36.0), &labels, active, hover).into_iter().enumerate() {
        regions.push((r, Hit::Mode(i)));
    }
    let desc_col = if s.mode == BoostMode::Raw { t.warning } else { t.muted_fg };
    c.text(s.mode.description(), Rect::new(PAD, 272.0, inner, 18.0), Font::Text, 12.0, Weight::Normal, desc_col, Align::Left);

    // small speakers
    let row = Rect::new(PAD - 6.0, 298.0, inner + 12.0, 46.0);
    if hov == Some(Hit::SmallSpeakers) {
        c.fill(row, 6.0, t.accent.alpha(0.5));
    }
    c.text("Small speakers", Rect::new(PAD, 302.0, 220.0, 18.0), Font::Text, 13.0, Weight::Medium, t.foreground, Align::Left);
    c.text("Cuts bass < 120 Hz: louder on laptops", Rect::new(PAD, 320.0, 240.0, 16.0), Font::Text, 12.0, Weight::Normal, t.muted_fg, Align::Left);
    switch(c, Rect::new(w - PAD - 36.0, 311.0, 36.0, 20.0), s.small_speakers, hov == Some(Hit::SmallSpeakers));
    regions.push((row, Hit::SmallSpeakers));

    // output meter
    let (pk, gr) = st.meter;
    c.text("Output", Rect::new(PAD, 352.0, 120.0, 16.0), Font::Text, 12.0, Weight::Medium, t.muted_fg, Align::Left);
    let (gr_text, gr_col) = if gr > 0.1 { (format!("Limiter −{gr:.1} dB"), t.foreground) } else { ("Limiter idle".into(), t.muted_fg) };
    c.text(&gr_text, Rect::new(w - PAD - 180.0, 352.0, 180.0, 16.0), Font::Text, 12.0, Weight::Normal, gr_col, Align::Right);
    let db = if pk > 1e-5 { 20.0 * pk.log10() } else { -60.0 };
    let mcol = if gr > 6.0 { t.warning } else { t.primary };
    progress(c, Rect::new(PAD, 374.0, inner, 6.0), (db + 60.0) / 60.0, mcol);

    // footer
    c.hline(0.0, w, 394.0, t.border);
    let b1 = Rect::new(PAD - 6.0, 402.0, 150.0, 32.0);
    button(c, b1, "Settings", Btn::Ghost, hov == Some(Hit::Settings), Some(icon::SETTINGS));
    regions.push((b1, Hit::Settings));
    let b2 = Rect::new(w - PAD + 6.0 - 140.0, 402.0, 140.0, 32.0);
    button(c, b2, "Windows Sound", Btn::Ghost, hov == Some(Hit::Sound), Some(icon::VOLUME));
    regions.push((b2, Hit::Sound));

    if !st.pv.rounded {
        c.stroke(Rect::new(0.0, 0.0, POPUP_W, POPUP_H), 0.0, t.border, 1.0);
    }
}

fn paint_settings(c: &Canvas, st: &State, regions: &mut Vec<(Rect, Hit)>) {
    let t = c.t;
    let d = &st.draft;
    let hov = st.sv.hover;
    let w = SW_W;
    let x = 24.0;
    let inner = w - 2.0 * x;

    c.text("Settings", Rect::new(x, 20.0, inner, 28.0), Font::Text, 18.0, Weight::Semibold, t.foreground, Align::Left);
    c.text("App behavior and hotkeys.", Rect::new(x, 48.0, inner, 20.0), Font::Text, 13.0, Weight::Normal, t.muted_fg, Align::Left);
    c.hline(x, w - x, 84.0, t.border);

    // switches
    let rows = [
        (Hit::Autostart, "Start with Windows", "Launch in the tray when you sign in", d.s.start_with_windows),
        (Hit::Osd, "Show level on screen", "On-screen hint when hotkeys change the level", d.s.show_osd),
    ];
    for (i, (hit, label, desc, on)) in rows.iter().enumerate() {
        let y = 84.0 + i as f32 * 64.0;
        let row = Rect::new(x - 8.0, y + 4.0, inner + 16.0, 56.0);
        if hov == Some(*hit) {
            c.fill(row, 6.0, t.accent.alpha(0.5));
        }
        c.text(label, Rect::new(x, y + 12.0, inner - 60.0, 20.0), Font::Text, 14.0, Weight::Medium, t.foreground, Align::Left);
        c.text(desc, Rect::new(x, y + 34.0, inner - 60.0, 18.0), Font::Text, 12.0, Weight::Normal, t.muted_fg, Align::Left);
        switch(c, Rect::new(w - x - 36.0, y + 22.0, 36.0, 20.0), *on, hov == Some(*hit));
        regions.push((row, *hit));
        c.hline(x, w - x, y + 64.0, t.border);
    }

    // step
    let y = 84.0 + 2.0 * 64.0;
    c.text("Hotkey step", Rect::new(x, y + 12.0, inner - 130.0, 20.0), Font::Text, 14.0, Weight::Medium, t.foreground, Align::Left);
    c.text("Level change per key press", Rect::new(x, y + 34.0, inner - 130.0, 18.0), Font::Text, 12.0, Weight::Normal, t.muted_fg, Align::Left);
    let minus = Rect::new(w - x - 120.0, y + 16.0, 32.0, 32.0);
    let plus = Rect::new(w - x - 32.0, y + 16.0, 32.0, 32.0);
    button(c, minus, "", Btn::Outline, hov == Some(Hit::StepDown), Some(icon::REMOVE));
    button(c, plus, "", Btn::Outline, hov == Some(Hit::StepUp), Some(icon::ADD));
    c.text(&format!("{}%", d.s.step), Rect::new(minus.right(), y + 16.0, 56.0, 32.0), Font::Text, 14.0, Weight::Medium, t.foreground, Align::Center);
    regions.push((minus, Hit::StepDown));
    regions.push((plus, Hit::StepUp));
    c.hline(x, w - x, y + 64.0, t.border);

    // hotkeys
    let y = 84.0 + 3.0 * 64.0;
    c.text("Hotkeys", Rect::new(x, y + 12.0, inner, 20.0), Font::Text, 14.0, Weight::Semibold, t.foreground, Align::Left);
    c.text("Click a field and press a key combination. Backspace disables it.", Rect::new(x, y + 34.0, inner, 18.0), Font::Text, 12.0, Weight::Normal, t.muted_fg, Align::Left);
    let names = ["Volume up", "Volume down", "Toggle on / off"];
    let values = [&d.s.hotkey_up, &d.s.hotkey_down, &d.s.hotkey_toggle];
    for i in 0..3 {
        let y = 336.0 + i as f32 * 48.0;
        c.text(names[i], Rect::new(x, y, 200.0, 36.0), Font::Text, 14.0, Weight::Normal, t.foreground, Align::Left);
        let f = Rect::new(w - x - 210.0, y, 210.0, 36.0);
        let capturing = d.capture == Some(i);
        if capturing {
            c.fill(f, 6.0, t.background);
            c.stroke(f.inset(-3.0), 9.0, t.ring.alpha(0.3), 2.0);
            c.stroke(f, 6.0, t.ring, 1.0);
            let txt = if d.capture_mods != 0 { hotkeys::mods_prefix(d.capture_mods) + "…" } else { "Press a combination…".into() };
            c.text(&txt, Rect::new(f.x + 12.0, f.y, f.w - 24.0, f.h), Font::Text, 13.0, Weight::Medium, t.muted_fg, Align::Left);
        } else {
            let hover = matches!(hov, Some(Hit::Hotkey(j)) | Some(Hit::HotkeyClear(j)) if j == i);
            c.fill(f, 6.0, if hover { t.accent.alpha(0.5) } else { t.background });
            c.stroke(f, 6.0, t.input, 1.0);
            let empty = values[i].trim().is_empty();
            let (txt, col) = if empty { ("Not set".to_string(), t.muted_fg) } else { (values[i].clone(), t.foreground) };
            c.text(&txt, Rect::new(f.x + 12.0, f.y, f.w - 44.0, f.h), Font::Text, 13.0, Weight::Medium, col, Align::Left);
            regions.push((f, Hit::Hotkey(i)));
            if !empty {
                let cb = Rect::new(f.right() - 32.0, f.y + 4.0, 28.0, 28.0);
                if hov == Some(Hit::HotkeyClear(i)) {
                    c.fill(cb, 5.0, t.accent);
                }
                c.text(icon::CLOSE, cb, Font::Icon, 10.0, Weight::Normal, t.muted_fg, Align::Center);
                regions.push((cb, Hit::HotkeyClear(i)));
            }
        }
        if capturing {
            regions.push((f, Hit::Hotkey(i)));
        }
    }

    if let Some(e) = &d.error {
        c.text(e, Rect::new(x, 480.0, inner, 18.0), Font::Text, 12.0, Weight::Medium, t.destructive, Align::Left);
    }

    let save = Rect::new(w - x - 110.0, 512.0, 110.0, 36.0);
    let cancel = Rect::new(save.x - 8.0 - 110.0, 512.0, 110.0, 36.0);
    button(c, cancel, "Cancel", Btn::Outline, hov == Some(Hit::Cancel), None);
    button(c, save, "Save", Btn::Primary, hov == Some(Hit::Save), None);
    regions.push((cancel, Hit::Cancel));
    regions.push((save, Hit::Save));
}

fn paint_osd(c: &Canvas, st: &State) {
    let t = c.t;
    let s = &st.s;
    c.text(APP, Rect::new(16.0, 10.0, 140.0, 16.0), Font::Text, 11.0, Weight::Medium, t.muted_fg, Align::Left);
    c.text(s.mode.label(), Rect::new(OSD_W - 16.0 - 100.0, 10.0, 100.0, 16.0), Font::Text, 11.0, Weight::Normal, t.muted_fg, Align::Right);
    let col = if s.enabled { t.foreground } else { t.muted_fg };
    c.text(&st.osd_text, Rect::new(14.0, 26.0, OSD_W - 28.0, 34.0), Font::Display, 26.0, Weight::Semibold, col, Align::Left);
    let t01 = if s.enabled { (s.boost_percent - MIN_LEVEL) as f32 / (MAX_LEVEL - MIN_LEVEL) as f32 } else { 0.0 };
    progress(c, Rect::new(16.0, 64.0, OSD_W - 32.0, 4.0), t01, t.primary);
    if !st.ov.rounded {
        c.stroke(Rect::new(0.0, 0.0, OSD_W, OSD_H), 0.0, t.border, 1.0);
    }
}

// ------------------------------------------------------------------ application

impl App {
    pub fn build(preview: bool, offscreen: bool) -> Result<Rc<App>, nwg::NwgError> {
        let mut app = App::default();
        let s = Settings::load();

        nwg::Window::builder()
            .flags(nwg::WindowFlags::WINDOW)
            .title("SoundBooster.Host")
            .size((10, 10))
            .build(&mut app.host)?;

        let first_icon = crate::icon::make(s.boost_percent, s.enabled);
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

        nwg::Window::builder()
            .flags(nwg::WindowFlags::POPUP)
            .ex_flags((WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0)
            .size((POPUP_W as i32, POPUP_H as i32))
            .title(APP)
            .build(&mut app.popup)?;
        nwg::Window::builder()
            .flags(nwg::WindowFlags::POPUP)
            .ex_flags((WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED).0)
            .size((OSD_W as i32, OSD_H as i32))
            .title("OSD")
            .build(&mut app.osd)?;
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd(&app.osd.handle), COLORREF(0), 242, LWA_ALPHA);
        }
        nwg::Window::builder()
            .flags(nwg::WindowFlags::WINDOW)
            .title("Sound Booster — Settings")
            .size((SW_W as i32, SW_H as i32))
            .build(&mut app.sw)?;

        // settings window icons, small and big (live until the process exits)
        unsafe {
            for (kind, metric) in [(0usize, SM_CXSMICON), (1, SM_CXICON)] {
                let ic = crate::icon::app(GetSystemMetrics(metric).clamp(16, 256) as usize);
                SendMessageW(hwnd(&app.sw.handle), WM_SETICON, windows::Win32::Foundation::WPARAM(kind), windows::Win32::Foundation::LPARAM(ic.0 as isize));
            }
        }

        let theme = Theme::system();
        *app.st.borrow_mut() = Some(State {
            draft: Draft { s: s.clone(), capture: None, capture_mods: 0, error: None },
            s,
            shared: None,
            icon: first_icon,
            status: String::new(),
            tone: Tone::Idle,
            theme,
            popup_hidden_at: Instant::now() - Duration::from_secs(1),
            osd_until: None,
            osd_text: String::new(),
            save_at: None,
            next_status: Instant::now(),
            last_heartbeat: 0,
            meter: (0.0, 0.0),
            dragging: false,
            exiting: false,
            pv: View::default(),
            sv: View::default(),
            ov: View::default(),
        });
        app.apply_theme();

        app.preview.set(preview || offscreen);
        app.offscreen.set(offscreen);
        let preview = preview || offscreen;
        let app = Rc::new(app);
        app.bind_events()?;

        if preview {
            // no shared memory, hotkeys, autostart or settings writes
            settings::READ_ONLY.store(true, Relaxed);
            app.with(|st| {
                st.status = "Effect active · 1 device".into();
                st.tone = Tone::Ok;
                st.meter = (0.71, 3.4);
                st.osd_text = format!("{}%", st.s.boost_percent);
            });
            app.update_ui();
            app.toggle_popup();
            app.open_settings();
            app.show_osd(&app.with(|st| st.osd_text.clone()));
            app.with(|st| st.osd_until = None);
            return Ok(app);
        }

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

    /// Window X coordinate, accounting for `--preview-offscreen`.
    fn off(&self, x: i32) -> i32 {
        if self.offscreen.get() {
            x - 30_000
        } else {
            x
        }
    }

    pub fn should_quit(&self) -> bool {
        self.quit.get()
    }

    /// First run: offers to install the APO (UAC), then relaunches the app from Program Files.
    fn ensure_installed(&self) -> bool {
        let installed = install::is_installed();
        if installed && !install::update_available() {
            return true;
        }
        let yes = if installed {
            ask(
                APP,
                "This version of Sound Booster is newer than the one installed in the system.\n\n\
                 Update the audio effect now? (requires administrator rights, audio will drop out for a second)",
            )
        } else {
            ask(
                APP,
                "To boost all Windows audio, Sound Booster installs a system audio effect \
                 (APO) on your output devices and a small service that picks up new devices.\n\n\
                 Administrator rights are required; audio will drop out for a second while the audio service restarts.\n\n\
                 Install now?",
            )
        };
        if installed && !yes {
            return true; // keep running with the old version
        }
        if !yes {
            return false;
        }
        match run_elevated("--install") {
            None => false, // UAC cancelled
            Some(0) => {
                let target = install::installed_exe();
                let me = std::env::current_exe().ok();
                let same = me.and_then(|m| m.canonicalize().ok()) == target.canonicalize().ok();
                if !same {
                    // the copy in Program Files takes over from here
                    let _ = std::process::Command::new(&target).arg("--after-install").spawn();
                    return false;
                }
                true
            }
            Some(_) => false, // the installer process has already shown the error
        }
    }

    fn build_menu(&mut self) -> Result<(), nwg::NwgError> {
        nwg::Menu::builder().popup(true).parent(&self.host).build(&mut self.menu)?;
        nwg::MenuItem::builder().text("Enabled").parent(&self.menu).build(&mut self.mi_enabled)?;
        nwg::Menu::builder().text("Level").parent(&self.menu).build(&mut self.mi_levels_menu)?;
        for p in PRESETS {
            let mut item = nwg::MenuItem::default();
            nwg::MenuItem::builder().text(&format!("{p}%")).parent(&self.mi_levels_menu).build(&mut item)?;
            self.mi_levels.push(item);
        }
        nwg::Menu::builder().text("Mode").parent(&self.menu).build(&mut self.mi_modes_menu)?;
        for m in BoostMode::ALL {
            let mut item = nwg::MenuItem::default();
            nwg::MenuItem::builder().text(m.label()).parent(&self.mi_modes_menu).build(&mut item)?;
            self.mi_modes.push(item);
        }
        nwg::MenuItem::builder().text("Small speakers (bass cut)").parent(&self.menu).build(&mut self.mi_small)?;
        self.separator()?;
        nwg::MenuItem::builder().text("Settings…").parent(&self.menu).build(&mut self.mi_settings)?;
        nwg::MenuItem::builder().text("Windows Sound…").parent(&self.menu).build(&mut self.mi_sound)?;
        nwg::MenuItem::builder().text("Reinstall audio effect…").parent(&self.menu).build(&mut self.mi_reinstall)?;
        nwg::MenuItem::builder().text("Uninstall from system…").parent(&self.menu).build(&mut self.mi_uninstall)?;
        self.separator()?;
        nwg::MenuItem::builder().text("Exit").parent(&self.menu).build(&mut self.mi_exit)?;
        Ok(())
    }

    fn separator(&mut self) -> Result<(), nwg::NwgError> {
        let mut s = nwg::MenuSeparator::default();
        nwg::MenuSeparator::builder().parent(&self.menu).build(&mut s)?;
        self.seps.push(s);
        Ok(())
    }

    fn bind_events(self: &Rc<Self>) -> Result<(), nwg::NwgError> {
        let weak: Weak<App> = Rc::downgrade(self);
        let handler = nwg::full_bind_event_handler(&self.host.handle, move |evt, _data, handle| {
            if let Some(app) = weak.upgrade() {
                app.on_event(evt, handle);
            }
        });
        self.handlers.borrow_mut().push(handler);

        let weak = Rc::downgrade(self);
        let raw = nwg::bind_raw_event_handler(&self.host.handle, 0x10000, move |_h, msg, wparam, _l| {
            if let Some(app) = weak.upgrade() {
                match msg {
                    hotkeys::WM_HOTKEY => app.on_hotkey(wparam as i32),
                    WM_ENDSESSION_ if wparam != 0 => app.shutdown(),
                    WM_SETTINGCHANGE_ => app.apply_theme(),
                    _ => {}
                }
            }
            None
        })?;
        self.raw.borrow_mut().push(raw);

        for (handle, id, win) in [(&self.popup.handle, 0x10001, Win::Popup), (&self.sw.handle, 0x10002, Win::Settings), (&self.osd.handle, 0x10003, Win::Osd)] {
            let weak = Rc::downgrade(self);
            let raw = nwg::bind_raw_event_handler(handle, id, move |_h, msg, wparam, lparam| {
                weak.upgrade().and_then(|app| app.window_msg(win, msg, wparam, lparam))
            })?;
            self.raw.borrow_mut().push(raw);
        }
        Ok(())
    }

    // ------------------------------------------------------------ state

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(self.st.borrow_mut().as_mut().expect("state"))
    }

    /// The Windows theme changed (or first run): window colors, DWM borders, tray icon color.
    fn apply_theme(&self) {
        let theme = Theme::system();
        let p = gfx::style_window(hwnd(&self.popup.handle), &theme, false);
        let o = gfx::style_window(hwnd(&self.osd.handle), &theme, false);
        gfx::style_window(hwnd(&self.sw.handle), &theme, true);
        self.with(|st| {
            st.theme = theme;
            st.pv.rounded = p;
            st.ov.rounded = o;
        });
        for h in [&self.popup.handle, &self.sw.handle, &self.osd.handle] {
            invalidate(hwnd(h));
        }
        self.update_ui();
    }

    /// Pushes level/mode into shared memory, where the APO reads them.
    fn push_params(&self) {
        self.with(|st| {
            if let Some(sh) = &st.shared {
                sh.params().apply(st.s.boost_percent, st.s.enabled && !st.exiting, st.s.mode, flags_of(&st.s));
            }
        });
    }

    fn set_level(&self, percent: u32, osd: bool) {
        let p = percent.clamp(MIN_LEVEL, MAX_LEVEL);
        let changed = self.with(|st| {
            let c = st.s.boost_percent != p;
            st.s.boost_percent = p;
            st.save_at = Some(Instant::now() + Duration::from_secs(1));
            c
        });
        if changed {
            self.push_params();
            self.update_ui();
        }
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
            self.show_osd(&if on { format!("{p}%") } else { "Off".into() });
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

    fn toggle_small_speakers(&self) {
        self.with(|st| {
            st.s.small_speakers = !st.s.small_speakers;
            st.draft.s.small_speakers = st.s.small_speakers;
            st.s.save();
        });
        self.push_params();
        self.update_ui();
    }

    /// Connects to shared memory + effect status text.
    fn refresh_status(&self) {
        if self.preview.get() {
            return;
        }
        let need_connect = self.with(|st| st.shared.is_none());
        if need_connect {
            if let Ok(sh) = SharedParams::open() {
                self.with(|st| st.shared = Some(sh));
                self.push_params();
            }
        }
        let safe = install::safe_mode();
        let (status, tone) = self.with(|st| match &st.shared {
            _ if safe => ("Effect disabled after an audio crash (protection)".to_string(), Tone::Warn),
            None if !install::is_installed() => ("Audio effect is not installed".to_string(), Tone::Warn),
            None => ("Sound Booster service is not running".to_string(), Tone::Warn),
            Some(sh) => {
                let p = sh.params();
                let hb = p.heartbeat.load(Relaxed);
                let n = p.instances.load(Relaxed);
                let running = hb != st.last_heartbeat;
                st.last_heartbeat = hb;
                let last_lock = p.diag[booster_core::diag::LAST_LOCK].load(Relaxed);
                if running && n > 0 {
                    (format!("Effect active · {n} device{}", if n == 1 { "" } else { "s" }), Tone::Ok)
                } else if n > 0 && last_lock != 0 && last_lock & (1 << 16) == 0 {
                    ("Device format isn't float — no boost".to_string(), Tone::Warn)
                } else if n > 0 {
                    ("Effect ready, no audio".to_string(), Tone::Idle)
                } else {
                    use booster_core::diag as d;
                    let c = |i: usize| p.diag[i].load(Relaxed);
                    if c(d::GET_CLASS_OBJECT) == 0 {
                        ("Windows didn't load the effect".to_string(), Tone::Warn)
                    } else if c(d::LOCK_CALLS) == 0 && c(d::IN_FORMAT_REJECTS) + c(d::OUT_FORMAT_REJECTS) > 0 {
                        ("Effect rejected (format)".to_string(), Tone::Warn)
                    } else if c(d::LOCK_FAILS) > 0 {
                        ("Effect failed to start".to_string(), Tone::Warn)
                    } else {
                        ("Waiting for audio…".to_string(), Tone::Idle)
                    }
                }
            }
        });
        let changed = self.with(|st| {
            let c = st.status != status || st.tone != tone;
            st.status = status;
            st.tone = tone;
            c
        });
        if changed {
            self.update_ui();
        }
    }

    fn update_ui(&self) {
        let (p, en, mode, small, status) =
            self.with(|st| (st.s.boost_percent, st.s.enabled, st.s.mode, st.s.small_speakers, st.status.clone()));

        let new_icon = crate::icon::make(p, en);
        let mut ic = nwg::Icon::default();
        ic.handle = new_icon.0 as _;
        self.tray.set_icon(&ic);
        let old = self.with(|st| std::mem::replace(&mut st.icon, new_icon));
        crate::icon::destroy(old);

        let state = if en { format!("{p}%") } else { "off".into() };
        self.tray.set_tip(&short(&format!("{APP}: {state}\n{status}"), 120));

        self.mi_enabled.set_checked(en);
        self.mi_small.set_checked(small);
        for (item, lvl) in self.mi_levels.iter().zip(PRESETS) {
            item.set_checked(lvl == p);
        }
        for (item, m) in self.mi_modes.iter().zip(BoostMode::ALL) {
            item.set_checked(m == mode);
        }
        invalidate(hwnd(&self.popup.handle));
        if self.osd.visible() {
            invalidate(hwnd(&self.osd.handle));
        }
    }

    fn show_osd(&self, text: &str) {
        if !self.with(|st| st.s.show_osd) {
            return;
        }
        self.with(|st| {
            st.osd_text = text.to_owned();
            st.osd_until = Some(Instant::now() + Duration::from_millis(1500));
        });
        let r = work_area(POINT::default(), true);
        let s = monitor_scale(POINT { x: r.left, y: r.top }, true);
        let (w, h) = ((OSD_W * s) as i32, (OSD_H * s) as i32);
        unsafe {
            let hw = hwnd(&self.osd.handle);
            let _ = SetWindowPos(hw, HWND_TOPMOST, self.off(r.left + (r.right - r.left - w) / 2), r.bottom - h - (96.0 * s) as i32, w, h, SWP_NOACTIVATE);
            let _ = ShowWindow(hw, SW_SHOWNOACTIVATE);
            invalidate(hw);
        }
    }

    fn register_hotkeys(&self) {
        if self.preview.get() {
            return;
        }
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
                &format!("Couldn't register hotkeys (already in use?): {}", failed.join(", ")),
                Some(APP),
                Some(nwg::TrayNotificationFlags::WARNING_ICON),
                None,
            );
        }
    }

    fn unregister_hotkeys(&self) {
        let h = hwnd(&self.host.handle);
        for id in [HK_UP, HK_DOWN, HK_TOGGLE] {
            hotkeys::unregister(h, id);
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

    // ------------------------------------------------------------ nwg events (tray, menu, timer)

    fn on_event(&self, evt: nwg::Event, h: nwg::ControlHandle) {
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
                } else if h == self.mi_small.handle {
                    self.toggle_small_speakers();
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
            _ => {}
        }
    }

    fn tick(&self) {
        if self.busy.get() || self.with(|st| st.exiting) {
            return;
        }
        let now = Instant::now();

        if self.popup.visible() && !self.preview.get() {
            let changed = self.with(|st| {
                let m = st.shared.as_ref().map(|s| (s.params().meter_peak.get(), s.params().meter_gr_db.get())).unwrap_or((0.0, 0.0));
                let c = m != st.meter;
                st.meter = m;
                c
            });
            if changed {
                invalidate(hwnd(&self.popup.handle));
            }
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
        if self.popup.visible() && !self.preview.get() {
            self.popup.set_visible(false);
            return;
        }
        if self.with(|st| st.popup_hidden_at.elapsed() < Duration::from_millis(250)) {
            return; // a tray click that just hid the window
        }
        unsafe {
            let h = hwnd(&self.popup.handle);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let wa = work_area(pt, false);
            let s = monitor_scale(pt, false);
            let (w, hgt) = ((POPUP_W * s).round() as i32, (POPUP_H * s).round() as i32);
            let m = (12.0 * s) as i32;
            let x = (pt.x - w / 2).clamp(wa.left + m, wa.right - w - m);
            let y = if pt.y > (wa.top + wa.bottom) / 2 { wa.bottom - hgt - m } else { wa.top + m };
            let _ = SetWindowPos(h, HWND_TOPMOST, self.off(x), y, w, hgt, SWP_NOACTIVATE);
            self.with(|st| {
                st.pv.hover = None;
                st.pv.pressed = None;
            });
            if self.offscreen.get() {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            } else {
                self.popup.set_visible(true);
                let _ = SetForegroundWindow(h);
            }
            invalidate(h);
        }
    }

    fn show_menu(&self) {
        unsafe {
            let _ = SetForegroundWindow(hwnd(&self.host.handle));
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            self.menu.popup(pt.x, pt.y);
        }
    }

    // ------------------------------------------------------------ drawn windows

    fn window_msg(&self, win: Win, msg: u32, w: usize, l: isize) -> Option<isize> {
        let h = match win {
            Win::Popup => hwnd(&self.popup.handle),
            Win::Settings => hwnd(&self.sw.handle),
            Win::Osd => hwnd(&self.osd.handle),
        };
        match msg {
            WM_ERASEBKGND_ => Some(1),
            WM_PAINT_ => {
                self.paint(win, h);
                unsafe {
                    let _ = ValidateRect(h, None);
                }
                Some(0)
            }
            WM_SIZE_ => {
                let (cw, ch) = ((l & 0xFFFF) as u32, ((l >> 16) & 0xFFFF) as u32);
                self.surface(win).borrow_mut().resize(cw, ch);
                invalidate(h);
                None
            }
            WM_DPICHANGED_ => {
                let r = unsafe { &*(l as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                Some(0)
            }
            WM_ACTIVATE_ if win == Win::Popup && (w & 0xFFFF) == 0 && !self.preview.get() => {
                // the popup hides as soon as it loses focus
                self.popup.set_visible(false);
                if let Ok(mut st) = self.st.try_borrow_mut() {
                    if let Some(st) = st.as_mut() {
                        st.popup_hidden_at = Instant::now();
                        st.dragging = false;
                    }
                }
                None
            }
            WM_CLOSE_ if win == Win::Settings => {
                self.close_settings();
                Some(0)
            }
            _ if win == Win::Osd => None,
            WM_MOUSEMOVE_ => {
                let (x, y) = mouse_dip(h, l);
                let dragging = self.with(|st| {
                    track_leave(h, self.view(st, win));
                    st.dragging
                });
                if dragging && win == Win::Popup {
                    self.set_level(level_from_x(x), false);
                } else {
                    let changed = self.with(|st| {
                        let v = self.view(st, win);
                        let hit = v.hit(x, y);
                        let c = hit != v.hover;
                        v.hover = hit;
                        c
                    });
                    if changed {
                        invalidate(h);
                    }
                }
                Some(0)
            }
            WM_MOUSELEAVE_ => {
                self.with(|st| {
                    let v = self.view(st, win);
                    v.hover = None;
                    v.tracking = false;
                });
                invalidate(h);
                Some(0)
            }
            WM_LBUTTONDOWN_ => {
                let (x, y) = mouse_dip(h, l);
                let hit = self.with(|st| {
                    let hit = self.view(st, win).hit(x, y);
                    self.view(st, win).pressed = hit;
                    hit
                });
                if win == Win::Popup && hit == Some(Hit::Slider) {
                    self.with(|st| st.dragging = true);
                    unsafe {
                        SetCapture(h);
                    }
                    self.set_level(level_from_x(x), false);
                }
                if win == Win::Settings && !matches!(hit, Some(Hit::Hotkey(_))) {
                    self.with(|st| st.draft.capture = None);
                    invalidate(h);
                }
                Some(0)
            }
            WM_LBUTTONUP_ => {
                let (x, y) = mouse_dip(h, l);
                let was_drag = self.with(|st| std::mem::replace(&mut st.dragging, false));
                if was_drag {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    invalidate(h);
                    return Some(0);
                }
                let (hit, pressed) = self.with(|st| {
                    let v = self.view(st, win);
                    (v.hit(x, y), v.pressed.take())
                });
                if let Some(hit) = hit.filter(|h| Some(*h) == pressed) {
                    self.click(hit);
                }
                Some(0)
            }
            WM_CAPTURECHANGED_ => {
                self.with(|st| st.dragging = false);
                None
            }
            WM_MOUSEWHEEL_ if win == Win::Popup => {
                let delta = ((w >> 16) & 0xFFFF) as i16;
                let p = self.with(|st| st.s.boost_percent);
                self.set_level(if delta > 0 { p + 10 } else { p.saturating_sub(10) }, false);
                Some(0)
            }
            WM_KEYDOWN_ | WM_SYSKEYDOWN_ => self.key(win, w as u32, true),
            WM_KEYUP_ | WM_SYSKEYUP_ => self.key(win, w as u32, false),
            WM_CHAR_ | WM_SYSCHAR_ if win == Win::Settings && self.with(|st| st.draft.capture.is_some()) => Some(0),
            _ => None,
        }
    }

    fn view<'a>(&self, st: &'a mut State, win: Win) -> &'a mut View {
        match win {
            Win::Popup => &mut st.pv,
            Win::Settings => &mut st.sv,
            Win::Osd => &mut st.ov,
        }
    }

    fn surface(&self, win: Win) -> &RefCell<gfx::Surface> {
        match win {
            Win::Popup => &self.surf_popup,
            Win::Settings => &self.surf_sw,
            Win::Osd => &self.surf_osd,
        }
    }

    fn paint(&self, win: Win, h: HWND) {
        let dpi = 96.0 * scale_of(h);
        let mut surf = self.surface(win).borrow_mut();
        self.with(|st| {
            let theme = st.theme;
            let mut regions = Vec::new();
            surf.paint(h, dpi, &theme, |c| match win {
                Win::Popup => paint_popup(c, st, &mut regions),
                Win::Settings => paint_settings(c, st, &mut regions),
                Win::Osd => paint_osd(c, st),
            });
            self.view(st, win).regions = regions;
        });
    }

    fn click(&self, hit: Hit) {
        match hit {
            Hit::Enabled => {
                let en = self.with(|st| st.s.enabled);
                self.set_enabled(!en, false);
            }
            Hit::Preset(i) => self.set_level(POPUP_PRESETS[i], false),
            Hit::Mode(i) => self.set_mode(BoostMode::ALL[i]),
            Hit::SmallSpeakers => self.toggle_small_speakers(),
            Hit::Settings => {
                self.popup.set_visible(false);
                self.open_settings();
            }
            Hit::Sound => {
                self.popup.set_visible(false);
                shell_open("control.exe", Some("mmsys.cpl"));
            }
            Hit::Slider => {}
            Hit::Autostart | Hit::Osd | Hit::StepDown | Hit::StepUp | Hit::Hotkey(_) | Hit::HotkeyClear(_) => {
                self.with(|st| {
                    let d = &mut st.draft;
                    d.error = None;
                    match hit {
                        Hit::Autostart => d.s.start_with_windows = !d.s.start_with_windows,
                        Hit::Osd => d.s.show_osd = !d.s.show_osd,
                        Hit::StepDown => d.s.step = if d.s.step <= 5 { d.s.step.saturating_sub(1).max(1) } else { d.s.step - 5 },
                        Hit::StepUp => d.s.step = if d.s.step < 5 { d.s.step + 1 } else { (d.s.step + 5).min(100) },
                        Hit::Hotkey(i) => {
                            d.capture = Some(i);
                            d.capture_mods = 0;
                        }
                        Hit::HotkeyClear(i) => *hotkey_mut(&mut d.s, i) = String::new(),
                        _ => {}
                    }
                });
                invalidate(hwnd(&self.sw.handle));
            }
            Hit::Save => self.apply_settings(),
            Hit::Cancel => self.close_settings(),
        }
    }

    fn key(&self, win: Win, vk: u32, down: bool) -> Option<isize> {
        match win {
            Win::Popup if down => {
                let p = self.with(|st| st.s.boost_percent);
                match vk {
                    0x25 | 0x28 => self.set_level(p.saturating_sub(10), false), // ← ↓
                    0x26 | 0x27 => self.set_level(p + 10, false),               // ↑ →
                    0x21 => self.set_level(p + 100, false),                     // PageUp
                    0x22 => self.set_level(p.saturating_sub(100), false),       // PageDown
                    0x24 => self.set_level(MIN_LEVEL, false),                   // Home
                    0x23 => self.set_level(MAX_LEVEL, false),                   // End
                    0x20 => {
                        let en = self.with(|st| st.s.enabled);
                        self.set_enabled(!en, false);
                    }
                    0x1B => self.popup.set_visible(false),
                    _ => return None,
                }
                Some(0)
            }
            Win::Settings => {
                let capture = self.with(|st| st.draft.capture);
                let Some(i) = capture else {
                    if down && vk == 0x1B {
                        self.close_settings();
                        return Some(0);
                    }
                    if down && vk == 0x0D {
                        self.apply_settings();
                        return Some(0);
                    }
                    return None;
                };
                let is_mod = matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5);
                let mods = current_mods();
                self.with(|st| {
                    let d = &mut st.draft;
                    d.capture_mods = mods;
                    if !down || is_mod {
                        return;
                    }
                    match vk {
                        0x1B if mods == 0 => d.capture = None,
                        0x08 | 0x2E if mods == 0 => {
                            *hotkey_mut(&mut d.s, i) = String::new();
                            d.capture = None;
                        }
                        _ => {
                            let standalone = matches!(vk, 0x70..=0x87 | 0xAD..=0xAF | 0x13 | 0x91);
                            match hotkeys::format(mods, vk) {
                                Some(_) if mods == 0 && !standalone => {
                                    d.error = Some("Add Ctrl, Alt, Shift or Win (only F1–F24 work without them).".into())
                                }
                                Some(spec) => {
                                    *hotkey_mut(&mut d.s, i) = spec;
                                    d.capture = None;
                                    d.error = None;
                                }
                                None => d.error = Some("This key isn't supported.".into()),
                            }
                        }
                    }
                });
                invalidate(hwnd(&self.sw.handle));
                Some(0)
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------ installation

    fn reinstall(&self) {
        self.busy.set(true);
        let code = run_elevated("--install");
        self.busy.set(false);
        self.with(|st| st.shared = None); // reconnect to the new shared memory
        self.refresh_status();
        if code == Some(0) {
            self.tray.show("Audio effect reinstalled.", Some(APP), Some(nwg::TrayNotificationFlags::INFO_ICON), None);
        }
    }

    fn uninstall(&self) {
        self.busy.set(true);
        let yes = ask(APP, "Remove Sound Booster from the system?\nAudio devices will be restored to their original settings.");
        let code = if yes { run_elevated("--uninstall --quiet") } else { None };
        self.busy.set(false);
        if code == Some(0) {
            nwg::simple_message(APP, "Sound Booster has been removed.");
            self.exit();
        }
    }

    // ------------------------------------------------------------ settings

    fn open_settings(&self) {
        // while the window is open, global hotkeys are unregistered — otherwise they can't be recorded into a field
        self.unregister_hotkeys();
        self.with(|st| {
            st.draft = Draft { s: st.s.clone(), capture: None, capture_mods: 0, error: None };
            st.sv.hover = None;
        });
        if !self.sw.visible() {
            unsafe {
                let h = hwnd(&self.sw.handle);
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let wa = work_area(pt, false);
                let s = monitor_scale(pt, false);
                let style = WINDOW_STYLE(GetWindowLongW(h, GWL_STYLE) as u32);
                let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
                let mut r = RECT { left: 0, top: 0, right: (SW_W * s).round() as i32, bottom: (SW_H * s).round() as i32 };
                let _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, (96.0 * s) as u32);
                let (w, hgt) = (r.right - r.left, r.bottom - r.top);
                let x = wa.left + (wa.right - wa.left - w) / 2;
                let y = wa.top + (wa.bottom - wa.top - hgt) / 2;
                let _ = SetWindowPos(h, None, self.off(x), y.max(wa.top), w, hgt, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        unsafe {
            if self.offscreen.get() {
                let _ = ShowWindow(hwnd(&self.sw.handle), SW_SHOWNOACTIVATE);
            } else {
                self.sw.set_visible(true);
                let _ = SetForegroundWindow(hwnd(&self.sw.handle));
            }
        }
        invalidate(hwnd(&self.sw.handle));
    }

    fn close_settings(&self) {
        self.with(|st| st.draft.capture = None);
        self.sw.set_visible(false);
        self.register_hotkeys();
    }

    fn apply_settings(&self) {
        let draft = self.with(|st| st.draft.s.clone());
        let keys = [&draft.hotkey_up, &draft.hotkey_down, &draft.hotkey_toggle];
        for (i, a) in keys.iter().enumerate() {
            if !a.is_empty() && keys[i + 1..].iter().any(|b| b.eq_ignore_ascii_case(a)) {
                self.with(|st| st.draft.error = Some(format!("Combination \"{a}\" is used twice.")));
                invalidate(hwnd(&self.sw.handle));
                return;
            }
        }
        self.with(|st| {
            let s = &mut st.s;
            s.step = draft.step;
            s.hotkey_up = draft.hotkey_up.clone();
            s.hotkey_down = draft.hotkey_down.clone();
            s.hotkey_toggle = draft.hotkey_toggle.clone();
            s.start_with_windows = draft.start_with_windows;
            s.show_osd = draft.show_osd;
            s.save();
        });
        self.close_settings();
        if self.preview.get() {
            return;
        }
        if let Err(e) = settings::apply_autostart(draft.start_with_windows) {
            self.tray.show(&format!("Couldn't change autostart: {e}"), Some(APP), Some(nwg::TrayNotificationFlags::WARNING_ICON), None);
        }
        self.push_params();
        self.update_ui();
    }

    // ------------------------------------------------------------ exit

    fn shutdown(&self) {
        let first = self.with(|st| !std::mem::replace(&mut st.exiting, true));
        if !first {
            return;
        }
        // when the app closes, audio returns to its normal level
        self.push_params();
        self.with(|st| st.s.save());
        self.unregister_hotkeys();
        self.tray.set_visibility(false);
    }

    fn exit(&self) {
        self.shutdown();
        nwg::stop_thread_dispatch();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Win {
    Popup,
    Settings,
    Osd,
}

fn hotkey_mut(s: &mut Settings, i: usize) -> &mut String {
    match i {
        0 => &mut s.hotkey_up,
        1 => &mut s.hotkey_down,
        _ => &mut s.hotkey_toggle,
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(st) = self.st.get_mut() {
            crate::icon::destroy(st.icon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_maps_ends_and_steps() {
        assert_eq!(level_from_x(0.0), MIN_LEVEL);
        assert_eq!(level_from_x(POPUP_W), MAX_LEVEL);
        let mid = SLIDER.x + SLIDER.w / 2.0;
        assert_eq!(level_from_x(mid), 550);
        assert_eq!(level_from_x(mid + 1.0) % 10, 0);
    }
}

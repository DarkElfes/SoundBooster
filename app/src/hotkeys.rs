//! Глобальні гарячі клавіші (RegisterHotKey) і розбір рядків на кшталт "Ctrl+Alt+Up".

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};

pub const WM_HOTKEY: u32 = 0x0312;

pub fn parse(spec: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut vk = 0u32;
    for tok in spec.split('+').map(str::trim).filter(|t| !t.is_empty()) {
        let t = tok.to_ascii_lowercase();
        match t.as_str() {
            "ctrl" | "control" => mods |= 0x2,
            "alt" => mods |= 0x1,
            "shift" => mods |= 0x4,
            "win" => mods |= 0x8,
            _ => vk = key_code(&t)?,
        }
    }
    (vk != 0).then_some((mods, vk))
}

fn key_code(t: &str) -> Option<u32> {
    let b = t.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_alphanumeric()) {
        return Some(b[0].to_ascii_uppercase() as u32);
    }
    if let Some(n) = t.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x70 + n - 1);
        }
    }
    if let Some(n) = t.strip_prefix("numpad").and_then(|n| n.parse::<u32>().ok()) {
        if n <= 9 {
            return Some(0x60 + n);
        }
    }
    Some(match t {
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "home" => 0x24,
        "end" => 0x23,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "space" => 0x20,
        "add" | "plus" => 0x6B,
        "subtract" | "minus" => 0x6D,
        "multiply" => 0x6A,
        "divide" => 0x6F,
        "pause" => 0x13,
        "scrolllock" => 0x91,
        "volumeup" => 0xAF,
        "volumedown" => 0xAE,
        "volumemute" => 0xAD,
        _ => return None,
    })
}


/// Назва клавіші для рядка комбінації (обернене до `key_code`). None — клавіша не підтримується.
pub fn key_name(vk: u32) -> Option<String> {
    Some(match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("Numpad{}", vk - 0x60),
        0x26 => "Up".into(),
        0x28 => "Down".into(),
        0x25 => "Left".into(),
        0x27 => "Right".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x20 => "Space".into(),
        0x6B => "Add".into(),
        0x6D => "Subtract".into(),
        0x6A => "Multiply".into(),
        0x6F => "Divide".into(),
        0x13 => "Pause".into(),
        0x91 => "ScrollLock".into(),
        0xAF => "VolumeUp".into(),
        0xAE => "VolumeDown".into(),
        0xAD => "VolumeMute".into(),
        _ => return None,
    })
}

/// Префікс модифікаторів ("Ctrl+Alt+"), біти як у `parse`.
pub fn mods_prefix(mods: u32) -> String {
    let mut s = String::new();
    for (bit, name) in [(0x2, "Ctrl"), (0x1, "Alt"), (0x4, "Shift"), (0x8, "Win")] {
        if mods & bit != 0 {
            s += name;
            s += "+";
        }
    }
    s
}

/// Рядок комбінації, який потім розбирає `parse`.
pub fn format(mods: u32, vk: u32) -> Option<String> {
    Some(mods_prefix(mods) + &key_name(vk)?)
}
pub fn register(hwnd: HWND, id: i32, spec: &str) -> bool {
    match parse(spec) {
        Some((mods, vk)) => unsafe { RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods), vk).is_ok() },
        None => false,
    }
}

pub fn unregister(hwnd: HWND, id: i32) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, id);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses() {
        assert_eq!(super::parse("Ctrl+Alt+Up"), Some((0x3, 0x26)));
        assert_eq!(super::parse("shift + win + f10"), Some((0xC, 0x79)));
        assert_eq!(super::parse("Ctrl+B"), Some((0x2, 'B' as u32)));
        assert_eq!(super::parse("Ctrl+Alt"), None);
        assert_eq!(super::parse("Ctrl+Foo"), None);
    }

    #[test]
    fn format_round_trips() {
        for vk in (0u32..256).filter(|v| super::key_name(*v).is_some()) {
            let s = super::format(0xF, vk).unwrap();
            assert_eq!(super::parse(&s), Some((0xF, vk)), "{s}");
        }
        assert_eq!(super::format(0x3, 0x26).as_deref(), Some("Ctrl+Alt+Up"));
    }
}

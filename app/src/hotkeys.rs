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
}

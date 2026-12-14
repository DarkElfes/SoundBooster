//! Tray icon and application icon as HICONs, drawn by `glyph.rs`.
//! The tray glyph is monochrome like the system tray icons (white on a dark taskbar, near-black on a light one);
//! the waves turn amber above 300% and red above 700%.

use crate::glyph::{self, Style};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON,
};

/// Whether the taskbar uses the light theme (Settings → Personalization → Colors → Windows mode).
pub fn light_taskbar() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("SystemUsesLightTheme"))
        .map(|v| v != 0)
        .unwrap_or(false)
}

/// Tray glyph style for a level.
pub fn tray_style(percent: u32, enabled: bool, light: bool) -> Style {
    let fg = if light { [24, 24, 27] } else { [250, 250, 250] };
    let wave = match percent {
        _ if !enabled => fg,
        0..=300 => fg,
        301..=700 => [245, 158, 11],
        _ => [239, 68, 68],
    };
    let fg = if enabled { fg } else if light { [113, 113, 122] } else { [161, 161, 170] };
    Style { fg, wave, waves: if percent <= 100 { 1 } else { 2 }, muted: !enabled, tile: None }
}

/// Tray icon for the current level, at the system small-icon size.
pub fn make(percent: u32, enabled: bool) -> HICON {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as usize;
    let px = glyph::render(size, tray_style(percent, enabled, light_taskbar()));
    from_rgba(size, &px)
}

/// Application icon (same as the exe's), for windows.
pub fn app(size: usize) -> HICON {
    from_rgba(size, &glyph::app_icon(size))
}

fn from_rgba(size: usize, px: &[[u8; 4]]) -> HICON {
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return HICON::default();
        };
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, size * size * 4);
        for (i, p) in px.iter().enumerate() {
            dst[i * 4..i * 4 + 4].copy_from_slice(&[p[2], p[1], p[0], p[3]]); // BGRA
        }
        let mask_bytes = vec![0u8; size.div_ceil(16) * 2 * size];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bytes.as_ptr() as _));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color);
        let _ = DeleteObject(mask);
        icon
    }
}

pub fn destroy(h: HICON) {
    if !h.is_invalid() {
        unsafe {
            let _ = DestroyIcon(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes sample icons as .ico files to $SOUNDBOOSTER_ICON_DIR (for eyeballing); no-op otherwise.
    #[test]
    fn icon_samples() {
        let Some(dir) = std::env::var_os("SOUNDBOOSTER_ICON_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        let mut samples = vec![("app256", 256usize, glyph::app_icon(256)), ("app32", 32, glyph::app_icon(32))];
        for (light, tag) in [(false, "dark"), (true, "light")] {
            for (p, en) in [(100, true), (250, true), (500, true), (900, true), (250, false)] {
                let name = format!("tray_{tag}_{p}_{en}");
                samples.push((Box::leak(name.into_boxed_str()), 32, glyph::render(32, tray_style(p, en, light))));
            }
        }
        for (name, size, px) in samples {
            let img = glyph::icon_image(size, &px);
            let mut ico = vec![0, 0, 1, 0, 1, 0];
            let dim = if size >= 256 { 0 } else { size as u8 };
            ico.extend_from_slice(&[dim, dim, 0, 0, 1, 0, 32, 0]);
            ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
            ico.extend_from_slice(&22u32.to_le_bytes());
            ico.extend_from_slice(&img);
            std::fs::write(dir.join(format!("{name}.ico")), ico).unwrap();
        }
    }
}

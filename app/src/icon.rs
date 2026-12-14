//! Іконка трею, що малюється програмно: динамік + "хвилі", колір залежить від рівня.

use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO};

/// Колір від зеленого (100%) через жовтий до червоного (1000%).
pub fn level_color(percent: u32, enabled: bool) -> [u8; 3] {
    if !enabled {
        return [140, 140, 140];
    }
    let lerp = |a: [f32; 3], b: [f32; 3], t: f32| {
        [0, 1, 2].map(|i| (a[i] + (b[i] - a[i]) * t) as u8)
    };
    let (green, yellow, red) = ([80., 200., 120.], [240., 200., 60.], [235., 70., 60.]);
    let t = ((percent as f32 - 100.0) / 900.0).clamp(0.0, 1.0);
    if t < 0.5 { lerp(green, yellow, t * 2.0) } else { lerp(yellow, red, (t - 0.5) * 2.0) }
}

fn in_poly(x: f32, y: f32, p: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = p.len() - 1;
    for i in 0..p.len() {
        let ((xi, yi), (xj, yj)) = (p[i], p[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn seg_dist(x: f32, y: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((x - ax - t * dx).powi(2) + (y - ay - t * dy).powi(2)).sqrt()
}

/// Повертає RGBA 32x32 (зверху вниз).
pub fn render(percent: u32, enabled: bool) -> Vec<[u8; 4]> {
    const S: usize = 32;
    const SS: usize = 4; // суперсемплінг для згладжування
    let color = level_color(percent, enabled);
    let waves = if !enabled { 0 } else if percent <= 100 { 1 } else if percent <= 250 { 2 } else { 3 };
    let speaker = [(1.5, 11.0), (8.0, 11.0), (16.0, 4.0), (16.0, 28.0), (8.0, 21.0), (1.5, 21.0)];

    let mut px = vec![[0u8; 4]; S * S];
    for y in 0..S {
        for x in 0..S {
            let (mut main, mut cross) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let fx = x as f32 + (sx as f32 + 0.5) / SS as f32;
                    let fy = y as f32 + (sy as f32 + 0.5) / SS as f32;
                    let mut hit = in_poly(fx, fy, &speaker);
                    let (dx, dy) = (fx - 16.0, fy - 16.0);
                    let d = (dx * dx + dy * dy).sqrt();
                    let ang = dy.atan2(dx).to_degrees().abs();
                    for i in 0..waves {
                        let r = 6.0 + i as f32 * 5.0;
                        if dx > 0.0 && ang <= 50.0 && (d - r).abs() <= 1.4 {
                            hit = true;
                        }
                    }
                    if hit {
                        main += 1;
                    }
                    if !enabled
                        && (seg_dist(fx, fy, (20.0, 11.0), (30.0, 21.0)) <= 1.6
                            || seg_dist(fx, fy, (30.0, 11.0), (20.0, 21.0)) <= 1.6)
                    {
                        cross += 1;
                    }
                }
            }
            let n = (SS * SS) as f32;
            let (am, ac) = (main as f32 / n, cross as f32 / n);
            let red = [235.0, 70.0, 60.0];
            let a = ac + am * (1.0 - ac);
            if a > 0.0 {
                let mix = |i: usize| ((red[i] * ac + color[i] as f32 * am * (1.0 - ac)) / a) as u8;
                px[y * S + x] = [mix(0), mix(1), mix(2), (a * 255.0) as u8];
            }
        }
    }
    px
}

pub fn make(percent: u32, enabled: bool) -> HICON {
    let px = render(percent, enabled);
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 32,
                biHeight: -32,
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
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, 32 * 32 * 4);
        for (i, p) in px.iter().enumerate() {
            dst[i * 4..i * 4 + 4].copy_from_slice(&[p[2], p[1], p[0], p[3]]); // BGRA
        }
        let mask = CreateBitmap(32, 32, 1, 1, Some(vec![0u8; 32 * 4].as_ptr() as _));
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

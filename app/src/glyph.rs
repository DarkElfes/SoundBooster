//! Dependency-free icon rasterizer, shared by the tray icon (`icon.rs`) and `build.rs`
//! (which generates the exe's `.ico`). The glyph is a 24×24 stroke icon in the style of
//! Lucide (shadcn/ui's icon set): a speaker with sound waves, or a cross when muted.

#![allow(dead_code)]

pub type Rgb = [u8; 3];

/// What to draw.
#[derive(Clone, Copy)]
pub struct Style {
    /// Speaker color.
    pub fg: Rgb,
    /// Sound wave color.
    pub wave: Rgb,
    /// 0..=2 waves; ignored when `muted`.
    pub waves: u8,
    /// Cross instead of waves.
    pub muted: bool,
    /// Rounded-square tile behind the glyph: (fill, border).
    pub tile: Option<(Rgb, Rgb)>,
}

const SPEAKER: [(f32, f32); 6] = [(11.0, 5.0), (6.0, 9.0), (2.0, 9.0), (2.0, 15.0), (6.0, 15.0), (11.0, 19.0)];
const STROKE: f32 = 2.0;

fn seg_dist(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}

/// Distance to an arc around (12, 12) of radius `r`, from -45° to +45° (round caps).
fn arc_dist(p: (f32, f32), r: f32) -> f32 {
    let (dx, dy) = (p.0 - 12.0, p.1 - 12.0);
    let ang = dy.atan2(dx);
    let lim = std::f32::consts::FRAC_PI_4;
    if ang.abs() <= lim {
        ((dx * dx + dy * dy).sqrt() - r).abs()
    } else {
        let e = (12.0 + r * lim.cos(), 12.0 + r * lim.sin() * ang.signum());
        ((p.0 - e.0).powi(2) + (p.1 - e.1).powi(2)).sqrt()
    }
}

fn in_poly(p: (f32, f32), poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let ((xi, yi), (xj, yj)) = (poly[i], poly[j]);
        if (yi > p.1) != (yj > p.1) && p.0 < (xj - xi) * (p.1 - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Signed distance to a rounded square [0, s]² with corner radius `r` (negative inside).
fn rrect_sd(p: (f32, f32), s: f32, r: f32) -> f32 {
    let h = s / 2.0;
    let qx = (p.0 - h).abs() - (h - r);
    let qy = (p.1 - h).abs() - (h - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Renders a `size`×`size` RGBA image (straight alpha, top-down rows).
pub fn render(size: usize, st: Style) -> Vec<[u8; 4]> {
    const SS: usize = 4;
    let s = size as f32;
    // glyph box: whole image, or the middle of the tile
    let (gscale, goff) = if st.tile.is_some() { (s * 0.62 / 24.0, s * 0.19) } else { (s / 24.0, 0.0) };
    let border = (s / 32.0).max(1.0);
    let radius = s * 0.225;

    let mut out = vec![[0u8; 4]; size * size];
    for y in 0..size {
        for x in 0..size {
            // coverage of each layer
            let (mut tile, mut inner, mut spk, mut wav, mut cross) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = x as f32 + (sx as f32 + 0.5) / SS as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SS as f32;
                    if st.tile.is_some() {
                        let d = rrect_sd((px, py), s, radius);
                        if d <= 0.0 {
                            tile += 1;
                            if d <= -border {
                                inner += 1;
                            }
                        }
                    }
                    // the glyph spans x ≈ 1..20 of 24, so nudge it right to center it optically on the tile
                    let nudge = if st.tile.is_some() { 1.5 } else { 0.0 };
                    let g = ((px - goff) / gscale - nudge, (py - goff) / gscale);
                    let hw = STROKE / 2.0;
                    let on_outline = (0..SPEAKER.len()).any(|i| seg_dist(g, SPEAKER[i], SPEAKER[(i + 1) % SPEAKER.len()]) <= hw);
                    if on_outline || in_poly(g, &SPEAKER) {
                        spk += 1;
                    }
                    if st.muted {
                        if seg_dist(g, (16.0, 9.0), (22.0, 15.0)) <= hw || seg_dist(g, (22.0, 9.0), (16.0, 15.0)) <= hw {
                            cross += 1;
                        }
                    } else if (st.waves >= 1 && arc_dist(g, 5.0) <= hw) || (st.waves >= 2 && arc_dist(g, 10.0) <= hw) {
                        wav += 1;
                    }
                }
            }
            let n = (SS * SS) as f32;
            // composite back to front: border, tile fill, speaker, waves/cross
            let mut acc = [0f32; 4]; // premultiplied rgb + alpha
            let mut over = |c: Rgb, a: f32| {
                for i in 0..3 {
                    acc[i] = c[i] as f32 / 255.0 * a + acc[i] * (1.0 - a);
                }
                acc[3] = a + acc[3] * (1.0 - a);
            };
            if let Some((fill, edge)) = st.tile {
                over(edge, tile as f32 / n);
                over(fill, inner as f32 / n);
            }
            over(st.fg, spk as f32 / n);
            over(st.wave, wav as f32 / n);
            over(st.fg, cross as f32 / n);
            if acc[3] > 0.0 {
                let c = |i: usize| ((acc[i] / acc[3]).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[y * size + x] = [c(0), c(1), c(2), (acc[3] * 255.0).round() as u8];
            }
        }
    }
    out
}

/// The application icon: white speaker with two waves on a dark zinc tile.
pub fn app_icon(size: usize) -> Vec<[u8; 4]> {
    render(
        size,
        Style { fg: [250, 250, 250], wave: [250, 250, 250], waves: 2, muted: false, tile: Some(([24, 24, 27], [63, 63, 70])) },
    )
}

/// One BMP-format icon image (BITMAPINFOHEADER + BGRA bottom-up + empty AND mask), as stored in .ico/.res.
pub fn icon_image(size: usize, px: &[[u8; 4]]) -> Vec<u8> {
    let mut v = Vec::new();
    let mask_row = size.div_ceil(32) * 4;
    let w32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    w32(&mut v, 40);
    w32(&mut v, size as u32);
    w32(&mut v, size as u32 * 2);
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    w32(&mut v, 0);
    w32(&mut v, (size * size * 4 + mask_row * size) as u32);
    for _ in 0..4 {
        w32(&mut v, 0);
    }
    for y in (0..size).rev() {
        for p in &px[y * size..(y + 1) * size] {
            v.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    v.resize(v.len() + mask_row * size, 0);
    v
}

pub const APP_ICON_SIZES: [usize; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

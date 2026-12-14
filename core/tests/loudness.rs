//! Вимірювання гучності на синтетичній «музиці» (як мастеринг сучасного треку)
//! і на тихому «фільмі». Запуск: cargo test -p booster-core --release --test loudness -- --nocapture

use booster_core::dsp::{BoostMode, BoostProcessor, Params, ParamsRef};

const SR: u32 = 48000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }
}

/// ~10 с «поп-треку»: бочка, бас, малий, хет, пед. Стерео, peak = 1.0, потім «мастеринг»
/// жорстким лімітуванням +6 дБ — як у більшості сучасних треків (crest ~9-10 дБ).
pub fn music() -> Vec<f32> {
    let n = SR as usize * 10;
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let mut out = vec![0f32; n * 2];
    let beat = SR as usize / 2;
    let mut hp_prev = 0.0f32;
    let mut lp = 0.0f32;
    for i in 0..n {
        let t = i as f32 / SR as f32;
        let pb = i % beat;
        let tb = pb as f32 / SR as f32;
        // бочка: свіп 120 -> 50 Гц
        let kick_ph = 2.0 * std::f32::consts::PI * (50.0 * tb + 70.0 * 0.03 * (1.0 - (-tb / 0.03).exp()));
        let kick = 0.9 * kick_ph.sin() * (-tb / 0.15).exp();
        // бас: 55/73 Гц, 3 гармоніки
        let f = if (i / (beat * 4)) % 2 == 0 { 55.0 } else { 73.4 };
        let ph = 2.0 * std::f32::consts::PI * f * t;
        let bass = 0.3 * (ph.sin() + 0.5 * (2.0 * ph).sin() + 0.25 * (3.0 * ph).sin());
        // малий на слабку долю
        let noise = rng.next();
        let snare = if (i / beat) % 2 == 1 { 0.5 * noise * (-tb / 0.08).exp() } else { 0.0 };
        // хет: high-pass шум кожну 1/8
        let hp = noise - hp_prev;
        hp_prev = noise;
        let th = (i % (beat / 2)) as f32 / SR as f32;
        let hat = 0.15 * hp * (-th / 0.02).exp();
        // пед + вокал-подібний тон
        let pad: f32 = [220.0f32, 277.2, 329.6].iter().map(|f| 0.08 * (2.0 * std::f32::consts::PI * f * t).sin()).sum();
        lp += 0.05 * (rng.next() - lp);
        let voc = 0.15 * (2.0 * std::f32::consts::PI * 440.0 * t + 3.0 * lp).sin() * (0.6 + 0.4 * (6.0 * t).sin());
        let l = kick + bass + snare + hat * 0.8 + pad + voc;
        let r = kick + bass + snare + hat * 1.2 + pad * 0.9 + voc;
        out[i * 2] = l;
        out[i * 2 + 1] = r;
    }
    let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
    // «мастеринг»: +6 дБ і м'яке обмеження до 0.98
    for x in out.iter_mut() {
        *x = (*x / peak * 2.0).tanh() * 0.98;
    }
    out
}

/// Тихий «фільм»: мовні сплески -24 дБ RMS, рідкісні гучні піки.
pub fn movie() -> Vec<f32> {
    let n = SR as usize * 10;
    let mut rng = Rng(42);
    let mut out = vec![0f32; n * 2];
    let mut lp = 0.0f32;
    for i in 0..n {
        let t = i as f32 / SR as f32;
        lp += 0.2 * (rng.next() - lp);
        let syll = (0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin()).powi(2);
        let speech = 0.12 * syll * (lp * 2.0 + 0.5 * (2.0 * std::f32::consts::PI * 160.0 * t).sin());
        let bang = if (i % (SR as usize * 3)) < 2000 { 0.6 * rng.next() * (-((i % (SR as usize * 3)) as f32) / 600.0).exp() } else { 0.0 };
        out[i * 2] = speech + bang;
        out[i * 2 + 1] = speech + bang;
    }
    out
}

pub fn rms_db(x: &[f32]) -> f32 {
    let ms = x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len() as f64;
    10.0 * ms.max(1e-12).log10() as f32
}


/// Гучність за BS.1770 (K-зважування, без гейтингу), LUFS. Стерео інтерлівоване, 48 кГц.
pub fn lufs(x: &[f32]) -> f32 {
    let st1 = ([1.53512485958697, -2.69169618940638, 1.19839281085285], [-1.69065929318241, 0.73248077421585]);
    let st2 = ([1.0, -2.0, 1.0], [-1.99004745483398, 0.99007225036621]);
    let mut sum = 0f64;
    for c in 0..2 {
        let mut s1 = [0f64; 4];
        let mut s2 = [0f64; 4];
        for v in x.iter().skip(c).step_by(2) {
            let v = *v as f64;
            let y1 = st1.0[0] * v + st1.0[1] * s1[0] + st1.0[2] * s1[1] - st1.1[0] * s1[2] - st1.1[1] * s1[3];
            s1 = [v, s1[0], y1, s1[2]];
            let y2 = st2.0[0] * y1 + st2.0[1] * s2[0] + st2.0[2] * s2[1] - st2.1[0] * s2[2] - st2.1[1] * s2[3];
            s2 = [y1, s2[0], y2, s2[2]];
            sum += y2 * y2;
        }
    }
    (-0.691 + 10.0 * (sum / (x.len() / 2) as f64).max(1e-12).log10()) as f32
}
/// Обробляє сигнал буферами по 480 кадрів, повертає вихід (без перших 0.5 с).
pub fn process(sig: &[f32], mode: BoostMode, pct: u32, flags: u32) -> Vec<f32> {
    let params = Params::new();
    params.apply(pct, true, mode, flags);
    let mut p = BoostProcessor::new(SR, 2, ParamsRef::Owned(params));
    let mut out = sig.to_vec();
    for chunk in out.chunks_mut(960) {
        p.process(chunk);
    }
    out.split_off(SR as usize)
}

/// THD+N синуса після обробки, %: усе, що не є основною частотою (Goertzel-проєкція).
pub fn thd_n(freq: f32, amp: f32, mode: BoostMode, pct: u32) -> f32 {
    let n = SR as usize * 3;
    let sig: Vec<f32> = (0..n)
        .flat_map(|i| {
            let v = amp * (2.0 * std::f32::consts::PI * freq * i as f32 / SR as f32).sin();
            [v, v]
        })
        .collect();
    let out = process(&sig, mode, pct, 0);
    let mono: Vec<f64> = out.chunks(2).map(|c| c[0] as f64).collect();
    // проєкція на sin/cos основної частоти
    let (mut s, mut c) = (0f64, 0f64);
    for (i, x) in mono.iter().enumerate() {
        let ph = 2.0 * std::f64::consts::PI * freq as f64 * i as f64 / SR as f64;
        s += x * ph.sin();
        c += x * ph.cos();
    }
    let len = mono.len() as f64;
    let (a, b) = (2.0 * s / len, 2.0 * c / len);
    let total: f64 = mono.iter().map(|x| x * x).sum::<f64>() / len;
    let fund = (a * a + b * b) / 2.0;
    (((total - fund).max(0.0) / fund).sqrt() * 100.0) as f32
}

fn report_row(sig: &[f32], base: f32, label: &str, mode: BoostMode, flags: u32) -> Vec<f32> {
    let mut line = format!("  {label:<16}");
    let mut res = vec![];
    for pct in [100, 200, 300, 500, 1000] {
        let out = process(sig, mode, pct, flags);
        let pk = out.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(pk <= 1.0);
        let d = lufs(&out) - base;
        res.push(d);
        line += &format!("  {pct:>4}%: {d:+5.1}");
    }
    println!("{line}");
    res
}

#[test]
fn loudness_report() {
    let mut music_res = vec![];
    for (name, sig) in [("music", music()), ("movie", movie())] {
        let base = lufs(&sig[SR as usize..]);
        println!("\n{name}: input {base:.1} LUFS (зміна гучності, LU)");
        for mode in BoostMode::ALL {
            let r = report_row(&sig, base, &format!("{mode:?}"), mode, 0);
            if name == "music" {
                music_res.push(r);
            }
        }
        report_row(&sig, base, "SuperBoost+small", BoostMode::SuperBoost, booster_core::dsp::flags::SMALL_SPEAKERS);
    }
    println!("\nTHD+N, % (синус, 500%):");
    for mode in BoostMode::ALL {
        println!(
            "  {:<11} 1 kHz@0.5: {:5.2}   60 Hz@0.5: {:5.2}   1 kHz@0.05: {:5.2}",
            format!("{mode:?}"),
            thd_n(1000.0, 0.5, mode, 500),
            thd_n(60.0, 0.5, mode, 500),
            thd_n(1000.0, 0.05, mode, 500)
        );
    }
    // Super Boost на гучній музиці має бути помітно гучнішим за чистий режим (≥ +2 дБ при 500%)
    assert!(music_res[1][3] >= music_res[0][3] + 2.0, "{music_res:?}");
    // чистий режим не повинен спотворювати бас (лімітер не модулює хвилю)
    assert!(thd_n(60.0, 0.5, BoostMode::Limiter, 500) < 3.0);
}

/// Гучність «через динамік ноутбука»: те, що нижче ~150 Гц, він не відтворює.
pub fn lufs_laptop(x: &[f32]) -> f32 {
    let w0 = 2.0 * std::f64::consts::PI * 150.0 / SR as f64;
    let alpha = w0.sin() * std::f64::consts::FRAC_1_SQRT_2;
    let (cw, a0) = (w0.cos(), 1.0 + alpha);
    let b = [(1.0 + cw) / 2.0 / a0, -(1.0 + cw) / a0, (1.0 + cw) / 2.0 / a0];
    let a = [-2.0 * cw / a0, (1.0 - alpha) / a0];
    let mut y = x.to_vec();
    for c in 0..2 {
        let mut s = [0f64; 4];
        for v in y.iter_mut().skip(c).step_by(2) {
            let xv = *v as f64;
            let o = b[0] * xv + b[1] * s[0] + b[2] * s[1] - a[0] * s[2] - a[1] * s[3];
            s = [xv, s[0], o, s[2]];
            *v = o as f32;
        }
    }
    lufs(&y)
}

#[test]
fn small_speakers_report() {
    let sig = music();
    let base = lufs_laptop(&sig[SR as usize..]);
    println!("\nmusic через модель динаміка ноутбука: {base:.1} LUFS");
    for (label, mode, fl) in [
        ("Limiter", BoostMode::Limiter, 0),
        ("Limiter+small", BoostMode::Limiter, booster_core::dsp::flags::SMALL_SPEAKERS),
        ("SuperBoost", BoostMode::SuperBoost, 0),
        ("SuperBoost+small", BoostMode::SuperBoost, booster_core::dsp::flags::SMALL_SPEAKERS),
    ] {
        let mut line = format!("  {label:<16}");
        for pct in [100, 300, 500, 1000] {
            line += &format!("  {pct:>4}%: {:+5.1}", lufs_laptop(&process(&sig, mode, pct, fl)) - base);
        }
        println!("{line}");
    }
}

//! Ядро бустера: підсилення 1x..5x + lookahead-лімітер / компресор.
//! Працює і в трей-програмі (тести), і всередині audiodg.exe (APO).

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum BoostMode {
    /// Підсилення + lookahead-лімітер (чистий звук без кліпінгу).
    Limiter,
    /// Компресор (підтягує тихі місця) + лімітер — максимальна гучність.
    SuperBoost,
    /// Просте множення з жорстким обрізанням (може хрипіти).
    Raw,
}

impl BoostMode {
    pub const ALL: [BoostMode; 3] = [BoostMode::Limiter, BoostMode::SuperBoost, BoostMode::Raw];

    pub fn label(self) -> &'static str {
        match self {
            BoostMode::Limiter => "Чистий (підсилення + лімітер)",
            BoostMode::SuperBoost => "Super Boost (компресор + лімітер)",
            BoostMode::Raw => "Без захисту (може хрипіти)",
        }
    }

    fn from_u32(v: u32) -> Self {
        match v {
            1 => BoostMode::SuperBoost,
            2 => BoostMode::Raw,
            _ => BoostMode::Limiter,
        }
    }
}

#[repr(transparent)]
#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Relaxed)
    }
}

/// Параметри, спільні для трей-програми і APO в audiodg.exe.
/// Лежить у спільній пам'яті, тому `repr(C)`, лише атомарні поля,
/// і **нульові байти = безпечні значення** (100%, увімкнено, чистий режим).
#[repr(C)]
#[derive(Default)]
pub struct Params {
    /// Рівень у відсотках; 0 трактується як 100.
    boost_percent: AtomicU32,
    /// 0 = увімкнено.
    disabled: AtomicU32,
    mode: AtomicU32,
    /// Пік на виході за останній буфер (0..1) — для індикатора.
    pub meter_peak: AtomicF32,
    /// Наскільки лімітер зменшив сигнал, дБ (0 = не працює).
    pub meter_gr_db: AtomicF32,
    /// Лічильник викликів обробки — зростає, поки звук іде через APO.
    pub heartbeat: AtomicU64,
    /// Скільки екземплярів APO зараз обробляють звук.
    pub instances: AtomicU32,
    /// Діагностичні лічильники APO (див. `booster_core::diag`).
    pub diag: [AtomicU32; 15],
}

impl Params {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn apply(&self, percent: u32, enabled: bool, mode: BoostMode) {
        self.boost_percent.store(percent.clamp(1, 1000), Relaxed);
        self.disabled.store(!enabled as u32, Relaxed);
        self.mode.store(mode as u32, Relaxed);
    }

    pub fn gain(&self) -> f32 {
        match self.boost_percent.load(Relaxed) {
            0 => 1.0,
            p => p.min(1000) as f32 / 100.0,
        }
    }

    pub fn enabled(&self) -> bool {
        self.disabled.load(Relaxed) == 0
    }

    pub fn mode(&self) -> BoostMode {
        BoostMode::from_u32(self.mode.load(Relaxed))
    }
}

/// Звідки процесор бере параметри: власна копія або спільна пам'ять.
pub enum ParamsRef {
    Owned(Arc<Params>),
    Shared(&'static Params),
}

impl std::ops::Deref for ParamsRef {
    type Target = Params;
    fn deref(&self) -> &Params {
        match self {
            ParamsRef::Owned(a) => a,
            ParamsRef::Shared(p) => p,
        }
    }
}

const CEILING: f32 = 0.97; // ~ -0.26 dBFS
const COMP_THRESHOLD: f32 = 0.25; // -12 dBFS (після підсилення)
const COMP_RATIO: f32 = 4.0;
const COMP_MAKEUP: f32 = 2.0; // +6 dB

/// Сигнал затримується на 5 мс, а коефіцієнт лімітера встигає плавно зменшитись
/// ще ДО того, як пік дійде до виходу, — тому підсилення до 500% не хрипить.
pub struct BoostProcessor {
    params: ParamsRef,
    ch: usize,
    look: usize,
    delay: Vec<f32>,
    d_pos: usize,
    // монотонна черга для ковзного мінімуму потрібного коефіцієнта
    dq_val: Vec<f32>,
    dq_idx: Vec<u64>,
    dq_head: usize,
    dq_count: usize,
    frame: u64,
    lim_gain: f32,
    smooth_gain: f32,
    comp_env: f32,
    attack: f32,
    release: f32,
    gain_coef: f32,
    comp_att: f32,
    comp_rel: f32,
}

impl BoostProcessor {
    pub const LOOKAHEAD_MS: u32 = 5;

    pub fn new(sample_rate: u32, channels: usize, params: ParamsRef) -> Self {
        let sr = sample_rate.max(8000) as f32;
        let ch = channels.max(1);
        let look = ((sample_rate.max(8000) * Self::LOOKAHEAD_MS / 1000) as usize).max(1);
        Self {
            params,
            ch,
            look,
            delay: vec![0.0; look * ch],
            d_pos: 0,
            dq_val: vec![0.0; look + 2],
            dq_idx: vec![0; look + 2],
            dq_head: 0,
            dq_count: 0,
            frame: 0,
            lim_gain: 1.0,
            smooth_gain: 1.0,
            comp_env: 0.0,
            attack: (-1.0 / (look as f32 * 0.3)).exp(),
            release: (-1.0 / (sr * 0.2)).exp(),
            gain_coef: (-1.0 / (sr * 0.03)).exp(),
            comp_att: (-1.0 / (sr * 0.01)).exp(),
            comp_rel: (-1.0 / (sr * 0.25)).exp(),
        }
    }

    pub fn params(&self) -> &Params {
        &self.params
    }

    /// Скидає внутрішній стан (лінія затримки, огинаючі).
    pub fn reset(&mut self) {
        self.delay.fill(0.0);
        self.d_pos = 0;
        self.dq_head = 0;
        self.dq_count = 0;
        self.frame = 0;
        self.lim_gain = 1.0;
        self.comp_env = 0.0;
    }

    /// Обробляє інтерлівований буфер на місці. Не виділяє пам'ять і не блокує —
    /// безпечно для real-time потоку аудіорушія.
    pub fn process(&mut self, buf: &mut [f32]) {
        let ch = self.ch;
        let on = self.params.enabled();
        let g0 = if on { self.params.gain() } else { 1.0 };
        let mode = self.params.mode();
        let cap = self.dq_val.len();
        let (mut pk, mut min_g) = (0.0f32, 1.0f32);

        for fr in buf.chunks_exact_mut(ch) {
            // плавна зміна рівня без клацань
            self.smooth_gain = g0 + (self.smooth_gain - g0) * self.gain_coef;
            let mut g = self.smooth_gain;

            if on && mode == BoostMode::SuperBoost {
                // рівень після підсилення: тихе підтягується, гучне стискається, лімітер тримає стелю
                let lvl = fr.iter().fold(0.0f32, |m, x| m.max(x.abs())) * g;
                let c = if lvl > self.comp_env { self.comp_att } else { self.comp_rel };
                self.comp_env = lvl + (self.comp_env - lvl) * c;
                // компресор лише ДОДАЄ гучність (ніколи не тихіше за звичайний режим);
                // піки над стелею прибирає lookahead-лімітер нижче
                let mut k = COMP_MAKEUP;
                if self.comp_env > COMP_THRESHOLD {
                    k *= (self.comp_env / COMP_THRESHOLD).powf(1.0 / COMP_RATIO - 1.0);
                }
                g *= k.max(1.0);
            }

            if on && mode == BoostMode::Raw {
                for x in fr.iter_mut() {
                    *x = (*x * g).clamp(-1.0, 1.0);
                    pk = pk.max(x.abs());
                }
                continue;
            }

            // 1) підсилюємо, кладемо в лінію затримки, дістаємо кадр 5 мс тому
            let mut frame_peak = 0.0f32;
            let base = self.d_pos * ch;
            for (c, x) in fr.iter_mut().enumerate() {
                let v = *x * g;
                frame_peak = frame_peak.max(v.abs());
                *x = self.delay[base + c];
                self.delay[base + c] = v;
            }
            self.d_pos = (self.d_pos + 1) % self.look;

            // 2) потрібний коефіцієнт + ковзний мінімум по вікну look
            let req = if frame_peak > CEILING { CEILING / frame_peak } else { 1.0 };
            while self.dq_count > 0 && self.dq_idx[self.dq_head] + (self.look as u64) < self.frame {
                self.dq_head = (self.dq_head + 1) % cap;
                self.dq_count -= 1;
            }
            while self.dq_count > 0 && self.dq_val[(self.dq_head + self.dq_count - 1) % cap] >= req {
                self.dq_count -= 1;
            }
            let back = (self.dq_head + self.dq_count) % cap;
            self.dq_val[back] = req;
            self.dq_idx[back] = self.frame;
            self.dq_count += 1;
            self.frame += 1;

            let target = self.dq_val[self.dq_head];
            let c = if target < self.lim_gain { self.attack } else { self.release };
            self.lim_gain = target + (self.lim_gain - target) * c;
            min_g = min_g.min(self.lim_gain);

            // 3) застосовуємо лімітер; запобіжне обрізання залишкового перевищення
            for x in fr.iter_mut() {
                *x = (*x * self.lim_gain).clamp(-CEILING, CEILING);
                pk = pk.max(x.abs());
            }
        }

        self.params.meter_peak.set(pk);
        self.params.meter_gr_db.set(-20.0 * min_g.max(1e-3).log10());
        self.params.heartbeat.fetch_add(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(mode: BoostMode, amp: f32, percent: u32) -> (f32, f32) {
        let params = Params::new();
        params.apply(percent, true, mode);
        let mut p = BoostProcessor::new(48000, 2, ParamsRef::Owned(params.clone()));
        let mut n = 0u64;
        let mut buf = vec![0f32; 960];
        let mut peak = 0f32;
        for i in 0..150 {
            for f in buf.chunks_exact_mut(2) {
                let v = amp * (2.0 * std::f32::consts::PI * 440.0 * n as f32 / 48000.0).sin();
                f[0] = v;
                f[1] = v;
                n += 1;
            }
            p.process(&mut buf);
            if i >= 100 {
                peak = buf.iter().fold(peak, |m, x| m.max(x.abs()));
            }
        }
        (peak, params.meter_gr_db.get())
    }

    #[test]
    fn zeroed_params_are_passthrough() {
        let p = Params::default();
        assert_eq!(p.gain(), 1.0);
        assert!(p.enabled());
        assert_eq!(p.mode(), BoostMode::Limiter);
    }

    #[test]
    fn never_clips_and_boosts() {
        for mode in BoostMode::ALL {
            for (amp, pct) in [(0.05, 100), (0.05, 500), (0.5, 300), (0.9, 500)] {
                let (peak, gr) = run(mode, amp, pct);
                println!("{mode:?} in={amp} boost={pct}% -> peak={peak:.3} ({:+.1} dBFS), limiter=-{gr:.1} dB", 20.0 * peak.log10());
                assert!(peak <= 1.0, "clipping");
            }
        }
        let (peak, _) = run(BoostMode::Limiter, 0.05, 500);
        assert!((peak - 0.25).abs() < 0.01, "peak {peak}");
        let (peak, gr) = run(BoostMode::Limiter, 0.9, 500);
        assert!(peak <= CEILING + 1e-6 && peak > 0.9 && gr > 10.0);
        // 1000% теж без кліпінгу
        let (peak, _) = run(BoostMode::Limiter, 0.5, 1000);
        assert!(peak <= CEILING + 1e-6, "peak {peak}");
    }

    #[test]
    fn superboost_is_louder_than_limiter() {
        for (amp, pct) in [(0.02, 300), (0.05, 300), (0.1, 300), (0.1, 500), (0.5, 300), (0.3, 1000)] {
            let (lim, _) = run(BoostMode::Limiter, amp, pct);
            let (sup, _) = run(BoostMode::SuperBoost, amp, pct);
            println!("in={amp} {pct}%: limiter {lim:.3}, superboost {sup:.3}");
            assert!(sup >= lim - 1e-3, "superboost quieter: {sup} < {lim}");
            assert!(sup <= CEILING + 1e-6);
        }
    }
}

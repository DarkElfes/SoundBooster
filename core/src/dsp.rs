//! Booster core: 1x..10x gain + lookahead limiter with hold, upward compressor, soft clipper, HPF.
//! Runs both in the tray app (tests) and (as a C++ port) inside audiodg.exe (APO).
//! Any algorithm change must be mirrored in `apo-cpp/SoundBoosterApo.cpp`.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum BoostMode {
    /// Gain + lookahead limiter (clean sound, no clipping).
    Limiter,
    /// RMS compressor + limiter + soft clipper — maximum loudness.
    SuperBoost,
    /// Plain multiplication with hard clipping (may distort).
    Raw,
}

impl BoostMode {
    pub const ALL: [BoostMode; 3] = [BoostMode::Limiter, BoostMode::SuperBoost, BoostMode::Raw];

    pub fn label(self) -> &'static str {
        match self {
            BoostMode::Limiter => "Clean",
            BoostMode::SuperBoost => "Super Boost",
            BoostMode::Raw => "Unprotected",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            BoostMode::Limiter => "Gain + limiter, no distortion",
            BoostMode::SuperBoost => "Compressor + soft clipper: maximum loudness",
            BoostMode::Raw => "Plain gain, distorts on loud audio",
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

/// Bits of `Params::flags`.
pub mod flags {
    /// Cut low frequencies (< ~120 Hz) that small laptop speakers can't reproduce anyway
    /// but that "eat" amplitude headroom. The freed room goes to loudness.
    pub const SMALL_SPEAKERS: u32 = 1;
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

/// Parameters shared by the tray app and the APO in audiodg.exe.
/// Lives in shared memory, hence `repr(C)`, atomic fields only,
/// and **zero bytes = safe values** (100%, enabled, clean mode, no flags).
/// The layout must match `struct Params` in `apo-cpp/SoundBoosterApo.cpp`.
#[repr(C)]
#[derive(Default)]
pub struct Params {
    /// Level in percent; 0 is treated as 100.
    boost_percent: AtomicU32,
    /// 0 = enabled.
    disabled: AtomicU32,
    mode: AtomicU32,
    /// Output peak over the last buffer (0..1) — for the meter.
    pub meter_peak: AtomicF32,
    /// How much the limiter reduced the signal, dB (0 = idle).
    pub meter_gr_db: AtomicF32,
    /// `flags::*` bits (uses former padding before the u64, struct size unchanged).
    flags: AtomicU32,
    /// Processing call counter — grows while audio flows through the APO.
    pub heartbeat: AtomicU64,
    /// How many APO instances are processing audio right now.
    pub instances: AtomicU32,
    /// APO diagnostic counters (see `booster_core::diag`).
    pub diag: [AtomicU32; 15],
}

impl Params {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn apply(&self, percent: u32, enabled: bool, mode: BoostMode, flags: u32) {
        self.boost_percent.store(percent.clamp(1, 1000), Relaxed);
        self.disabled.store(!enabled as u32, Relaxed);
        self.mode.store(mode as u32, Relaxed);
        self.flags.store(flags, Relaxed);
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

    pub fn flags(&self) -> u32 {
        self.flags.load(Relaxed)
    }
}

/// Where the processor takes parameters from: its own copy or shared memory.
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

/// Output ceiling, ~ -0.26 dBFS.
pub const CEILING: f32 = 0.97;

// --- limiter (all modes except "Unprotected")
/// Gain hold after a peak: longer than half a bass period (≥ 45 Hz), so the limiter
/// doesn't modulate the waveform itself (otherwise bass distorts).
const HOLD_MS: f32 = 10.0;
const RELEASE_MS: f32 = 80.0;

// --- Super Boost, step 1: upward compressor (only lifts quiet parts, leaves loud ones alone)
/// RMS level (after gain) that quiet parts are lifted towards.
const UP_TARGET_DB: f32 = -16.0;
/// Fraction of the shortfall to the target that is compensated (0.5 = 2:1 upward ratio).
const UP_AMOUNT: f32 = 0.5;
const UP_MAX_DB: f32 = 12.0;
/// Below this level it's silence/noise — don't boost.
const UP_GATE_DB: f32 = -60.0;

// --- Super Boost, step 2: the limiter lets peaks through up to +N dB over the ceiling, and the soft clipper
// rounds them off. A peak limiter can't make a loud track louder than its built-in
// crest factor (~+3 dB); rounding off the waveform tops is the only way to go further.
const CLIP_HEADROOM_DB: f32 = 4.0;
/// Fraction of the ceiling up to which the clipper is linear.
const CLIP_KNEE: f32 = 0.85;

/// Cutoff for "small speakers".
const HPF_HZ: f32 = 120.0;

fn coef(sr: f32, ms: f32) -> f32 {
    (-1.0 / (sr * ms / 1000.0)).exp()
}

/// Soft limiting: linear up to `CLIP_KNEE`·ceiling, then a tanh knee approaching the ceiling
/// (continuous first derivative — far fewer harsh harmonics than hard clipping).
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    let u = x.abs() / CEILING;
    if u <= CLIP_KNEE {
        return x;
    }
    let r = 1.0 - CLIP_KNEE;
    let y = CLIP_KNEE + r * ((u - CLIP_KNEE) / r).tanh();
    (y * CEILING).copysign(x)
}

/// Upward compressor gain, dB (≥ 0) for RMS level `level_db`.
#[inline]
fn upward_db(level_db: f32) -> f32 {
    if level_db < UP_GATE_DB {
        0.0
    } else {
        ((UP_TARGET_DB - level_db) * UP_AMOUNT).clamp(0.0, UP_MAX_DB)
    }
}

/// The signal is delayed by 5 ms, so the limiter gain has time to ramp down smoothly
/// BEFORE the peak reaches the output — that's why even 1000% doesn't distort.
pub struct BoostProcessor {
    params: ParamsRef,
    ch: usize,
    look: usize,
    /// Sliding-minimum window: lookahead + hold (frames).
    window: u64,
    delay: Vec<f32>,
    d_pos: usize,
    // monotonic queue for the sliding minimum of the required gain
    dq_val: Vec<f32>,
    dq_idx: Vec<u64>,
    dq_head: usize,
    dq_count: usize,
    frame: u64,
    lim_gain: f32,
    smooth_gain: f32,
    up_ms: f32,
    up_gain: f32,
    /// High-pass biquad: b0, b1, b2, a1, a2.
    hp: [f32; 5],
    /// Per-channel filter state: x1, x2, y1, y2.
    hp_state: Vec<[f32; 4]>,
    attack: f32,
    release: f32,
    gain_coef: f32,
    det_att: f32,
    det_rel: f32,
    up_fall: f32,
    up_rise: f32,
}

impl BoostProcessor {
    pub const LOOKAHEAD_MS: u32 = 5;

    pub fn new(sample_rate: u32, channels: usize, params: ParamsRef) -> Self {
        let sr = sample_rate.max(8000) as f32;
        let ch = channels.max(1);
        let look = ((sample_rate.max(8000) * Self::LOOKAHEAD_MS / 1000) as usize).max(1);
        let window = look + (sr * HOLD_MS / 1000.0) as usize;
        // 2nd-order Butterworth high-pass (RBJ cookbook, Q = 1/√2)
        let w0 = 2.0 * std::f32::consts::PI * HPF_HZ / sr;
        let alpha = w0.sin() * std::f32::consts::FRAC_1_SQRT_2;
        let cw = w0.cos();
        let a0 = 1.0 + alpha;
        let hp = [(1.0 + cw) / 2.0 / a0, -(1.0 + cw) / a0, (1.0 + cw) / 2.0 / a0, -2.0 * cw / a0, (1.0 - alpha) / a0];
        Self {
            params,
            ch,
            look,
            window: window as u64,
            delay: vec![0.0; look * ch],
            d_pos: 0,
            dq_val: vec![0.0; window + 2],
            dq_idx: vec![0; window + 2],
            dq_head: 0,
            dq_count: 0,
            frame: 0,
            lim_gain: 1.0,
            smooth_gain: 1.0,
            up_ms: 0.0,
            up_gain: 1.0,
            hp,
            hp_state: vec![[0.0; 4]; ch],
            attack: (-1.0 / (look as f32 * 0.3)).exp(),
            release: coef(sr, RELEASE_MS),
            gain_coef: coef(sr, 30.0),
            det_att: coef(sr, 10.0),
            det_rel: coef(sr, 300.0),
            up_fall: coef(sr, 10.0),
            up_rise: coef(sr, 500.0),
        }
    }

    pub fn params(&self) -> &Params {
        &self.params
    }

    /// Resets internal state (delay line, envelopes, filter).
    pub fn reset(&mut self) {
        self.delay.fill(0.0);
        self.d_pos = 0;
        self.dq_head = 0;
        self.dq_count = 0;
        self.frame = 0;
        self.lim_gain = 1.0;
        self.up_ms = 0.0;
        self.up_gain = 1.0;
        self.hp_state.fill([0.0; 4]);
    }

    /// Processes an interleaved buffer in place. Doesn't allocate or block —
    /// safe for the audio engine's real-time thread.
    pub fn process(&mut self, buf: &mut [f32]) {
        let ch = self.ch;
        let on = self.params.enabled();
        let g0 = if on { self.params.gain() } else { 1.0 };
        let mode = if on { self.params.mode() } else { BoostMode::Limiter };
        let hpf = on && self.params.flags() & flags::SMALL_SPEAKERS != 0;
        let sup = mode == BoostMode::SuperBoost;
        let lim_ceiling = if sup { CEILING * 10f32.powf(CLIP_HEADROOM_DB / 20.0) } else { CEILING };
        let cap = self.dq_val.len();
        let (mut pk, mut min_g) = (0.0f32, 1.0f32);

        for fr in buf.chunks_exact_mut(ch) {
            // smooth level changes without clicks
            self.smooth_gain = g0 + (self.smooth_gain - g0) * self.gain_coef;
            let mut g = self.smooth_gain;

            if hpf {
                let [b0, b1, b2, a1, a2] = self.hp;
                for (x, s) in fr.iter_mut().zip(self.hp_state.iter_mut()) {
                    let y = b0 * *x + b1 * s[0] + b2 * s[1] - a1 * s[2] - a2 * s[3];
                    *s = [*x, s[0], y, s[2]];
                    *x = y;
                }
            }

            if mode == BoostMode::Raw {
                for x in fr.iter_mut() {
                    *x = (*x * g).clamp(-1.0, 1.0);
                    pk = pk.max(x.abs());
                }
                continue;
            }

            if sup {
                // upward compressor: quiet parts (dialogue, fade-outs) are lifted towards the target,
                // loud parts pass unchanged — the limiter and clipper handle them next
                let ms = fr.iter().map(|x| x * x).sum::<f32>() / ch as f32 * g * g;
                let c = if ms > self.up_ms { self.det_att } else { self.det_rel };
                self.up_ms = ms + (self.up_ms - ms) * c;
                let target = 10f32.powf(upward_db(10.0 * (self.up_ms + 1e-12).log10()) / 20.0);
                let c = if target < self.up_gain { self.up_fall } else { self.up_rise };
                self.up_gain = target + (self.up_gain - target) * c;
                g *= self.up_gain;
            }

            // 1) apply gain, push into the delay line, take the frame from 5 ms ago
            let mut frame_peak = 0.0f32;
            let base = self.d_pos * ch;
            for (c, x) in fr.iter_mut().enumerate() {
                let v = *x * g;
                frame_peak = frame_peak.max(v.abs());
                *x = self.delay[base + c];
                self.delay[base + c] = v;
            }
            self.d_pos = (self.d_pos + 1) % self.look;

            // 2) required gain + sliding minimum over the lookahead + hold window
            let req = if frame_peak > lim_ceiling { lim_ceiling / frame_peak } else { 1.0 };
            while self.dq_count > 0 && self.dq_idx[self.dq_head] + self.window < self.frame {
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

            // 3) limiter, (Super Boost) soft clipper, safety clamp
            for x in fr.iter_mut() {
                let mut v = *x * self.lim_gain;
                if sup {
                    v = soft_clip(v);
                }
                *x = v.clamp(-CEILING, CEILING);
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
        params.apply(percent, true, mode, 0);
        let mut p = BoostProcessor::new(48000, 2, ParamsRef::Owned(params.clone()));
        let mut n = 0u64;
        let mut buf = vec![0f32; 960];
        let mut peak = 0f32;
        for i in 0..150 {
            for f in buf.as_chunks_mut::<2>().0 {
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
    fn layout_matches_cpp() {
        assert_eq!(std::mem::size_of::<Params>(), 96);
        assert_eq!(std::mem::offset_of!(Params, flags), 20);
        assert_eq!(std::mem::offset_of!(Params, heartbeat), 24);
        assert_eq!(std::mem::offset_of!(Params, instances), 32);
        assert_eq!(std::mem::offset_of!(Params, diag), 36);
    }

    #[test]
    fn zeroed_params_are_passthrough() {
        let p = Params::default();
        assert_eq!(p.gain(), 1.0);
        assert!(p.enabled());
        assert_eq!(p.mode(), BoostMode::Limiter);
        assert_eq!(p.flags(), 0);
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
        // 1000% doesn't clip either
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

    #[test]
    fn soft_clip_is_monotonic_and_bounded() {
        let mut prev = 0.0f32;
        for i in 0..=2000 {
            let x = i as f32 / 1000.0 * 1.5;
            let y = soft_clip(x);
            assert!(y >= prev - 1e-6 && y <= CEILING, "x={x} y={y}");
            assert_eq!(soft_clip(-x), -y);
            prev = y;
        }
        assert_eq!(soft_clip(0.5), 0.5);
    }

    #[test]
    fn small_speakers_cuts_bass_only() {
        let rms = |freq: f32| {
            let params = Params::new();
            params.apply(100, true, BoostMode::Limiter, flags::SMALL_SPEAKERS);
            let mut p = BoostProcessor::new(48000, 1, ParamsRef::Owned(params));
            let mut buf: Vec<f32> = (0..48000).map(|n| 0.5 * (2.0 * std::f32::consts::PI * freq * n as f32 / 48000.0).sin()).collect();
            p.process(&mut buf);
            let tail = &buf[24000..];
            (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt() / (0.5 / std::f32::consts::SQRT_2)
        };
        assert!(rms(40.0) < 0.15, "40 Hz should be cut: {}", rms(40.0));
        assert!(rms(1000.0) > 0.98, "1 kHz should pass: {}", rms(1000.0));
    }
}

use std::f64::consts::{FRAC_1_SQRT_2, TAU};

use serde::{Deserialize, Serialize};

const MIN_SAMPLE_RATE: f64 = 8_000.0;
const MAX_SAMPLE_RATE: f64 = 384_000.0;
const DEFAULT_SAMPLE_RATE: f64 = 48_000.0;
const MIN_DB: f64 = -120.0;
const MIN_LINEAR: f64 = 1e-6;
const DENORMAL_FLOOR: f64 = 1e-24;
const COEFF_SMOOTH_SEC: f64 = 0.005;
const COEFF_SNAP_EPSILON: f64 = 1e-9;

#[inline]
fn sanitize_sample_rate(sample_rate: f64) -> f64 {
    if sample_rate.is_finite() {
        sample_rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE)
    } else {
        DEFAULT_SAMPLE_RATE
    }
}

#[inline]
fn sanitize_f32(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() { value.clamp(min, max) } else { default }
}

#[inline]
fn sanitize_sample(sample: f32) -> f64 {
    if sample.is_finite() { f64::from(sample) } else { 0.0 }
}

#[inline]
fn flush_denormal(value: f64) -> f64 {
    if value.abs() < DENORMAL_FLOOR || !value.is_finite() { 0.0 } else { value }
}

#[inline]
fn db_to_linear(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

#[inline]
fn linear_to_db(linear: f64) -> f64 {
    if linear <= MIN_LINEAR { MIN_DB } else { 20.0 * linear.log10() }
}

#[inline]
fn time_constant_coeff(time_seconds: f64, sample_rate: f64) -> f64 {
    let samples = (time_seconds * sample_rate).max(1.0);
    (-1.0 / samples).exp()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl BiquadCoeffs {
    const IDENTITY: Self = Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    fn normalize(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        if !a0.is_finite() || a0.abs() < 1e-18 {
            return Self::IDENTITY;
        }
        let inv_a0 = 1.0 / a0;
        Self {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
        }
    }

    fn high_pass(sample_rate: f64, freq_hz: f64, q: f64) -> Self {
        let f0 = freq_hz.clamp(10.0, sample_rate * 0.45);
        let q = q.clamp(0.1, 18.0);
        let omega = TAU * f0 / sample_rate;
        let sin_w = omega.sin();
        let cos_w = omega.cos();
        let alpha = sin_w / (2.0 * q);

        let b0 = (1.0 + cos_w) * 0.5;
        let b1 = -(1.0 + cos_w);
        let b2 = (1.0 + cos_w) * 0.5;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha;

        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn low_shelf(sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-4 {
            return Self::IDENTITY;
        }
        let f0 = freq_hz.clamp(10.0, sample_rate * 0.45);
        let q = q.clamp(0.1, 18.0);
        let a = 10.0_f64.powf(gain_db / 40.0);
        let omega = TAU * f0 / sample_rate;
        let sin_w = omega.sin();
        let cos_w = omega.cos();
        let alpha = sin_w / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha;

        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn peaking_bell(sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-4 {
            return Self::IDENTITY;
        }
        let f0 = freq_hz.clamp(10.0, sample_rate * 0.45);
        let q = q.clamp(0.1, 18.0);
        let a = 10.0_f64.powf(gain_db / 40.0);
        let omega = TAU * f0 / sample_rate;
        let sin_w = omega.sin();
        let cos_w = omega.cos();
        let alpha = sin_w / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha / a;

        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn high_shelf(sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-4 {
            return Self::IDENTITY;
        }
        let f0 = freq_hz.clamp(10.0, sample_rate * 0.45);
        let q = q.clamp(0.1, 18.0);
        let a = 10.0_f64.powf(gain_db / 40.0);
        let omega = TAU * f0 / sample_rate;
        let sin_w = omega.sin();
        let cos_w = omega.cos();
        let alpha = sin_w / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha;

        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn notch(sample_rate: f64, freq_hz: f64, q: f64) -> Self {
        let f0 = freq_hz.clamp(10.0, sample_rate * 0.45);
        let q = q.clamp(0.1, 18.0);
        let omega = TAU * f0 / sample_rate;
        let cos_w = omega.cos();
        let alpha = omega.sin() / (2.0 * q);

        Self::normalize(1.0, -2.0 * cos_w, 1.0, 1.0 + alpha, -2.0 * cos_w, 1.0 - alpha)
    }

    fn band(sample_rate: f64, band: EqBand) -> Self {
        let (freq, q, gain) = (f64::from(band.freq_hz), f64::from(band.q), f64::from(band.gain_db));
        match band.kind {
            EqBandKind::LowShelf => Self::low_shelf(sample_rate, freq, q, gain),
            EqBandKind::Bell => Self::peaking_bell(sample_rate, freq, q, gain),
            EqBandKind::HighShelf => Self::high_shelf(sample_rate, freq, q, gain),
            EqBandKind::Notch => Self::notch(sample_rate, freq, q),
        }
    }

    fn magnitude(&self, omega: f64) -> f64 {
        let (sin1, cos1) = omega.sin_cos();
        let (sin2, cos2) = (2.0 * omega).sin_cos();
        let numerator =
            (self.b0 + self.b1 * cos1 + self.b2 * cos2).hypot(self.b1 * sin1 + self.b2 * sin2);
        let denominator =
            (1.0 + self.a1 * cos1 + self.a2 * cos2).hypot(self.a1 * sin1 + self.a2 * sin2);
        numerator / denominator
    }

    #[inline]
    fn max_diff(self, other: Self) -> f64 {
        (self.b0 - other.b0)
            .abs()
            .max((self.b1 - other.b1).abs())
            .max((self.b2 - other.b2).abs())
            .max((self.a1 - other.a1).abs())
            .max((self.a2 - other.a2).abs())
    }

    #[inline]
    fn step_toward(&mut self, target: Self, alpha: f64) -> bool {
        if self.max_diff(target) <= COEFF_SNAP_EPSILON {
            *self = target;
            return false;
        }
        self.b0 += alpha * (target.b0 - self.b0);
        self.b1 += alpha * (target.b1 - self.b1);
        self.b2 += alpha * (target.b2 - self.b2);
        self.a1 += alpha * (target.a1 - self.a1);
        self.a2 += alpha * (target.a2 - self.a2);
        true
    }
}

#[derive(Clone, Copy, Debug)]
struct StereoBiquad {
    current: BiquadCoeffs,
    target: BiquadCoeffs,
    smoothing: bool,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl StereoBiquad {
    fn new(coeffs: BiquadCoeffs) -> Self {
        Self {
            current: coeffs,
            target: coeffs,
            smoothing: false,
            z1: [0.0; 2],
            z2: [0.0; 2],
        }
    }

    #[inline]
    fn is_idle(&self) -> bool {
        !self.smoothing
            && self.current == BiquadCoeffs::IDENTITY
            && self.z1 == [0.0; 2]
            && self.z2 == [0.0; 2]
    }

    fn set_target(&mut self, coeffs: BiquadCoeffs) {
        self.target = coeffs;
        self.smoothing = self.current.max_diff(coeffs) > COEFF_SNAP_EPSILON;
    }

    fn snap_to_target(&mut self) {
        self.current = self.target;
        self.smoothing = false;
    }

    fn reset(&mut self) {
        self.current = self.target;
        self.smoothing = false;
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    #[inline]
    fn process_frame(&mut self, left: f64, right: f64, smooth_alpha: f64) -> (f64, f64) {
        if self.smoothing {
            self.smoothing = self.current.step_toward(self.target, smooth_alpha);
        }
        let c = self.current;

        let out_l = c.b0 * left + self.z1[0];
        self.z1[0] = flush_denormal(c.b1 * left - c.a1 * out_l + self.z2[0]);
        self.z2[0] = flush_denormal(c.b2 * left - c.a2 * out_l);

        let out_r = c.b0 * right + self.z1[1];
        self.z1[1] = flush_denormal(c.b1 * right - c.a1 * out_r + self.z2[1]);
        self.z2[1] = flush_denormal(c.b2 * right - c.a2 * out_r);

        (out_l, out_r)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EqPreset {
    Flat,
    BroadcastVoice,
    Warmth,
    Presence,
    CrispPodcast,
}

impl EqPreset {
    pub const ALL: [Self; 5] =
        [Self::Flat, Self::BroadcastVoice, Self::Warmth, Self::Presence, Self::CrispPodcast];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::BroadcastVoice => "Broadcast Voice",
            Self::Warmth => "Warmth",
            Self::Presence => "Presence",
            Self::CrispPodcast => "Crisp Podcast",
        }
    }

    pub fn config(self) -> EqConfig {
        let voiced =
            |hpf_freq_hz, low: (f32, f32), mid: (f32, f32, f32), high: (f32, f32)| EqConfig {
                enabled: true,
                hpf_enabled: true,
                hpf_freq_hz,
                bands: three_bands(low, mid, high),
            };
        match self {
            Self::Flat => EqConfig { enabled: true, ..EqConfig::default() },
            Self::BroadcastVoice => voiced(80.0, (150.0, 2.5), (450.0, -2.0, 1.2), (6_000.0, 3.5)),
            Self::Warmth => voiced(60.0, (180.0, 3.5), (350.0, 1.0, 0.9), (8_000.0, -1.5)),
            Self::Presence => voiced(80.0, (120.0, -1.0), (3_000.0, 3.5, 1.4), (9_000.0, 2.5)),
            Self::CrispPodcast => voiced(90.0, (140.0, 1.5), (2_800.0, 2.0, 1.2), (8_500.0, 3.0)),
        }
    }
}

pub const MAX_EQ_BANDS: usize = 31;
pub const EQ_GAIN_LIMIT_DB: f32 = 18.0;
pub const EQ_FREQ_RANGE_HZ: (f32, f32) = (20.0, 20_000.0);
pub const EQ_Q_RANGE: (f32, f32) = (0.25, 10.0);
pub const HPF_FREQ_RANGE_HZ: (f32, f32) = (20.0, 500.0);
const SHELF_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EqBandKind {
    LowShelf,
    #[default]
    Bell,
    HighShelf,
    Notch,
}

impl EqBandKind {
    pub const ALL: [Self; 4] = [Self::LowShelf, Self::Bell, Self::HighShelf, Self::Notch];

    pub const fn has_gain(self) -> bool {
        !matches!(self, Self::Notch)
    }
}

fn default_band_freq() -> f32 {
    1_000.0
}
fn default_band_q() -> f32 {
    1.0
}
fn enabled_by_default() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    #[serde(default)]
    pub kind: EqBandKind,
    #[serde(default = "default_band_freq")]
    pub freq_hz: f32,
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default = "default_band_q")]
    pub q: f32,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

impl EqBand {
    pub const fn new(kind: EqBandKind, freq_hz: f32, gain_db: f32, q: f32) -> Self {
        Self { kind, freq_hz, gain_db, q, enabled: true }
    }

    fn sanitize(self) -> Self {
        Self {
            freq_hz: sanitize_f32(
                self.freq_hz,
                default_band_freq(),
                EQ_FREQ_RANGE_HZ.0,
                EQ_FREQ_RANGE_HZ.1,
            ),
            gain_db: sanitize_f32(self.gain_db, 0.0, -EQ_GAIN_LIMIT_DB, EQ_GAIN_LIMIT_DB),
            q: sanitize_f32(self.q, default_band_q(), EQ_Q_RANGE.0, EQ_Q_RANGE.1),
            ..self
        }
    }
}

pub type EqBands = [Option<EqBand>; MAX_EQ_BANDS];

fn three_bands(low: (f32, f32), mid: (f32, f32, f32), high: (f32, f32)) -> EqBands {
    let mut bands = [None; MAX_EQ_BANDS];
    bands[0] = Some(EqBand::new(EqBandKind::LowShelf, low.0, low.1, SHELF_Q));
    bands[1] = Some(EqBand::new(EqBandKind::Bell, mid.0, mid.1, mid.2));
    bands[2] = Some(EqBand::new(EqBandKind::HighShelf, high.0, high.1, SHELF_Q));
    bands
}

fn default_hpf_freq() -> f32 {
    80.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredEq", into = "StoredEq")]
pub struct EqConfig {
    pub enabled: bool,
    pub hpf_enabled: bool,
    pub hpf_freq_hz: f32,
    pub bands: EqBands,
}

#[derive(Serialize, Deserialize)]
struct StoredEq {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    hpf_enabled: bool,
    #[serde(default = "default_hpf_freq")]
    hpf_freq_hz: f32,
    #[serde(default)]
    bands: Option<Vec<Option<EqBand>>>,
    #[serde(default, skip_serializing)]
    low_freq_hz: Option<f32>,
    #[serde(default, skip_serializing)]
    low_gain_db: Option<f32>,
    #[serde(default, skip_serializing)]
    mid_freq_hz: Option<f32>,
    #[serde(default, skip_serializing)]
    mid_gain_db: Option<f32>,
    #[serde(default, skip_serializing)]
    mid_q: Option<f32>,
    #[serde(default, skip_serializing)]
    high_freq_hz: Option<f32>,
    #[serde(default, skip_serializing)]
    high_gain_db: Option<f32>,
}

impl From<StoredEq> for EqConfig {
    fn from(stored: StoredEq) -> Self {
        let bands = match stored.bands {
            Some(list) => {
                let mut bands = [None; MAX_EQ_BANDS];
                for (slot, band) in bands.iter_mut().zip(list) {
                    *slot = band;
                }
                bands
            }
            None => three_bands(
                (stored.low_freq_hz.unwrap_or(120.0), stored.low_gain_db.unwrap_or(0.0)),
                (
                    stored.mid_freq_hz.unwrap_or(1_000.0),
                    stored.mid_gain_db.unwrap_or(0.0),
                    stored.mid_q.unwrap_or(1.0),
                ),
                (stored.high_freq_hz.unwrap_or(8_000.0), stored.high_gain_db.unwrap_or(0.0)),
            ),
        };
        Self {
            enabled: stored.enabled,
            hpf_enabled: stored.hpf_enabled,
            hpf_freq_hz: stored.hpf_freq_hz,
            bands,
        }
    }
}

impl From<EqConfig> for StoredEq {
    fn from(config: EqConfig) -> Self {
        let used = config.bands.iter().rposition(Option::is_some).map_or(0, |last| last + 1);
        Self {
            enabled: config.enabled,
            hpf_enabled: config.hpf_enabled,
            hpf_freq_hz: config.hpf_freq_hz,
            bands: Some(config.bands[..used].to_vec()),
            low_freq_hz: None,
            low_gain_db: None,
            mid_freq_hz: None,
            mid_gain_db: None,
            mid_q: None,
            high_freq_hz: None,
            high_gain_db: None,
        }
    }
}

impl Default for EqConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            hpf_enabled: false,
            hpf_freq_hz: default_hpf_freq(),
            bands: three_bands((120.0, 0.0), (1_000.0, 0.0, 1.0), (8_000.0, 0.0)),
        }
    }
}

impl EqConfig {
    pub fn sanitize(&self) -> Self {
        Self {
            enabled: self.enabled,
            hpf_enabled: self.hpf_enabled,
            hpf_freq_hz: sanitize_f32(
                self.hpf_freq_hz,
                default_hpf_freq(),
                HPF_FREQ_RANGE_HZ.0,
                HPF_FREQ_RANGE_HZ.1,
            ),
            bands: self.bands.map(|band| band.map(EqBand::sanitize)),
        }
    }

    pub fn add_band(&mut self) -> Option<usize> {
        let slot = self.bands.iter().position(Option::is_none)?;
        let mut edges = [EQ_FREQ_RANGE_HZ.1; MAX_EQ_BANDS + 2];
        edges[0] = EQ_FREQ_RANGE_HZ.0;
        for (edge, band) in edges[1..].iter_mut().zip(self.bands.iter().flatten()) {
            *edge = band.freq_hz;
        }
        edges.sort_by(f32::total_cmp);
        let (low, high) = edges
            .windows(2)
            .map(|pair| (pair[0], pair[1]))
            .max_by(|a, b| (a.1 / a.0).total_cmp(&(b.1 / b.0)))?;
        self.bands[slot] =
            Some(EqBand::new(EqBandKind::Bell, (low * high).sqrt(), 0.0, default_band_q()));
        Some(slot)
    }

    pub fn same_curve(&self, other: &Self) -> bool {
        let close = |a: f32, b: f32| (a - b).abs() <= 0.005 * a.abs().max(b.abs()).max(1.0);
        let mine = self.bands.iter().flatten();
        let theirs = other.bands.iter().flatten();
        self.hpf_enabled == other.hpf_enabled
            && (!self.hpf_enabled || close(self.hpf_freq_hz, other.hpf_freq_hz))
            && mine.clone().count() == theirs.clone().count()
            && mine.zip(theirs).all(|(a, b)| {
                a.kind == b.kind
                    && a.enabled == b.enabled
                    && close(a.freq_hz, b.freq_hz)
                    && (!a.kind.has_gain() || (a.gain_db - b.gain_db).abs() < 0.05)
                    && close(a.q, b.q)
            })
    }

    pub fn response_db<const N: usize>(&self, sample_rate: f64, freqs_hz: [f64; N]) -> [f64; N] {
        let coeffs = BuiltinEq::compute_coeffs(sample_rate, self);
        freqs_hz.map(|freq| {
            let omega = TAU * freq.min(sample_rate * 0.5) / sample_rate;
            let gain: f64 = coeffs.iter().map(|c| c.magnitude(omega)).product();
            linear_to_db(gain)
        })
    }
}

const EQ_STAGES: usize = MAX_EQ_BANDS + 1;

pub struct BuiltinEq {
    sample_rate: f64,
    smooth_alpha: f64,
    config: EqConfig,
    stages: [StereoBiquad; EQ_STAGES],
}

impl BuiltinEq {
    pub fn new(sample_rate: f64, config: EqConfig) -> Self {
        let sample_rate = sanitize_sample_rate(sample_rate);
        let config = config.sanitize();
        let stages = Self::compute_coeffs(sample_rate, &config).map(StereoBiquad::new);
        Self {
            sample_rate,
            smooth_alpha: 1.0 - time_constant_coeff(COEFF_SMOOTH_SEC, sample_rate),
            config,
            stages,
        }
    }

    pub fn config(&self) -> &EqConfig {
        &self.config
    }

    pub fn is_bypassed(&self) -> bool {
        !self.config.enabled
    }

    pub fn set_bypass(&mut self, bypassed: bool) {
        self.config.enabled = !bypassed;
    }

    pub fn set_config(&mut self, config: EqConfig) {
        let config = config.sanitize();
        if config == self.config {
            return;
        }
        self.config = config;
        self.update_targets();
    }

    pub fn apply_preset(&mut self, preset: EqPreset) {
        self.set_config(preset.config());
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        let sample_rate = sanitize_sample_rate(sample_rate);
        if (sample_rate - self.sample_rate).abs() < 1e-6 {
            return;
        }
        self.sample_rate = sample_rate;
        self.smooth_alpha = 1.0 - time_constant_coeff(COEFF_SMOOTH_SEC, sample_rate);
        self.update_targets();
        self.stages.iter_mut().for_each(StereoBiquad::snap_to_target);
    }

    pub fn reset(&mut self) {
        self.stages.iter_mut().for_each(StereoBiquad::reset);
    }

    #[inline]
    pub fn process_frame(&mut self, left: f32, right: f32) -> (f32, f32) {
        if !self.config.enabled {
            return (sanitize_sample(left) as f32, sanitize_sample(right) as f32);
        }
        let alpha = self.smooth_alpha;
        let (mut l, mut r) = (sanitize_sample(left), sanitize_sample(right));
        for stage in &mut self.stages {
            if !stage.is_idle() {
                (l, r) = stage.process_frame(l, r, alpha);
            }
        }
        (l as f32, r as f32)
    }

    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        let len = left.len().min(right.len());
        if !self.config.enabled {
            return;
        }
        for i in 0..len {
            let (l, r) = self.process_frame(left[i], right[i]);
            left[i] = l;
            right[i] = r;
        }
    }

    fn update_targets(&mut self) {
        let coeffs = Self::compute_coeffs(self.sample_rate, &self.config);
        for (stage, coeffs) in self.stages.iter_mut().zip(coeffs) {
            stage.set_target(coeffs);
        }
    }

    fn compute_coeffs(sample_rate: f64, config: &EqConfig) -> [BiquadCoeffs; EQ_STAGES] {
        std::array::from_fn(|stage| match stage.checked_sub(1) {
            None if config.hpf_enabled => {
                BiquadCoeffs::high_pass(sample_rate, f64::from(config.hpf_freq_hz), FRAC_1_SQRT_2)
            }
            None => BiquadCoeffs::IDENTITY,
            Some(slot) => match config.bands[slot] {
                Some(band) if band.enabled => BiquadCoeffs::band(sample_rate, band),
                _ => BiquadCoeffs::IDENTITY,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetectorMode {
    Peak,
    #[default]
    Rms,
}

fn default_comp_threshold() -> f32 {
    -18.0
}
fn default_comp_ratio() -> f32 {
    3.0
}
fn default_comp_attack() -> f32 {
    10.0
}
fn default_comp_release() -> f32 {
    120.0
}
fn default_comp_knee() -> f32 {
    6.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompressorConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_comp_threshold")]
    pub threshold_db: f32,
    #[serde(default = "default_comp_ratio")]
    pub ratio: f32,
    #[serde(default = "default_comp_attack")]
    pub attack_ms: f32,
    #[serde(default = "default_comp_release")]
    pub release_ms: f32,
    #[serde(default = "default_comp_knee")]
    pub knee_db: f32,
    #[serde(default)]
    pub makeup_gain_db: f32,
    #[serde(default)]
    pub detector: DetectorMode,
}

impl Default for CompressorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_db: default_comp_threshold(),
            ratio: default_comp_ratio(),
            attack_ms: default_comp_attack(),
            release_ms: default_comp_release(),
            knee_db: default_comp_knee(),
            makeup_gain_db: 0.0,
            detector: DetectorMode::default(),
        }
    }
}

impl CompressorConfig {
    pub fn sanitize(&self) -> Self {
        Self {
            enabled: self.enabled,
            threshold_db: sanitize_f32(self.threshold_db, default_comp_threshold(), -60.0, 0.0),
            ratio: sanitize_f32(self.ratio, default_comp_ratio(), 1.0, 20.0),
            attack_ms: sanitize_f32(self.attack_ms, default_comp_attack(), 0.1, 200.0),
            release_ms: sanitize_f32(self.release_ms, default_comp_release(), 5.0, 2_000.0),
            knee_db: sanitize_f32(self.knee_db, default_comp_knee(), 0.0, 24.0),
            makeup_gain_db: sanitize_f32(self.makeup_gain_db, 0.0, -12.0, 24.0),
            detector: self.detector,
        }
    }
}

pub struct BuiltinCompressor {
    sample_rate: f64,
    config: CompressorConfig,
    attack_coeff: f64,
    release_coeff: f64,
    rms_coeff: f64,
    knee_start: f64,
    slope: f64,
    makeup_smooth_alpha: f64,
    rms_sq: f64,
    env_gr_db: f64,
    current_makeup_db: f64,
}

impl BuiltinCompressor {
    const RMS_WINDOW_SEC: f64 = 0.005;

    pub fn new(sample_rate: f64, config: CompressorConfig) -> Self {
        let sample_rate = sanitize_sample_rate(sample_rate);
        let config = config.sanitize();
        let current_makeup_db = f64::from(config.makeup_gain_db);
        let mut comp = Self {
            sample_rate,
            config,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            rms_coeff: 0.0,
            knee_start: 0.0,
            slope: 0.0,
            makeup_smooth_alpha: 0.0,
            rms_sq: 0.0,
            env_gr_db: 0.0,
            current_makeup_db,
        };
        comp.recompute_coeffs();
        comp
    }

    pub fn config(&self) -> &CompressorConfig {
        &self.config
    }

    pub fn is_bypassed(&self) -> bool {
        !self.config.enabled
    }

    pub fn set_bypass(&mut self, bypassed: bool) {
        self.config.enabled = !bypassed;
        if bypassed {
            self.env_gr_db = 0.0;
        }
    }

    pub fn set_config(&mut self, config: CompressorConfig) {
        let config = config.sanitize();
        if config == self.config {
            return;
        }
        self.config = config;
        if !self.config.enabled {
            self.env_gr_db = 0.0;
        }
        self.recompute_coeffs();
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        let sample_rate = sanitize_sample_rate(sample_rate);
        if (sample_rate - self.sample_rate).abs() < 1e-6 {
            return;
        }
        self.sample_rate = sample_rate;
        self.recompute_coeffs();
    }

    pub fn reset(&mut self) {
        self.rms_sq = 0.0;
        self.env_gr_db = 0.0;
        self.current_makeup_db = f64::from(self.config.makeup_gain_db);
    }

    pub fn gain_reduction_db(&self) -> f32 {
        if !self.config.enabled { 0.0 } else { self.env_gr_db.max(0.0) as f32 }
    }

    #[inline]
    pub fn process_frame(&mut self, left: f32, right: f32) -> (f32, f32) {
        let l = sanitize_sample(left);
        let r = sanitize_sample(right);
        if !self.config.enabled {
            return (l as f32, r as f32);
        }

        let detector_level = match self.config.detector {
            DetectorMode::Peak => l.abs().max(r.abs()),
            DetectorMode::Rms => {
                let ms = 0.5 * (l * l + r * r);
                self.rms_sq =
                    flush_denormal(self.rms_coeff * self.rms_sq + (1.0 - self.rms_coeff) * ms);
                self.rms_sq.sqrt()
            }
        };

        let target_gr_db = if detector_level < self.knee_start {
            0.0
        } else {
            self.compute_gain_reduction_db(linear_to_db(detector_level))
        };

        let coeff =
            if target_gr_db > self.env_gr_db { self.attack_coeff } else { self.release_coeff };
        self.env_gr_db = flush_denormal(coeff * self.env_gr_db + (1.0 - coeff) * target_gr_db);

        let target_makeup_db = f64::from(self.config.makeup_gain_db);
        self.current_makeup_db +=
            self.makeup_smooth_alpha * (target_makeup_db - self.current_makeup_db);

        let gain_db = self.current_makeup_db - self.env_gr_db;
        if gain_db == 0.0 {
            return (l as f32, r as f32);
        }
        let gain = db_to_linear(gain_db);
        ((l * gain) as f32, (r * gain) as f32)
    }

    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        let len = left.len().min(right.len());
        if !self.config.enabled {
            return;
        }
        for i in 0..len {
            let (l, r) = self.process_frame(left[i], right[i]);
            left[i] = l;
            right[i] = r;
        }
    }

    #[inline]
    fn compute_gain_reduction_db(&self, input_db: f64) -> f64 {
        let threshold = f64::from(self.config.threshold_db);
        let knee = f64::from(self.config.knee_db);
        let overshoot = input_db - threshold;

        if knee > 1e-4 && 2.0 * overshoot < knee {
            let delta = (overshoot + 0.5 * knee).max(0.0);
            self.slope * (delta * delta) / (2.0 * knee)
        } else {
            overshoot.max(0.0) * self.slope
        }
    }

    fn recompute_coeffs(&mut self) {
        self.attack_coeff =
            time_constant_coeff(f64::from(self.config.attack_ms) * 0.001, self.sample_rate);
        self.release_coeff =
            time_constant_coeff(f64::from(self.config.release_ms) * 0.001, self.sample_rate);
        self.rms_coeff = time_constant_coeff(Self::RMS_WINDOW_SEC, self.sample_rate);
        self.knee_start = db_to_linear(
            f64::from(self.config.threshold_db) - 0.5 * f64::from(self.config.knee_db),
        );
        self.slope = 1.0 - 1.0 / f64::from(self.config.ratio);
        self.makeup_smooth_alpha = 1.0 - time_constant_coeff(COEFF_SMOOTH_SEC, self.sample_rate);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateState {
    #[default]
    Closed,
    Open,
    Hold,
}

fn default_gate_open_threshold() -> f32 {
    -40.0
}
fn default_gate_hysteresis() -> f32 {
    6.0
}
fn default_gate_attack() -> f32 {
    2.0
}
fn default_gate_hold() -> f32 {
    80.0
}
fn default_gate_release() -> f32 {
    150.0
}
fn default_gate_range() -> f32 {
    -60.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoiseGateConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_gate_open_threshold")]
    pub open_threshold_db: f32,
    #[serde(default = "default_gate_hysteresis")]
    pub hysteresis_db: f32,
    #[serde(default = "default_gate_attack")]
    pub attack_ms: f32,
    #[serde(default = "default_gate_hold")]
    pub hold_ms: f32,
    #[serde(default = "default_gate_release")]
    pub release_ms: f32,
    #[serde(default = "default_gate_range")]
    pub range_db: f32,
}

impl Default for NoiseGateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            open_threshold_db: default_gate_open_threshold(),
            hysteresis_db: default_gate_hysteresis(),
            attack_ms: default_gate_attack(),
            hold_ms: default_gate_hold(),
            release_ms: default_gate_release(),
            range_db: default_gate_range(),
        }
    }
}

impl NoiseGateConfig {
    pub fn sanitize(&self) -> Self {
        Self {
            enabled: self.enabled,
            open_threshold_db: sanitize_f32(
                self.open_threshold_db,
                default_gate_open_threshold(),
                -80.0,
                0.0,
            ),
            hysteresis_db: sanitize_f32(self.hysteresis_db, default_gate_hysteresis(), 0.0, 24.0),
            attack_ms: sanitize_f32(self.attack_ms, default_gate_attack(), 0.1, 100.0),
            hold_ms: sanitize_f32(self.hold_ms, default_gate_hold(), 0.0, 1_000.0),
            release_ms: sanitize_f32(self.release_ms, default_gate_release(), 5.0, 2_000.0),
            range_db: sanitize_f32(self.range_db, default_gate_range(), -90.0, 0.0),
        }
    }

    pub fn close_threshold_db(&self) -> f32 {
        (self.open_threshold_db - self.hysteresis_db).clamp(-96.0, self.open_threshold_db)
    }
}

pub struct BuiltinNoiseGate {
    sample_rate: f64,
    config: NoiseGateConfig,
    attack_coeff: f64,
    release_coeff: f64,
    detector_release_coeff: f64,
    open_level: f64,
    close_level: f64,
    closed_gain: f64,
    hold_samples: usize,
    hold_remaining: usize,
    detector_env: f64,
    state: GateState,
    current_gain_db: f64,
}

impl BuiltinNoiseGate {
    const DETECTOR_RELEASE_SEC: f64 = 0.015;

    pub fn new(sample_rate: f64, config: NoiseGateConfig) -> Self {
        let sample_rate = sanitize_sample_rate(sample_rate);
        let config = config.sanitize();
        let initial_gain_db = f64::from(config.range_db);
        let mut gate = Self {
            sample_rate,
            config,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            detector_release_coeff: 0.0,
            open_level: 0.0,
            close_level: 0.0,
            closed_gain: 0.0,
            hold_samples: 0,
            hold_remaining: 0,
            detector_env: 0.0,
            state: GateState::Closed,
            current_gain_db: initial_gain_db,
        };
        gate.recompute_coeffs();
        gate
    }

    pub fn config(&self) -> &NoiseGateConfig {
        &self.config
    }

    pub fn is_bypassed(&self) -> bool {
        !self.config.enabled
    }

    pub fn set_bypass(&mut self, bypassed: bool) {
        self.config.enabled = !bypassed;
    }

    pub fn set_config(&mut self, config: NoiseGateConfig) {
        let config = config.sanitize();
        if config == self.config {
            return;
        }
        self.config = config;
        self.recompute_coeffs();
        self.current_gain_db = self.current_gain_db.clamp(f64::from(self.config.range_db), 0.0);
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        let sample_rate = sanitize_sample_rate(sample_rate);
        if (sample_rate - self.sample_rate).abs() < 1e-6 {
            return;
        }
        self.sample_rate = sample_rate;
        self.recompute_coeffs();
    }

    pub fn reset(&mut self) {
        self.detector_env = 0.0;
        self.hold_remaining = 0;
        self.state = GateState::Closed;
        self.current_gain_db = f64::from(self.config.range_db);
    }

    pub fn is_open(&self) -> bool {
        if !self.config.enabled {
            true
        } else {
            matches!(self.state, GateState::Open | GateState::Hold)
        }
    }

    pub fn state(&self) -> GateState {
        self.state
    }

    pub fn attenuation_db(&self) -> f32 {
        if !self.config.enabled { 0.0 } else { (-self.current_gain_db).max(0.0) as f32 }
    }

    #[inline]
    pub fn process_frame(&mut self, left: f32, right: f32) -> (f32, f32) {
        let l = sanitize_sample(left);
        let r = sanitize_sample(right);
        if !self.config.enabled {
            return (l as f32, r as f32);
        }

        let peak = l.abs().max(r.abs());
        if peak > self.detector_env {
            self.detector_env = peak;
        } else {
            self.detector_env = flush_denormal(
                self.detector_release_coeff * self.detector_env
                    + (1.0 - self.detector_release_coeff) * peak,
            );
        }

        match self.state {
            GateState::Closed if self.detector_env >= self.open_level => {
                self.state = GateState::Open
            }
            GateState::Open if self.detector_env < self.close_level => {
                self.hold_remaining = self.hold_samples;
                self.state =
                    if self.hold_remaining == 0 { GateState::Closed } else { GateState::Hold };
            }
            GateState::Hold if self.detector_env >= self.close_level => {
                self.state = GateState::Open
            }
            GateState::Hold => {
                self.hold_remaining -= 1;
                if self.hold_remaining == 0 {
                    self.state = GateState::Closed;
                }
            }
            _ => {}
        }

        let target_db = match self.state {
            GateState::Open | GateState::Hold => 0.0,
            GateState::Closed => f64::from(self.config.range_db),
        };

        if self.current_gain_db == target_db {
            return if target_db == 0.0 {
                (l as f32, r as f32)
            } else {
                ((l * self.closed_gain) as f32, (r * self.closed_gain) as f32)
            };
        }
        let coeff =
            if target_db > self.current_gain_db { self.attack_coeff } else { self.release_coeff };
        self.current_gain_db = coeff * self.current_gain_db + (1.0 - coeff) * target_db;
        if (self.current_gain_db - target_db).abs() < 1e-4 {
            self.current_gain_db = target_db;
        }

        let gain = db_to_linear(self.current_gain_db);
        ((l * gain) as f32, (r * gain) as f32)
    }

    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        let len = left.len().min(right.len());
        if !self.config.enabled {
            return;
        }
        for i in 0..len {
            let (l, r) = self.process_frame(left[i], right[i]);
            left[i] = l;
            right[i] = r;
        }
    }

    fn recompute_coeffs(&mut self) {
        self.attack_coeff =
            time_constant_coeff(f64::from(self.config.attack_ms) * 0.001, self.sample_rate);
        self.release_coeff =
            time_constant_coeff(f64::from(self.config.release_ms) * 0.001, self.sample_rate);
        self.detector_release_coeff =
            time_constant_coeff(Self::DETECTOR_RELEASE_SEC, self.sample_rate);
        self.open_level = db_to_linear(f64::from(self.config.open_threshold_db));
        self.close_level = db_to_linear(f64::from(self.config.close_threshold_db()));
        self.closed_gain = db_to_linear(f64::from(self.config.range_db));
        self.hold_samples =
            (f64::from(self.config.hold_ms) * 0.001 * self.sample_rate).round() as usize;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BuiltinEffectConfig {
    #[serde(default)]
    pub bypass: bool,
    #[serde(default)]
    pub noise_gate: NoiseGateConfig,
    #[serde(default)]
    pub eq: EqConfig,
    #[serde(default)]
    pub compressor: CompressorConfig,
}

impl BuiltinEffectConfig {
    pub fn sanitize(&self) -> Self {
        Self {
            bypass: self.bypass,
            noise_gate: self.noise_gate.sanitize(),
            eq: self.eq.sanitize(),
            compressor: self.compressor.sanitize(),
        }
    }

    pub fn is_active(&self) -> bool {
        !self.bypass && (self.noise_gate.enabled || self.eq.enabled || self.compressor.enabled)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BuiltinEffectMeters {
    pub gate_open: bool,
    pub gate_attenuation_db: f32,
    pub compressor_gain_reduction_db: f32,
}

pub struct BuiltinEffectChain {
    sample_rate: f64,
    bypass: bool,
    bypass_wet: f64,
    bypass_step: f64,
    pub noise_gate: BuiltinNoiseGate,
    pub eq: BuiltinEq,
    pub compressor: BuiltinCompressor,
}

impl BuiltinEffectChain {
    pub fn new(sample_rate: f64, config: BuiltinEffectConfig) -> Self {
        let sample_rate = sanitize_sample_rate(sample_rate);
        let config = config.sanitize();
        let bypass_step = 1.0 / (0.005 * sample_rate).max(1.0);
        Self {
            sample_rate,
            bypass: config.bypass,
            bypass_wet: if config.bypass { 0.0 } else { 1.0 },
            bypass_step,
            noise_gate: BuiltinNoiseGate::new(sample_rate, config.noise_gate),
            eq: BuiltinEq::new(sample_rate, config.eq),
            compressor: BuiltinCompressor::new(sample_rate, config.compressor),
        }
    }

    pub fn config(&self) -> BuiltinEffectConfig {
        BuiltinEffectConfig {
            bypass: self.bypass,
            noise_gate: self.noise_gate.config().clone(),
            eq: self.eq.config().clone(),
            compressor: self.compressor.config().clone(),
        }
    }

    pub fn apply_config(&mut self, config: &BuiltinEffectConfig) {
        let config = config.sanitize();
        self.bypass = config.bypass;
        self.noise_gate.set_config(config.noise_gate);
        self.eq.set_config(config.eq);
        self.compressor.set_config(config.compressor);
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        let sample_rate = sanitize_sample_rate(sample_rate);
        if (sample_rate - self.sample_rate).abs() < 1e-6 {
            return;
        }
        self.sample_rate = sample_rate;
        self.bypass_step = 1.0 / (0.005 * sample_rate).max(1.0);
        self.noise_gate.set_sample_rate(sample_rate);
        self.eq.set_sample_rate(sample_rate);
        self.compressor.set_sample_rate(sample_rate);
    }

    pub fn reset(&mut self) {
        self.noise_gate.reset();
        self.eq.reset();
        self.compressor.reset();
    }

    pub fn is_active(&self) -> bool {
        !self.bypass
            && (!self.noise_gate.is_bypassed()
                || !self.eq.is_bypassed()
                || !self.compressor.is_bypassed())
    }

    pub fn meters(&self) -> BuiltinEffectMeters {
        if self.bypass {
            BuiltinEffectMeters {
                gate_open: true,
                gate_attenuation_db: 0.0,
                compressor_gain_reduction_db: 0.0,
            }
        } else {
            BuiltinEffectMeters {
                gate_open: self.noise_gate.is_open(),
                gate_attenuation_db: self.noise_gate.attenuation_db(),
                compressor_gain_reduction_db: self.compressor.gain_reduction_db(),
            }
        }
    }

    #[inline]
    pub fn process_frame(&mut self, left: f32, right: f32) -> (f32, f32) {
        let dry_l = sanitize_sample(left) as f32;
        let dry_r = sanitize_sample(right) as f32;
        let target_wet = if self.is_active() { 1.0 } else { 0.0 };
        if self.bypass_wet == 0.0 && target_wet == 0.0 {
            return (dry_l, dry_r);
        }
        let diff = target_wet - self.bypass_wet;
        if diff.abs() <= self.bypass_step {
            self.bypass_wet = target_wet;
        } else {
            self.bypass_wet += diff.signum() * self.bypass_step;
        }
        let (l, r) = self.noise_gate.process_frame(dry_l, dry_r);
        let (l, r) = self.eq.process_frame(l, r);
        let (wet_l, wet_r) = self.compressor.process_frame(l, r);
        let w = self.bypass_wet as f32;
        (dry_l + w * (wet_l - dry_l), dry_r + w * (wet_r - dry_r))
    }

    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        if !self.is_active() && self.bypass_wet == 0.0 {
            return;
        }
        let len = left.len().min(right.len());
        for i in 0..len {
            let (l, r) = self.process_frame(left[i], right[i]);
            left[i] = l;
            right[i] = r;
        }
    }

    pub fn process_frames(&mut self, frames: &mut [[f32; 2]]) {
        if !self.is_active() && self.bypass_wet == 0.0 {
            return;
        }
        for frame in frames.iter_mut() {
            let (l, r) = self.process_frame(frame[0], frame[1]);
            frame[0] = l;
            frame[1] = r;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure_eq_gain_db(eq: &mut BuiltinEq, sample_rate: f64, freq_hz: f64) -> f64 {
        let total = (sample_rate * 0.5) as usize;
        let skip = total / 2;
        let mut peak = 0.0_f64;
        for i in 0..total {
            let s = (TAU * freq_hz * i as f64 / sample_rate).sin() as f32;
            let (l, r) = eq.process_frame(s, s);
            assert!((l - r).abs() < 1e-6, "stereo channels should match");
            if i >= skip {
                peak = peak.max(f64::from(l.abs()));
            }
        }
        linear_to_db(peak)
    }

    fn one_band(band: EqBand) -> EqConfig {
        let mut bands = [None; MAX_EQ_BANDS];
        bands[0] = Some(band);
        EqConfig { enabled: true, bands, ..EqConfig::default() }
    }

    #[test]
    fn eq_frequency_response_boost_cut_and_hpf_at_48k_and_96k() {
        for sample_rate in [48_000.0, 96_000.0] {
            let flat = EqConfig { enabled: true, ..EqConfig::default() };
            let check = |config, points: &[(f64, f64, f64)]| {
                let mut eq = BuiltinEq::new(sample_rate, config);
                for &(hz, expected, tolerance) in points {
                    let gain = measure_eq_gain_db(&mut eq, sample_rate, hz);
                    assert!(
                        (gain - expected).abs() < tolerance,
                        "{sample_rate} Hz sample rate, {hz} Hz tone: expected {expected} dB, got {gain} dB"
                    );
                    eq.reset();
                }
            };
            let high_pass = EqConfig { hpf_enabled: true, hpf_freq_hz: 120.0, ..flat };
            let mut eq = BuiltinEq::new(sample_rate, high_pass.clone());
            let gain = measure_eq_gain_db(&mut eq, sample_rate, 30.0);
            assert!(gain < -20.0, "HPF @ {sample_rate}: 30 Hz gain was {gain} dB");
            check(high_pass, &[(120.0, -3.01, 0.25), (1_000.0, 0.0, 0.2)]);
            check(
                one_band(EqBand::new(EqBandKind::LowShelf, 200.0, 6.0, SHELF_Q)),
                &[(40.0, 6.0, 0.4), (4_000.0, 0.0, 0.2)],
            );
            check(
                one_band(EqBand::new(EqBandKind::Bell, 1_000.0, -6.0, 1.5)),
                &[(1_000.0, -6.0, 0.25), (80.0, 0.0, 0.25)],
            );
            check(
                one_band(EqBand::new(EqBandKind::HighShelf, 6_000.0, 6.0, SHELF_Q)),
                &[(14_000.0, 6.0, 0.8), (200.0, 0.0, 0.2)],
            );
        }
    }

    #[test]
    fn notch_and_response_curve_match_the_processed_audio() {
        let config = one_band(EqBand::new(EqBandKind::Notch, 1_000.0, 0.0, 2.0));
        let freqs = [100.0, 900.0, 3_100.0];
        let predicted = config.response_db(48_000.0, freqs);
        let mut eq = BuiltinEq::new(48_000.0, config.clone());
        for (hz, expected) in freqs.into_iter().zip(predicted) {
            let measured = measure_eq_gain_db(&mut eq, 48_000.0, hz);
            assert!((measured - expected).abs() < 0.2, "{hz} Hz: {measured} != {expected}");
            eq.reset();
        }
        assert!(config.response_db(48_000.0, [1_000.0])[0] < -40.0);
    }

    #[test]
    fn three_band_settings_migrate_and_band_slots_survive_a_round_trip() {
        let old = r#"{"enabled":true,"hpf_enabled":true,"hpf_freq_hz":80.0,
            "low_freq_hz":150.0,"low_gain_db":2.5,"mid_freq_hz":450.0,"mid_gain_db":-2.0,
            "mid_q":1.2,"high_freq_hz":6000.0,"high_gain_db":3.5}"#;
        let migrated: EqConfig = serde_json::from_str(old).unwrap();
        assert_eq!(migrated, EqPreset::BroadcastVoice.config());

        let mut edited = migrated;
        edited.bands[1] = None;
        assert_eq!(edited.add_band(), Some(1));
        edited.bands[0] = None;
        let json = serde_json::to_string(&edited).unwrap();
        assert!(!json.contains("low_gain_db"));
        assert_eq!(serde_json::from_str::<EqConfig>(&json).unwrap(), edited);

        edited.bands = [None; MAX_EQ_BANDS];
        let json = serde_json::to_string(&edited).unwrap();
        assert_eq!(serde_json::from_str::<EqConfig>(&json).unwrap(), edited);
    }

    #[test]
    fn bands_stop_at_the_limit_and_new_ones_fill_the_widest_gap() {
        let mut config = EqConfig::default();
        let slot = config.add_band().unwrap();
        let freq = config.bands[slot].unwrap().freq_hz;
        assert!((120.0..1_000.0).contains(&freq) || (20.0..120.0).contains(&freq), "{freq}");
        while config.add_band().is_some() {}
        assert_eq!(config.bands.iter().flatten().count(), MAX_EQ_BANDS);
    }

    #[test]
    fn removing_a_band_returns_the_signal_to_flat() {
        let boosted = one_band(EqBand::new(EqBandKind::Bell, 1_000.0, 12.0, 1.0));
        let mut eq = BuiltinEq::new(48_000.0, boosted.clone());
        eq.set_config(EqConfig { bands: [None; MAX_EQ_BANDS], ..boosted });
        for _ in 0..48_000 {
            eq.process_frame(0.25, 0.25);
        }
        assert_eq!(eq.process_frame(0.25, -0.25), (0.25, -0.25));
        assert!(eq.stages.iter().all(StereoBiquad::is_idle));
    }

    #[test]
    fn eq_presets_and_bypass_behave_as_expected() {
        let mut eq = BuiltinEq::new(48_000.0, EqPreset::BroadcastVoice.config());
        assert!(!eq.is_bypassed());
        let air_gain = measure_eq_gain_db(&mut eq, 48_000.0, 10_000.0);
        assert!(air_gain > 2.0, "Broadcast Voice should boost air band, got {air_gain} dB");

        eq.set_bypass(true);
        assert!(eq.is_bypassed());
        let (l, r) = eq.process_frame(0.42, -0.37);
        assert!((l - 0.42).abs() < 1e-6);
        assert!((r - (-0.37)).abs() < 1e-6);

        for preset in EqPreset::ALL {
            assert!(!preset.name().is_empty());
            let cfg = preset.config();
            assert_eq!(cfg, cfg.sanitize());
        }
    }

    #[test]
    fn compressor_ratio_gain_reduction_makeup_and_stereo_link() {
        for sample_rate in [48_000.0, 96_000.0] {
            let config = CompressorConfig {
                enabled: true,
                threshold_db: -20.0,
                ratio: 4.0,
                attack_ms: 1.0,
                release_ms: 50.0,
                knee_db: 0.0,
                makeup_gain_db: 0.0,
                detector: DetectorMode::Peak,
            };
            let mut comp = BuiltinCompressor::new(sample_rate, config.clone());
            let input_db = -4.0;
            let input_lin = db_to_linear(input_db) as f32;
            let mut last_l = 0.0;
            let mut last_r = 0.0;
            for _ in 0..(sample_rate as usize / 10) {
                (last_l, last_r) = comp.process_frame(input_lin, input_lin * 0.25);
            }

            let expected_gr = 12.0;
            assert!(
                (comp.gain_reduction_db() - expected_gr).abs() < 0.2,
                "@ {sample_rate}: expected ~{expected_gr} dB GR, got {}",
                comp.gain_reduction_db()
            );
            let out_l_db = linear_to_db(f64::from(last_l.abs()));
            assert!(
                (out_l_db - (-16.0)).abs() < 0.2,
                "@ {sample_rate}: expected -16 dB output, got {out_l_db} dB"
            );
            assert!(((last_r / last_l) - 0.25).abs() < 1e-4, "stereo balance must be preserved");

            comp.reset();
            let quiet = db_to_linear(-30.0) as f32;
            for _ in 0..(sample_rate as usize / 20) {
                let (l, _) = comp.process_frame(quiet, quiet);
                last_l = l;
            }
            assert!(comp.gain_reduction_db() < 0.01);
            assert!((last_l - quiet).abs() < 1e-5);

            let mut comp_makeup = BuiltinCompressor::new(
                sample_rate,
                CompressorConfig { makeup_gain_db: 6.0, ..config },
            );
            for _ in 0..(sample_rate as usize / 10) {
                let (l, _) = comp_makeup.process_frame(input_lin, input_lin);
                last_l = l;
            }
            let out_makeup_db = linear_to_db(f64::from(last_l.abs()));
            assert!(
                (out_makeup_db - (-10.0)).abs() < 0.2,
                "@ {sample_rate}: expected -10 dB with +6 dB makeup, got {out_makeup_db} dB"
            );
        }
    }

    #[test]
    fn compressor_soft_knee_and_rms_detector() {
        let mut comp = BuiltinCompressor::new(
            48_000.0,
            CompressorConfig {
                enabled: true,
                threshold_db: -20.0,
                ratio: 4.0,
                attack_ms: 2.0,
                release_ms: 80.0,
                knee_db: 12.0,
                makeup_gain_db: 0.0,
                detector: DetectorMode::Rms,
            },
        );

        let dc_at_thresh = db_to_linear(-20.0) as f32;
        for _ in 0..9_600 {
            comp.process_frame(dc_at_thresh, dc_at_thresh);
        }
        assert!(
            (comp.gain_reduction_db() - 1.125).abs() < 0.15,
            "soft knee at threshold expected ~1.125 dB GR, got {}",
            comp.gain_reduction_db()
        );

        comp.set_bypass(true);
        assert_eq!(comp.gain_reduction_db(), 0.0);
    }

    #[test]
    fn gate_refreshes_thresholds_and_floor_on_reconfiguration() {
        let mut gate = BuiltinNoiseGate::new(48_000.0, NoiseGateConfig::default());
        let mut config = gate.config().clone();
        config.enabled = true;
        config.open_threshold_db = 0.0;
        config.range_db = -20.0;
        gate.set_config(config.clone());
        gate.reset();
        assert_eq!(gate.process_frame(0.5, -0.5), (0.05, -0.05));
        assert_eq!(gate.state(), GateState::Closed);
        config.open_threshold_db = -12.0;
        gate.set_config(config);
        gate.process_frame(0.5, -0.5);
        assert_eq!(gate.state(), GateState::Open);
    }

    #[test]
    fn noise_gate_open_hysteresis_hold_and_close() {
        for sample_rate in [48_000.0, 96_000.0] {
            let mut gate = BuiltinNoiseGate::new(
                sample_rate,
                NoiseGateConfig {
                    enabled: true,
                    open_threshold_db: -30.0,
                    hysteresis_db: 10.0,
                    attack_ms: 1.0,
                    hold_ms: 40.0,
                    release_ms: 20.0,
                    range_db: -60.0,
                },
            );

            let mid = db_to_linear(-35.0) as f32;
            for _ in 0..(sample_rate as usize / 20) {
                gate.process_frame(mid, mid);
            }
            assert!(!gate.is_open(), "@ {sample_rate}: gate should remain closed at -35 dB");
            assert_eq!(gate.state(), GateState::Closed);
            assert!(gate.attenuation_db() > 59.0);

            let loud = db_to_linear(-20.0) as f32;
            for _ in 0..(sample_rate as usize / 20) {
                gate.process_frame(loud, loud);
            }
            assert!(gate.is_open(), "@ {sample_rate}: gate should open at -20 dB");
            assert_eq!(gate.state(), GateState::Open);
            assert!(gate.attenuation_db() < 0.5);

            for _ in 0..(sample_rate as usize / 10) {
                gate.process_frame(mid, mid);
            }
            assert!(gate.is_open(), "@ {sample_rate}: hysteresis should keep gate open at -35 dB");
            assert_eq!(gate.state(), GateState::Open);

            let mut saw_hold = false;
            for _ in 0..(sample_rate as usize / 5) {
                gate.process_frame(0.0, 0.0);
                if gate.state() == GateState::Hold {
                    saw_hold = true;
                    assert!(gate.is_open());
                }
            }
            assert!(saw_hold, "@ {sample_rate}: gate should pass through Hold state");

            for _ in 0..(sample_rate as usize / 2) {
                gate.process_frame(0.0, 0.0);
            }
            assert!(!gate.is_open(), "@ {sample_rate}: gate should be closed after hold+release");
            assert_eq!(gate.state(), GateState::Closed);
            assert!(
                (gate.attenuation_db() - 60.0).abs() < 1.0,
                "@ {sample_rate}: expected ~60 dB attenuation, got {}",
                gate.attenuation_db()
            );
        }
    }

    #[test]
    fn stability_under_extreme_inputs_and_parameter_jumps_48k_and_96k() {
        for sample_rate in [48_000.0, 96_000.0] {
            let mut chain = BuiltinEffectChain::new(
                sample_rate,
                BuiltinEffectConfig {
                    bypass: false,
                    noise_gate: NoiseGateConfig { enabled: true, ..NoiseGateConfig::default() },
                    eq: EqPreset::BroadcastVoice.config(),
                    compressor: CompressorConfig { enabled: true, ..CompressorConfig::default() },
                },
            );

            let mut left = vec![0.0_f32; 256];
            let mut right = vec![0.0_f32; 256];
            left[0] = 1.0;
            right[0] = -1.0;
            left[1] = f32::NAN;
            right[1] = f32::INFINITY;
            left[2] = f32::NEG_INFINITY;
            right[2] = 1e-40;

            chain.process_stereo(&mut left, &mut right);
            for (&l, &r) in left.iter().zip(right.iter()) {
                assert!(l.is_finite(), "left sample non-finite at {sample_rate}");
                assert!(r.is_finite(), "right sample non-finite at {sample_rate}");
            }

            chain.eq.apply_preset(EqPreset::Presence);
            chain.set_sample_rate(if sample_rate == 48_000.0 { 96_000.0 } else { 48_000.0 });
            let mut frames = [[0.25_f32, -0.25_f32]; 128];
            chain.process_frames(&mut frames);
            for [l, r] in frames {
                assert!(l.is_finite() && r.is_finite());
            }
        }
    }

    #[test]
    fn config_serde_round_trip_and_sanitization() {
        let original = BuiltinEffectConfig {
            bypass: false,
            noise_gate: NoiseGateConfig {
                enabled: true,
                open_threshold_db: -38.5,
                hysteresis_db: 7.5,
                attack_ms: 1.5,
                hold_ms: 95.0,
                release_ms: 180.0,
                range_db: -55.0,
            },
            eq: EqPreset::BroadcastVoice.config(),
            compressor: CompressorConfig {
                enabled: true,
                threshold_db: -16.0,
                ratio: 4.5,
                attack_ms: 8.0,
                release_ms: 110.0,
                knee_db: 4.0,
                makeup_gain_db: 3.5,
                detector: DetectorMode::Peak,
            },
        };

        let json = serde_json::to_string(&original).expect("serialize BuiltinEffectConfig");
        let decoded: BuiltinEffectConfig =
            serde_json::from_str(&json).expect("deserialize BuiltinEffectConfig");
        assert_eq!(original, decoded);

        let from_empty: BuiltinEffectConfig =
            serde_json::from_str("{}").expect("empty json should use defaults");
        assert_eq!(from_empty, BuiltinEffectConfig::default());
        assert!(!from_empty.is_active());

        let broken = BuiltinEffectConfig {
            bypass: false,
            noise_gate: NoiseGateConfig {
                enabled: true,
                open_threshold_db: f32::NAN,
                hysteresis_db: -50.0,
                attack_ms: 0.0,
                hold_ms: 99_999.0,
                release_ms: f32::INFINITY,
                range_db: 20.0,
            },
            eq: EqConfig {
                hpf_freq_hz: f32::NAN,
                ..one_band(EqBand::new(EqBandKind::Bell, -10.0, 999.0, 0.0))
            },
            compressor: CompressorConfig {
                enabled: true,
                threshold_db: 50.0,
                ratio: 0.1,
                attack_ms: f32::NAN,
                release_ms: -5.0,
                knee_db: 500.0,
                makeup_gain_db: f32::INFINITY,
                detector: DetectorMode::Rms,
            },
        };
        let sanitized = broken.sanitize();
        assert!(sanitized.eq.hpf_freq_hz.is_finite());
        let band = sanitized.eq.bands[0].unwrap();
        assert_eq!((band.freq_hz, band.gain_db, band.q), (20.0, 18.0, 0.25));
        assert_eq!(sanitized.compressor.ratio, 1.0);
        assert_eq!(sanitized.noise_gate.range_db, 0.0);
    }

    #[test]
    fn chain_bypass_and_meters_work() {
        let mut chain = BuiltinEffectChain::new(48_000.0, BuiltinEffectConfig::default());
        assert!(!chain.is_active());
        let (l, r) = chain.process_frame(0.5, -0.5);
        assert_eq!((l, r), (0.5, -0.5));

        let active_cfg = BuiltinEffectConfig {
            bypass: false,
            noise_gate: NoiseGateConfig {
                enabled: true,
                open_threshold_db: -30.0,
                ..NoiseGateConfig::default()
            },
            eq: EqPreset::Warmth.config(),
            compressor: CompressorConfig {
                enabled: true,
                threshold_db: -24.0,
                ratio: 4.0,
                attack_ms: 1.0,
                detector: DetectorMode::Peak,
                ..CompressorConfig::default()
            },
        };
        chain.apply_config(&active_cfg);
        assert!(chain.is_active());

        let mut left = vec![0.5_f32; 2_048];
        let mut right = vec![0.5_f32; 2_048];
        chain.process_stereo(&mut left, &mut right);

        let meters = chain.meters();
        assert!(meters.gate_open);
        assert!(meters.gate_attenuation_db < 1.0);
        assert!(meters.compressor_gain_reduction_db > 5.0);

        let mut bypassed = active_cfg;
        bypassed.bypass = true;
        chain.apply_config(&bypassed);
        assert!(!chain.is_active());
        let meters = chain.meters();
        assert!(meters.gate_open);
        assert_eq!(meters.gate_attenuation_db, 0.0);
        assert_eq!(meters.compressor_gain_reduction_db, 0.0);
    }
}

use super::*;
use openwave::builtin_dsp::{
    EQ_FREQ_RANGE_HZ, EQ_GAIN_LIMIT_DB, EQ_Q_RANGE, EqBand, EqBandKind, EqConfig,
    HPF_FREQ_RANGE_HZ, MAX_EQ_BANDS,
};
use slint::Model;
use std::fmt::Write;

const HPF: i32 = -1;
const CURVE_POINTS: usize = 241;
const CURVE_SAMPLE_RATE: f64 = 48_000.0;

fn log_position(value: f32, (min, max): (f32, f32)) -> f32 {
    ((value / min).ln() / (max / min).ln()).clamp(0.0, 1.0)
}

fn log_value(position: f32, (min, max): (f32, f32)) -> f32 {
    min * (max / min).powf(position.clamp(0.0, 1.0))
}

fn gain_y(gain_db: f32) -> f32 {
    (0.5 - gain_db / (2.0 * EQ_GAIN_LIMIT_DB)).clamp(0.0, 1.0)
}

fn gain_at_y(y: f32) -> f32 {
    let gain = (0.5 - y.clamp(0.0, 1.0)) * 2.0 * EQ_GAIN_LIMIT_DB;
    (gain * 10.0).round() / 10.0
}

fn line_share(kind: EqBandKind) -> f32 {
    match kind {
        EqBandKind::LowShelf | EqBandKind::HighShelf => 0.5,
        EqBandKind::Bell | EqBandKind::Notch => 1.0,
    }
}

fn line_y(eq: &EqConfig, hz: f32) -> f32 {
    gain_y(eq.response_db(CURVE_SAMPLE_RATE, [f64::from(hz)])[0] as f32)
}

fn freq_label(hz: f32) -> SharedString {
    if hz < 999.5 {
        format!("{hz:.0} Hz").into()
    } else {
        format!("{:.2} kHz", hz / 1_000.0).into()
    }
}

fn drag(eq: &mut EqConfig, slot: i32, x: f32, dy: f32) {
    if slot == HPF {
        let hz = log_value(x, EQ_FREQ_RANGE_HZ);
        eq.hpf_freq_hz = hz.clamp(HPF_FREQ_RANGE_HZ.0, HPF_FREQ_RANGE_HZ.1);
    } else if let Some(band) = band_mut(eq, slot) {
        band.freq_hz = log_value(x, EQ_FREQ_RANGE_HZ);
        if band.kind.has_gain() {
            let change = -dy * 2.0 * EQ_GAIN_LIMIT_DB / line_share(band.kind);
            band.gain_db = (band.gain_db + change).clamp(-EQ_GAIN_LIMIT_DB, EQ_GAIN_LIMIT_DB);
        }
    }
}

fn nudge(eq: &mut EqConfig, slot: i32, freq: i32, gain: i32, q: i32, fine: bool) {
    let octaves = freq as f32 / if fine { 48.0 } else { 12.0 };
    if slot == HPF {
        eq.hpf_freq_hz =
            (eq.hpf_freq_hz * octaves.exp2()).clamp(HPF_FREQ_RANGE_HZ.0, HPF_FREQ_RANGE_HZ.1);
    } else if let Some(band) = band_mut(eq, slot) {
        band.freq_hz =
            (band.freq_hz * octaves.exp2()).clamp(EQ_FREQ_RANGE_HZ.0, EQ_FREQ_RANGE_HZ.1);
        if band.kind.has_gain() {
            band.gain_db = (band.gain_db + gain as f32 * if fine { 0.1 } else { 0.5 })
                .clamp(-EQ_GAIN_LIMIT_DB, EQ_GAIN_LIMIT_DB);
        }
        band.q =
            (band.q * if fine { 1.02_f32 } else { 1.1 }.powi(q)).clamp(EQ_Q_RANGE.0, EQ_Q_RANGE.1);
    }
}

fn set_param(eq: &mut EqConfig, slot: i32, param: EqParam, position: f32) {
    if slot == HPF {
        if param == EqParam::Frequency {
            eq.hpf_freq_hz = log_value(position, HPF_FREQ_RANGE_HZ);
        }
    } else if let Some(band) = band_mut(eq, slot) {
        match param {
            EqParam::Frequency => band.freq_hz = log_value(position, EQ_FREQ_RANGE_HZ),
            EqParam::Gain => band.gain_db = gain_at_y(1.0 - position),
            EqParam::Q => band.q = log_value(position, EQ_Q_RANGE),
        }
    }
}

fn band_mut(eq: &mut EqConfig, slot: i32) -> Option<&mut EqBand> {
    eq.bands.get_mut(usize::try_from(slot).ok()?)?.as_mut()
}

fn row(eq: &EqConfig, band: Option<EqBand>) -> EqBandRow {
    let Some(band) = band else { return EqBandRow::default() };
    EqBandRow {
        used: true,
        enabled: band.enabled,
        kind: EqBandKind::ALL.iter().position(|&kind| kind == band.kind).unwrap_or(0) as i32,
        x: log_position(band.freq_hz, EQ_FREQ_RANGE_HZ),
        y: if band.kind.has_gain() { line_y(eq, band.freq_hz) } else { 0.5 },
        gain: 1.0 - gain_y(band.gain_db),
        q: log_position(band.q, EQ_Q_RANGE),
        freq_label: freq_label(band.freq_hz),
        gain_label: if band.kind.has_gain() {
            format!("{:+.1} dB", band.gain_db).into()
        } else {
            "Notch".into()
        },
        q_label: format!("{:.2}", band.q).into(),
    }
}

fn curve(eq: &EqConfig) -> SharedString {
    let freqs: [f64; CURVE_POINTS] = std::array::from_fn(|i| {
        f64::from(log_value(i as f32 / (CURVE_POINTS - 1) as f32, EQ_FREQ_RANGE_HZ))
    });
    let mut commands = String::with_capacity(CURVE_POINTS * 16);
    for (i, db) in eq.response_db(CURVE_SAMPLE_RATE, freqs).into_iter().enumerate() {
        let x = i as f32 * 1000.0 / (CURVE_POINTS - 1) as f32;
        let y = (0.5 - db as f32 / (2.0 * EQ_GAIN_LIMIT_DB)).clamp(-0.05, 1.05) * 1000.0;
        let command = if i == 0 { 'M' } else { 'L' };
        let _ = write!(commands, "{command} {x:.1} {y:.1} ");
    }
    commands.into()
}

pub(super) fn show(fx: &EffectsState, eq: &EqConfig) {
    let bands = fx.get_eq_bands();
    for (slot, band) in eq.bands.iter().enumerate() {
        let next = row(eq, *band);
        if bands.row_data(slot).as_ref() != Some(&next) {
            bands.set_row_data(slot, next);
        }
    }
    let used = eq.bands.iter().flatten().count();
    fx.set_eq_band_count(used as i32);
    fx.set_eq_full(used == MAX_EQ_BANDS);
    fx.set_eq_on(eq.enabled);
    fx.set_hpf_on(eq.hpf_enabled);
    fx.set_hpf_x(log_position(eq.hpf_freq_hz, EQ_FREQ_RANGE_HZ));
    fx.set_hpf_y(line_y(eq, eq.hpf_freq_hz));
    fx.set_hpf_position(log_position(eq.hpf_freq_hz, HPF_FREQ_RANGE_HZ));
    fx.set_hpf_label(freq_label(eq.hpf_freq_hz));
    fx.set_eq_curve(curve(eq));
    let preset = EqPreset::ALL.iter().position(|preset| preset.config().same_curve(eq));
    fx.set_eq_preset(preset.map_or(-1, |i| i as i32));

    let selected = fx.get_eq_band();
    let exists = if selected == HPF {
        eq.hpf_enabled
    } else {
        usize::try_from(selected).is_ok_and(|slot| eq.bands.get(slot).is_some_and(Option::is_some))
    };
    if !exists {
        let first = eq.bands.iter().position(Option::is_some);
        fx.set_eq_band(first.map_or(-2, |slot| slot as i32));
    }
}

fn edit(
    window: &slint::Weak<MainWindow>,
    mixer: &RefCell<Mixer>,
    change: impl FnOnce(&mut EqConfig),
) {
    let mut edited = None;
    edit_channel_dsp(&mut mixer.borrow_mut(), |dsp| {
        change(&mut dsp.eq);
        edited = Some(dsp.eq.clone());
    });
    if let (Some(window), Some(eq)) = (window.upgrade(), edited) {
        show(&window.global::<EffectsState>(), &eq);
    }
}

fn shape(
    window: &slint::Weak<MainWindow>,
    mixer: &RefCell<Mixer>,
    change: impl FnOnce(&mut EqConfig),
) {
    edit(window, mixer, |eq| {
        change(eq);
        eq.enabled = true;
    });
}

pub(super) fn wire_callbacks(window: &MainWindow, mixer: &Rc<RefCell<Mixer>>) {
    let fx = window.global::<EffectsState>();
    let rows = Rc::new(slint::VecModel::from(vec![EqBandRow::default(); MAX_EQ_BANDS]));
    fx.set_eq_bands(slint::ModelRc::from(rows));

    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_set_eq_preset(move |index| {
        if let Some(&preset) = EqPreset::ALL.get(index as usize) {
            shape(&w, &m, |eq| *eq = preset.config());
        }
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_toggle_hpf(move |on| edit(&w, &m, |eq| eq.hpf_enabled = on));

    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_drag(move |slot, x, y| shape(&w, &m, |eq| drag(eq, slot, x, y)));
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_nudge(move |slot, freq, gain, q, fine| {
        shape(&w, &m, |eq| nudge(eq, slot, freq, gain, q, fine));
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_set_param(move |slot, param, position| {
        shape(&w, &m, |eq| set_param(eq, slot, param, position));
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_set_kind(move |slot, kind| {
        if let Some(&kind) = EqBandKind::ALL.get(kind as usize) {
            shape(&w, &m, |eq| {
                if let Some(band) = band_mut(eq, slot) {
                    band.kind = kind;
                }
            });
        }
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_set_enabled(move |slot, on| {
        shape(&w, &m, |eq| {
            if let Some(band) = band_mut(eq, slot) {
                band.enabled = on;
            }
        });
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_reset_gain(move |slot| {
        shape(&w, &m, |eq| {
            if let Some(band) = band_mut(eq, slot) {
                band.gain_db = 0.0;
            }
        });
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_add(move || {
        let mut added = None;
        shape(&w, &m, |eq| added = eq.add_band());
        if let (Some(window), Some(slot)) = (w.upgrade(), added) {
            let fx = window.global::<EffectsState>();
            fx.set_eq_band(slot as i32);
            fx.set_eq_focus(slot as i32);
        }
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_eq_remove(move |slot| {
        let Ok(index) = usize::try_from(slot) else { return };
        let mut next = None;
        shape(&w, &m, |eq| {
            if let Some(band) = eq.bands.get_mut(index) {
                *band = None;
            }
            let used = |i: &usize| eq.bands[*i].is_some();
            next = (index..MAX_EQ_BANDS).find(used).or_else(|| (0..index).rev().find(used));
        });
        if let (Some(window), Some(next)) = (w.upgrade(), next) {
            let fx = window.global::<EffectsState>();
            fx.set_eq_band(next as i32);
            fx.set_eq_focus(next as i32);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_moves_frequency_and_gain_but_a_notch_has_no_gain() {
        let mut eq = EqConfig::default();
        drag(&mut eq, 1, 0.0, -0.5);
        let band = eq.bands[1].unwrap();
        assert_eq!((band.freq_hz, band.gain_db), (20.0, 18.0));

        eq.bands[1].as_mut().unwrap().kind = EqBandKind::Notch;
        drag(&mut eq, 1, 1.0, 0.5);
        let band = eq.bands[1].unwrap();
        assert!((band.freq_hz - 20_000.0).abs() < 1.0);
        assert_eq!(band.gain_db, 18.0);
    }

    #[test]
    fn dots_sit_on_the_line_and_follow_the_pointer() {
        let mut eq = EqPreset::BroadcastVoice.config();
        for slot in 0..3 {
            let band = eq.bands[slot].unwrap();
            let before = line_y(&eq, band.freq_hz);
            let x = log_position(band.freq_hz, EQ_FREQ_RANGE_HZ);
            drag(&mut eq, slot as i32, x, -0.1);
            let after = line_y(&eq, eq.bands[slot].unwrap().freq_hz);
            assert!((before - after - 0.1).abs() < 0.005, "slot {slot}: {before} to {after}");
        }
    }

    #[test]
    fn steps_and_high_pass_stay_in_range() {
        let mut eq = EqConfig::default();
        nudge(&mut eq, 1, 12, 1, 1, false);
        let band = eq.bands[1].unwrap();
        assert!((band.freq_hz - 2_000.0).abs() < 0.1);
        assert_eq!((band.gain_db, band.q), (0.5, 1.1));
        nudge(&mut eq, 1, 0, 1_000, 1_000, false);
        let band = eq.bands[1].unwrap();
        assert_eq!((band.gain_db, band.q), (18.0, 10.0));

        drag(&mut eq, HPF, 1.0, 0.0);
        assert_eq!(eq.hpf_freq_hz, 500.0);
        nudge(&mut eq, HPF, -1_000, 0, 0, false);
        assert_eq!(eq.hpf_freq_hz, 20.0);
        let before = eq.clone();
        drag(&mut eq, 30, 0.5, 0.5);
        nudge(&mut eq, -2, 1, 1, 1, false);
        assert_eq!(eq, before);
    }

    #[test]
    fn positions_round_trip() {
        for position in [0.0, 0.25, 0.5, 1.0] {
            let hz = log_value(position, EQ_FREQ_RANGE_HZ);
            assert!((log_position(hz, EQ_FREQ_RANGE_HZ) - position).abs() < 1e-5);
        }
        assert_eq!(gain_at_y(gain_y(6.0)), 6.0);
    }
}

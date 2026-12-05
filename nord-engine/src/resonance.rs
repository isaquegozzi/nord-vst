//! Optional **experimental** sympathetic string interaction model.
//!
//! Nord documents two separate forms of string resonance: recorded pedal-down
//! PCM (NPNO bank 1, already supported by the decoder) and *simulated*
//! sympathetic vibration of undamped strings. The code below sketches the
//! latter through an excited, damped modal resonator bank. Its coefficients
//! have NOT been recovered from Nord hardware. Off is fully dry.
//!
//! This is deliberately a bounded, allocation-free, lock-free real-time DSP
//! implementation. States are computed at Engine initialization; changing
//! pedal/notes/amount never constructs filters.

use std::array;

const LOW_NOTE: usize = 21;
const STRINGS: usize = 88;
const MODES: usize = 3;
// A string's higher modes are much less audible than its fundamental. Equal
// excitation of all three modes made large pedal-down chords sound metallic.
const HARMONIC_GAINS: [f64; MODES] = [0.72, 0.20, 0.08];
const WET_GAIN: f64 = 0.028;

#[derive(Clone, Copy)]
struct Mode {
    b0: f64,
    a1: f64,
    a2: f64,
    gain: f64,
    z1: f64,
    z2: f64,
}

impl Mode {
    fn new(sample_rate: f64, hz: f64, harmonic: usize) -> Self {
        // Constant-peak-gain bandpass with a bounded, SHORT decay. The former
        // Q=45..950 left high harmonics singing like metallic oscillators.
        // Decay also decreases with harmonic number and absolute pitch.
        let decay_seconds = 0.20 / (harmonic as f64).sqrt();
        let q = (std::f64::consts::PI * hz * decay_seconds).clamp(16.0, 160.0);
        // Above this limit high partials would be near Nyquist (or fold onto
        // a single frequency at low host sample rates). Silence those modes.
        let gain = if hz < sample_rate * 0.42 {
            HARMONIC_GAINS[harmonic - 1]
        } else {
            0.0
        };
        let hz = hz.min(sample_rate * 0.42);
        let omega = std::f64::consts::TAU * hz / sample_rate;
        let alpha = omega.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            a1: -2.0 * omega.cos() / a0,
            a2: (1.0 - alpha) / a0,
            gain,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        if self.gain == 0.0 {
            return 0.0;
        }
        let y = self.b0 * x + self.z1;
        self.z1 = -self.a1 * y + self.z2;
        self.z2 = -self.b0 * x - self.a2 * y;
        if self.z1.abs() < 1e-19 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-19 {
            self.z2 = 0.0;
        }
        y * self.gain
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

struct ModalString {
    modes: [Mode; MODES],
    gate: f32,
    note: u8,
    level: f64,
}

pub(crate) struct SympatheticResonance {
    strings: [ModalString; STRINGS],
    keys: [bool; 128],
    sostenuto_keys: [bool; 128],
    /// MIDI CC64 is continuous; the voice's physical damper threshold remains
    /// a separate behavior in the NPNO PCM voice engine.
    pedal_position: f32,
    current_amount: f32,
    target: f32,
    slew: f32,
    gate_slew: f32,
}

impl SympatheticResonance {
    pub(crate) fn new(sample_rate: f64) -> Self {
        let sample_rate = sample_rate.max(8000.0);
        let strings = array::from_fn(|idx| {
            let note = (idx + LOW_NOTE) as u8;
            let hz = 440.0 * 2.0_f64.powf((note as f64 - 69.0) / 12.0);
            ModalString {
                note,
                gate: 0.0,
                // Bass strings should not add a low rumble, and treble
                // resonances should not accumulate into glassy overtones.
                // The continuous weighting avoids a timbre jump at a split.
                level: (0.75 + 0.25 * ((note as f64 - 21.0) / 24.0).clamp(0.0, 1.0))
                    / (1.0 + ((note as f64 - 69.0).max(0.0) / 30.0).powi(2)),
                modes: array::from_fn(|harmonic| {
                    Mode::new(sample_rate, hz * (harmonic + 1) as f64, harmonic + 1)
                }),
            }
        });
        Self {
            strings,
            keys: [false; 128],
            sostenuto_keys: [false; 128],
            pedal_position: 0.0,
            current_amount: 0.0,
            target: 0.0,
            slew: 1.0 / (0.025 * sample_rate as f32),
            gate_slew: 1.0 / (0.020 * sample_rate as f32),
        }
    }

    pub(crate) fn set_amount(&mut self, amount: f32) {
        self.target = if amount.is_finite() {
            amount.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    pub(crate) fn amount(&self) -> f32 {
        self.target
    }

    pub(crate) fn note_on(&mut self, note: u8) {
        self.keys[note as usize] = true;
    }

    pub(crate) fn note_off(&mut self, note: u8) {
        self.keys[note as usize] = false;
    }

    pub(crate) fn sustain_position(&mut self, position: u8) {
        let fraction = f32::from(position.min(127)) / 127.0;
        self.pedal_position = fraction * fraction;
    }

    pub(crate) fn sostenuto(&mut self, note: u8, captured: bool) {
        self.sostenuto_keys[note as usize] = captured;
    }

    pub(crate) fn all_notes_off(&mut self) {
        self.keys.fill(false);
        self.sostenuto_keys.fill(false);
        self.pedal_position = 0.0;
        // Let the ordinary 20 ms damper ramp close energized modes. Clearing
        // filter states immediately here creates a discontinuity on MIDI
        // All Notes Off while sympathetic strings are still audible.
    }

    #[inline]
    pub(crate) fn process(&mut self, dry: [f32; 2]) -> [f32; 2] {
        if self.target == 0.0 && self.current_amount == 0.0 {
            return dry;
        }
        let diff = self.target - self.current_amount;
        self.current_amount += diff.clamp(-self.slew, self.slew);
        // Once the fade reaches zero, discard old energy. Re-enabling the
        // effect later must not resurrect a previous chord from stale poles.
        if self.current_amount == 0.0 {
            for string in &mut self.strings {
                for mode in &mut string.modes {
                    mode.reset();
                }
            }
            return dry;
        }
        let mono = (dry[0] as f64 + dry[1] as f64) * 0.5;
        let mut resonated = [0.0_f64; 2];
        for (i, string) in self.strings.iter_mut().enumerate() {
            let target =
                if self.keys[string.note as usize] || self.sostenuto_keys[string.note as usize] {
                    1.0
                } else {
                    self.pedal_position
                };
            if target > string.gate {
                if string.gate == 0.0 {
                    for mode in &mut string.modes {
                        mode.reset();
                    }
                }
                string.gate = (string.gate + self.gate_slew).min(target);
            } else {
                string.gate = (string.gate - self.gate_slew).max(target);
            }
            if string.gate == 0.0 {
                continue;
            }
            let mut value = 0.0;
            for mode in &mut string.modes {
                value += mode.process(mono * f64::from(string.gate));
            }
            // Damp a resonating string's OUTPUT as well as its excitation.
            // Without this, the last gate step abruptly mutes old filter
            // states despite the gate itself being smoothly released.
            value *= f64::from(string.gate) * string.level;
            // Gentle keyboard-spanning stereo field. One strike's copied
            // original stereo channels remain untouched in the DRY path.
            let pan = i as f64 / (STRINGS - 1) as f64;
            resonated[0] += value * (0.70 - 0.35 * pan);
            resonated[1] += value * (0.35 + 0.35 * pan);
        }
        // Restrained amount: an optional acoustic layer, not reverb or a
        // replacement for dedicated pedal-down samples already in NPNO.
        let wet = f64::from(self.current_amount) * WET_GAIN;
        [
            dry[0] + (resonated[0] * wet) as f32,
            dry[1] + (resonated[1] * wet) as f32,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_is_bit_identical_to_dry_and_no_notes_make_no_added_sound() {
        let mut resonator = SympatheticResonance::new(48000.0);
        for f in [[0.0, 0.0], [0.3, -0.1], [1.45, -1.22]] {
            assert_eq!(resonator.process(f), f);
        }
        resonator.set_amount(1.0);
        for _ in 0..4000 {
            assert_eq!(resonator.process([0.21, 0.16]), [0.21, 0.16]);
        }
    }

    #[test]
    fn excited_undamped_strings_ring_but_stop_with_damper() {
        let mut resonator = SympatheticResonance::new(48000.0);
        resonator.note_on(60);
        resonator.set_amount(1.0);
        let mut added = 0.0;
        for i in 0..12000 {
            let note_hz = 261.625565;
            let input = (std::f64::consts::TAU * note_hz * i as f64 / 48000.0).sin() as f32 * 0.1;
            let output = resonator.process([input, input]);
            assert!(output.into_iter().all(f32::is_finite));
            if i > 5000 {
                added += (output[0] - input).abs() as f64;
            }
        }
        assert!(added > 0.01, "held string did not resonate");
        resonator.note_off(60);
        for _ in 0..2000 {
            resonator.process([0.0, 0.0]);
        }
        assert_eq!(resonator.strings[60 - LOW_NOTE].gate, 0.0);
    }

    #[test]
    fn pedal_exposes_resonators_and_all_notes_off_closes_them() {
        let mut r = SympatheticResonance::new(48000.0);
        r.set_amount(1.0);
        r.sustain_position(127);
        for _ in 0..2000 {
            r.process([0.08, 0.03]);
        }
        assert!(r.strings.iter().all(|s| s.gate > 0.0));
        r.all_notes_off();
        for _ in 0..2_000 {
            r.process([0.0, 0.0]);
        }
        assert!(r.strings.iter().all(|s| s.gate == 0.0));
    }

    #[test]
    fn half_pedal_exposes_resonators_continuously_without_binary_cc64_jump() {
        let mut r = SympatheticResonance::new(48_000.0);
        r.set_amount(0.6);
        let mut levels = Vec::new();
        for position in [0, 16, 32, 48, 63, 64, 96, 127] {
            r.all_notes_off();
            r.sustain_position(position);
            for _ in 0..3_000 {
                r.process([0.08, 0.03]);
            }
            levels.push(r.strings[60 - LOW_NOTE].gate);
        }
        assert_eq!(levels[0], 0.0);
        assert_eq!(*levels.last().unwrap(), 1.0);
        assert!(levels.windows(2).all(|pair| pair[1] > pair[0]));
        assert!(levels[5] - levels[4] < 0.02, "63->64 gate jumped");
        r.note_on(60);
        r.sustain_position(0);
        for _ in 0..3_000 {
            r.process([0.0, 0.0]);
        }
        assert_eq!(r.strings[60 - LOW_NOTE].gate, 1.0);
        r.note_off(60);
        for _ in 0..3_000 {
            r.process([0.0, 0.0]);
        }
        assert_eq!(r.strings[60 - LOW_NOTE].gate, 0.0);
    }

    #[test]
    fn unexcited_polyphony_and_full_pedal_stay_silent() {
        let mut r = SympatheticResonance::new(48_000.0);
        r.set_amount(1.0);
        r.sustain_position(127);
        for note in [21, 36, 48, 60, 64, 67, 72, 84, 108] {
            r.note_on(note);
        }
        for _ in 0..12_000 {
            assert_eq!(r.process([0.0, 0.0]), [0.0, 0.0]);
        }
    }

    #[test]
    fn partial_pedal_and_held_polyphony_add_musical_resonance() {
        fn resonance_rms(position: u8, keys: &[u8]) -> f64 {
            let mut r = SympatheticResonance::new(48_000.0);
            r.set_amount(1.0);
            r.sustain_position(position);
            for &key in keys {
                r.note_on(key);
            }
            let mut energy = 0.0;
            for i in 0..16_000 {
                let t = i as f64 / 48_000.0;
                let input = (0.11 * (std::f64::consts::TAU * 440.0 * t).sin()
                    + 0.08 * (std::f64::consts::TAU * 659.255 * t).sin())
                    as f32;
                let output = r.process([input, input]);
                if i > 4_000 {
                    let wet = f64::from(output[0] - input);
                    energy += wet * wet;
                }
            }
            energy.sqrt()
        }
        let closed = resonance_rms(0, &[]);
        let half = resonance_rms(63, &[]);
        let full = resonance_rms(127, &[]);
        let held = resonance_rms(0, &[69, 76]);
        assert_eq!(closed, 0.0);
        assert!(
            half > 0.0 && half < full,
            "partial pedal must excite less than full pedal"
        );
        assert!(
            held > 0.0,
            "held polyphonic strings should respond without the pedal"
        );
    }

    #[test]
    fn fully_open_resonators_remain_bounded_and_their_tails_decay() {
        let mut r = SympatheticResonance::new(48_000.0);
        r.set_amount(1.0);
        r.sustain_position(127);
        let mut peak = 0.0f32;
        for i in 0..48_000 {
            let t = i as f64 / 48_000.0;
            // A chord with a touch of higher harmonics exercises overlapping
            // fundamentals and partials across the open string bank.
            let input = (0.13 * (std::f64::consts::TAU * 220.0 * t).sin()
                + 0.11 * (std::f64::consts::TAU * 329.628 * t).sin()
                + 0.08 * (std::f64::consts::TAU * 659.255 * t).sin())
                as f32;
            let output = r.process([input, input * 0.85]);
            assert!(output.into_iter().all(f32::is_finite));
            peak = peak.max(output[0].abs()).max(output[1].abs());
        }
        assert!(
            peak < 0.5,
            "open-string model amplified an ordinary chord excessively"
        );

        let mut early_energy = 0.0f64;
        let mut late_energy = 0.0f64;
        for i in 0..48_000 {
            let output = r.process([0.0, 0.0]);
            assert!(output.into_iter().all(f32::is_finite));
            if i < 2_048 {
                early_energy += f64::from(output[0]).powi(2);
            }
            if i >= 48_000 - 2_048 {
                late_energy += f64::from(output[0]).powi(2);
            }
        }
        assert!(early_energy > 0.0, "excitation produced no resonant tail");
        assert!(
            late_energy < early_energy * 0.001,
            "resonance failed to decay in silence"
        );
    }

    #[test]
    fn pedal_changes_and_all_notes_off_do_not_click() {
        let mut r = SympatheticResonance::new(48_000.0);
        r.set_amount(1.0);
        let mut previous_wet = [0.0f32; 2];
        for i in 0..32_000 {
            match i {
                1_000 => r.note_on(60),
                5_000 => r.note_on(64),
                9_000 => r.sustain_position(63),
                11_000 => r.sustain_position(64),
                14_000 => r.sustain_position(127),
                19_000 => r.note_off(60),
                22_000 => r.all_notes_off(),
                _ => {}
            }
            let t = i as f64 / 48_000.0;
            let input = (0.15 * (std::f64::consts::TAU * 261.626 * t).sin()) as f32;
            let dry = [input, input * 0.8];
            let output = r.process(dry);
            assert!(output.into_iter().all(f32::is_finite));
            let wet = [output[0] - dry[0], output[1] - dry[1]];
            for ch in 0..2 {
                assert!(
                    (wet[ch] - previous_wet[ch]).abs() < 0.01,
                    "resonator clicked on pedal/note transition at {i}"
                );
            }
            previous_wet = wet;
        }
        assert!(r.strings.iter().all(|s| s.gate == 0.0));
    }

    #[test]
    fn disabling_and_reenabling_does_not_restore_old_resonance() {
        let mut r = SympatheticResonance::new(48_000.0);
        r.sustain_position(127);
        r.set_amount(1.0);
        for i in 0..8_000 {
            let input = (0.2 * (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin()) as f32;
            r.process([input, input]);
        }
        r.set_amount(0.0);
        for _ in 0..2_000 {
            r.process([0.0, 0.0]);
        }
        assert_eq!(r.current_amount, 0.0);
        r.set_amount(1.0);
        for _ in 0..2_000 {
            assert_eq!(r.process([0.0, 0.0]), [0.0, 0.0]);
        }
    }

    #[test]
    fn sostenuto_keeps_a_released_key_undamped_until_released() {
        let mut r = SympatheticResonance::new(48_000.0);
        r.set_amount(1.0);
        r.note_on(60);
        for _ in 0..1_200 {
            r.process([0.10, 0.10]);
        }
        r.sostenuto(60, true);
        r.note_off(60);
        for _ in 0..1_200 {
            r.process([0.0, 0.0]);
        }
        assert_eq!(r.strings[60 - LOW_NOTE].gate, 1.0);
        r.sostenuto(60, false);
        for _ in 0..1_200 {
            r.process([0.0, 0.0]);
        }
        assert_eq!(r.strings[60 - LOW_NOTE].gate, 0.0);
    }

    #[test]
    fn supported_sample_rates_keep_finite_and_bounded_output() {
        for rate in [8_000.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            let mut r = SympatheticResonance::new(rate);
            r.set_amount(1.0);
            r.sustain_position(127);
            for i in 0..4_000 {
                let t = i as f64 / rate;
                let dry = (0.2 * (std::f64::consts::TAU * 1760.0 * t).sin()) as f32;
                let output = r.process([dry, dry]);
                assert!(output.into_iter().all(f32::is_finite), "sample rate {rate}");
                assert!(output[0].abs() < 0.3, "unbounded resonance at rate {rate}");
            }
        }
    }
}

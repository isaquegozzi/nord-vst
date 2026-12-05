//! Piano Timbre processor, based on the *published behaviour* of the Nord
//! Soft/Mid/Bright switch for acoustic pianos. No Nord firmware coefficients
//! are available; the frequency/gain values below are independently chosen
//! starting points for blind A/B calibration, not a DSP extraction.
//!
//! Off bypasses the entire filter path (bit-for-bit dry at the same output
//! gain). Preset changes smoothly crossfade between two running biquad chains
//! without allocations or locks in the audio callback.

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PianoTimbre {
    #[default]
    Off,
    Soft,
    Mid,
    Bright,
}

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }
}

impl Biquad {
    fn process(&mut self, input: f32) -> f32 {
        let x = input as f64;
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        // Flush inaudible denormals: no unpredictable CPU penalty on decay.
        if self.z1.abs() < 1e-20 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-20 {
            self.z2 = 0.0;
        }
        y as f32
    }

    fn shelf(sample_rate: f64, frequency: f64, db: f64, high: bool) -> Self {
        if db == 0.0 {
            return Self::default();
        }
        // RBJ Audio EQ Cookbook shelving biquad, slope S=1.
        let nyquist = sample_rate * 0.5;
        let frequency = frequency.min(nyquist * 0.42).max(20.0);
        let w0 = std::f64::consts::TAU * frequency / sample_rate;
        let cos = w0.cos();
        let sin = w0.sin();
        let a = 10.0_f64.powf(db / 40.0);
        let root_a = a.sqrt();
        // RBJ shelf slope S=1:
        // alpha = sin(w0)/2 * sqrt((A+1/A)*(1/S-1)+2)
        //       = sin(w0)/sqrt(2). No extra sqrt(A+1/A) factor.
        let alpha = sin / std::f64::consts::SQRT_2;
        let z = 2.0 * root_a * alpha;
        let ap = a + 1.0;
        let am = a - 1.0;
        let (b0, b1, b2, a0, a1, a2) = if high {
            (
                a * (ap + am * cos + z),
                -2.0 * a * (am + ap * cos),
                a * (ap + am * cos - z),
                ap - am * cos + z,
                2.0 * (am - ap * cos),
                ap - am * cos - z,
            )
        } else {
            (
                a * (ap - am * cos + z),
                2.0 * a * (am - ap * cos),
                a * (ap - am * cos - z),
                ap + am * cos + z,
                -2.0 * (am + ap * cos),
                ap + am * cos - z,
            )
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }
}

#[derive(Clone, Copy)]
struct FilterBank {
    mode: PianoTimbre,
    low: [Biquad; 2],
    high: [Biquad; 2],
}

impl FilterBank {
    fn new(sample_rate: f64, mode: PianoTimbre) -> Self {
        // Psychoacoustic goals come from Nord manuals; EQ numbers do not.
        // A/B with an original Nord is needed to calibrate exact curves.
        let (bass_db, bass_hz, treble_db, treble_hz) = match mode {
            PianoTimbre::Off => (0.0, 230.0, 0.0, 3500.0),
            PianoTimbre::Soft => (1.3, 240.0, -4.0, 3200.0),
            PianoTimbre::Mid => (-2.5, 310.0, -2.5, 3600.0),
            PianoTimbre::Bright => (0.0, 240.0, 3.8, 3000.0),
        };
        let low = Biquad::shelf(sample_rate, bass_hz, bass_db, false);
        let high = Biquad::shelf(sample_rate, treble_hz, treble_db, true);
        Self {
            mode,
            low: [low; 2],
            high: [high; 2],
        }
    }

    #[inline]
    fn process(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if self.mode == PianoTimbre::Off {
            return frame;
        }
        let mut output = frame;
        for ch in 0..2 {
            output[ch] = self.high[ch].process(self.low[ch].process(frame[ch]));
        }
        output
    }
}

pub(crate) struct TimbreProcessor {
    /// Precomputed biquad coefficient templates for Off/Soft/Mid/Bright so
    /// switching modes in the RT callback needs zero trig/pow/allocations.
    presets: [FilterBank; 4],
    current: FilterBank,
    previous: FilterBank,
    mode: PianoTimbre,
    fraction: f32,
    delta: f32,
}

impl TimbreProcessor {
    #[inline]
    fn mode_index(mode: PianoTimbre) -> usize {
        match mode {
            PianoTimbre::Off => 0,
            PianoTimbre::Soft => 1,
            PianoTimbre::Mid => 2,
            PianoTimbre::Bright => 3,
        }
    }

    pub(crate) fn new(sample_rate: f64) -> Self {
        let sample_rate = sample_rate.max(8_000.0);
        let presets = [
            FilterBank::new(sample_rate, PianoTimbre::Off),
            FilterBank::new(sample_rate, PianoTimbre::Soft),
            FilterBank::new(sample_rate, PianoTimbre::Mid),
            FilterBank::new(sample_rate, PianoTimbre::Bright),
        ];
        let dry = presets[0];
        Self {
            presets,
            current: dry,
            previous: dry,
            mode: PianoTimbre::Off,
            fraction: 1.0,
            delta: (1.0 / (sample_rate as f32 * 0.030)).min(1.0),
        }
    }

    pub(crate) fn set(&mut self, mode: PianoTimbre) {
        if mode == self.mode {
            return;
        }
        self.previous = self.current;
        self.current = self.presets[Self::mode_index(mode)];
        self.mode = mode;
        self.fraction = 0.0;
    }

    #[inline]
    pub(crate) fn process(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if self.fraction >= 1.0 {
            return self.current.process(frame);
        }
        let before = self.previous.process(frame);
        let after = self.current.process(frame);
        self.fraction = (self.fraction + self.delta).min(1.0);
        let w = self.fraction;
        [
            before[0] * (1.0 - w) + after[0] * w,
            before[1] * (1.0 - w) + after[1] * w,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amplitude_at(mode: PianoTimbre, hz: f64) -> f64 {
        let sr = 48000.0;
        let mut filter = TimbreProcessor::new(sr);
        filter.set(mode);
        let n = 96000;
        let mut sum = 0.0;
        let mut reference = 0.0;
        for index in 0..n {
            let input = (std::f64::consts::TAU * hz * index as f64 / sr).sin() as f32 * 0.15;
            let output = filter.process([input, input]);
            if index > n / 2 {
                sum += f64::from(output[0]).powi(2);
                reference += f64::from(input).powi(2);
            }
            assert!((output[0] - output[1]).abs() < 1e-7);
        }
        10.0 * (sum / reference).log10()
    }

    #[test]
    fn off_is_bit_exact_bypass_even_with_large_stereo_input() {
        let mut processor = TimbreProcessor::new(48000.0);
        for frame in [[0.0, 0.0], [0.4234, -0.76543], [1.3, -2.1], [1e-8, -3e-9]] {
            assert_eq!(processor.process(frame), frame);
        }
    }

    #[test]
    fn acoustic_timbre_modes_match_published_direction_not_unverified_exact_curve() {
        let l = 110.0;
        let h = 7500.0;
        assert!(amplitude_at(PianoTimbre::Soft, l) > 0.6);
        assert!(amplitude_at(PianoTimbre::Soft, h) < -2.0);
        assert!(amplitude_at(PianoTimbre::Mid, l) < -1.0);
        assert!(amplitude_at(PianoTimbre::Mid, h) < -1.0);
        assert!(amplitude_at(PianoTimbre::Bright, h) > 2.0);
        assert!(amplitude_at(PianoTimbre::Bright, l).abs() < 0.4);
        assert!(amplitude_at(PianoTimbre::Off, h).abs() < 0.001);
    }

    #[test]
    fn changing_modes_finishes_crossfade_without_nonfinite_output() {
        let mut filter = TimbreProcessor::new(44100.0);
        for mode in [
            PianoTimbre::Soft,
            PianoTimbre::Bright,
            PianoTimbre::Mid,
            PianoTimbre::Off,
        ] {
            filter.set(mode);
            for n in 0..6000 {
                let output = filter.process([n as f32 * 1e-5, 0.12]);
                assert!(output.into_iter().all(f32::is_finite));
            }
            assert_eq!(filter.mode, mode);
            assert_eq!(filter.fraction, 1.0);
        }
    }
}

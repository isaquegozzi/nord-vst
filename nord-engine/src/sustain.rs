//! Non-destructive, opt-in extension of finite piano PCM strokes.
//!
//! The NPNO format's opaque marks have not been established as loop points.
//! Instead of asserting they are official Nord sustain boundaries, this
//! module searches the decoded stereo waveform offline for a similar
//! phase- and amplitude-matched pair of late windows. A short equal-gain
//! crossfade retains the original stereo phase relationship. Its match ratio
//! supplies a progressively decaying continuation, never a static drone.
//!
//! Only metadata is stored: original PCM remains unchanged and audio-thread
//! playback does not allocate, scan, correlate, read files or lock.

use crate::Sample;

#[derive(Debug, Clone, Copy)]
pub struct SustainLoop {
    pub start: usize,
    pub end: usize,
    pub fade: usize,
    /// Per-cycle level ratio estimated from adjacent original PCM windows.
    pub next_gain: f32,
    /// Objective correlation, useful for offline diagnostics.
    pub quality: f32,
}

impl SustainLoop {
    pub(crate) fn analyze(sample: &Sample, sample_rate: u32, source_is_mono: bool) -> Option<Self> {
        if sample.bank == nord_format::formats::npno::Bank::Release || sample.pcm.len() < 2 {
            return None;
        }
        Self::analyze_slices(
            &sample.pcm[0],
            &sample.pcm[1],
            sample.root,
            sample_rate,
            source_is_mono,
        )
    }

    pub(crate) fn analyze_slices(
        left: &[i16],
        right: &[i16],
        root: u8,
        sample_rate: u32,
        source_is_mono: bool,
    ) -> Option<Self> {
        let n = left.len().min(right.len());
        let rate = f64::from(sample_rate);
        // Reconstruct the genuine recorded attack and natural decay first.
        // A stroke shorter than ~1.3s has too little stable tail material.
        if n < (rate * 1.3) as usize {
            return None;
        }
        let fade = (rate * 0.035) as usize;
        if fade < 64 {
            return None;
        }
        // Use the nominal recording root frequency to seed phase-aligned
        // starts. Piano inharmonicity/stretch and detuning are accommodated
        // by a small local search using both PCM channels.
        let hz = 440.0 * 2.0_f64.powf((root as f64 - 69.0) / 12.0);
        let period = rate / hz;
        // Longer acoustic windows reduce the characteristic flutter and
        // texture freezing of very short repeating loops. Mono electric
        // oscillators are more periodic and tolerate shorter cycles.
        let min_cycle = rate * if source_is_mono { 0.35 } else { 0.75 };
        let max_cycle = rate * if source_is_mono { 1.50 } else { 2.10 };
        let min_start = rate * 0.62;
        let first_cycle = (min_cycle / period).ceil() as usize;
        let last_cycle = (max_cycle / period).floor() as usize;
        if first_cycle > last_cycle {
            return None;
        }
        // Bounded off-audio-thread scan. The source tail can have its own
        // envelope rise / decay and beats: using only the final 65ms rejects
        // many great stereo acoustic notes. Search several possible ends,
        // preferring a later intact phrase unless quality is clearly better.
        let stride = ((last_cycle - first_cycle) / 72).max(1);
        let measurement_stride = (fade / 96).max(1);
        let mut best = None;
        let mut best_score = 0.0_f64;
        for end_offset in [0.065, 0.18, 0.32, 0.49, 0.66, 0.85, 1.06] {
            let end = n.saturating_sub((rate * end_offset) as usize);
            if end < fade + (rate * 1.02) as usize {
                continue;
            }
            for cycle in (first_cycle..=last_cycle).step_by(stride) {
                let nominal_start =
                    end as i64 - fade as i64 - (cycle as f64 * period).round() as i64;
                let deviation = (period / 3.0).round().clamp(1.0, 24.0) as i64;
                for shift in [-1, 0, 1] {
                    let start = nominal_start + deviation * shift;
                    if start < min_start as i64 || start < 16 {
                        continue;
                    }
                    let start = start as usize;
                    if start + fade + 16 >= end {
                        continue;
                    }
                    let mut dot = 0.0_f64;
                    let mut first_energy = 0.0_f64;
                    let mut second_energy = 0.0_f64;
                    for index in (0..fade).step_by(measurement_stride) {
                        for lane in [left, right] {
                            let a = f64::from(lane[end - fade + index]);
                            let b = f64::from(lane[start + index]);
                            dot += a * b;
                            first_energy += a * a;
                            second_energy += b * b;
                        }
                    }
                    if first_energy < 1e3 || second_energy < 1e3 {
                        continue;
                    }
                    let ratio = (first_energy / second_energy).sqrt();
                    // Choose windows where the next cycle is quieter than the
                    // previous one, avoiding a rhythmic level "pump".
                    if !(0.58..=1.01).contains(&ratio) {
                        continue;
                    }
                    let correlation = dot / (first_energy * second_energy).sqrt();
                    let score =
                        correlation - 0.09 * (1.0 - ratio).abs() + 0.025 * end as f64 / n as f64;
                    if score > best_score {
                        best_score = score;
                        best = Some(Self {
                            start,
                            end,
                            fade,
                            next_gain: (ratio as f32).min(0.995),
                            quality: correlation as f32,
                        });
                    }
                }
            }
        }
        let candidate = best?;
        // Crossfading poorly correlated periodic spectra makes audible
        // flanging/energy holes. Prefer the original finite recording.
        (candidate.quality >= 0.80).then_some(candidate)
    }

    #[inline]
    pub(crate) fn mix_weight(&self, position: f64) -> f32 {
        let fraction =
            ((position - (self.end - self.fade) as f64) / self.fade as f64).clamp(0.0, 1.0) as f32;
        // Smoothstep is both value- and slope-continuous at each endpoint.
        fraction * fraction * (3.0 - 2.0 * fraction)
    }
}

//! Experimental Nord NPNO PCM playback engine.
//!
//! Sample reconstruction delegates to nord-format. The original PCM from every
//! stroke is preserved; DSP and MIDI behaviour are separate and explicitly
//! experimental until matched against a physical Nord.

use nord_format::formats::npno::{self, Bank, Piano};
use std::array;
use std::error::Error;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub mod bank;
pub mod sf2;
pub mod sfz;
mod timbre;
pub use bank::{
    BankFormat, BankInfo, SampleBank, SampleMetadata, SampleRole, StereoPcm, VoiceSelection,
    load_bank, load_bank_with_sf2_preset,
};
pub use sf2::{Sf2Bank, Sf2PresetInfo};
pub use sfz::SfzBank;
pub use timbre::PianoTimbre;
use timbre::TimbreProcessor;
mod resonance;
use resonance::SympatheticResonance;
mod sustain;
pub use sustain::SustainLoop;

pub type EngineResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

// Decoding NPNO holds its compressed body in memory while reconstructing all
// original PCM layers. On a Windows machine with only 2–3 GB of physical RAM,
// attempting a library that cannot fit can terminate the whole DAW process.
// Refuse that allocation before Vec capacity growth instead of relying on a
// non-recoverable process-wide allocator failure.
#[cfg(any(windows, test))]
const NPNO_MEMORY_RESERVE: u64 = 96 * 1024 * 1024;

#[cfg(any(windows, test))]
fn enough_memory_for(available: u64, additional_bytes: u64) -> bool {
    available >= additional_bytes.saturating_add(NPNO_MEMORY_RESERVE)
}

#[cfg(windows)]
fn available_physical_memory() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatus {
        length: u32,
        memory_load: u32,
        total_physical: u64,
        available_physical: u64,
        total_pagefile: u64,
        available_pagefile: u64,
        total_virtual: u64,
        available_virtual: u64,
        available_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }
    let mut status = MemoryStatus {
        length: std::mem::size_of::<MemoryStatus>() as u32,
        memory_load: 0,
        total_physical: 0,
        available_physical: 0,
        total_pagefile: 0,
        available_pagefile: 0,
        total_virtual: 0,
        available_virtual: 0,
        available_extended_virtual: 0,
    };
    // Windows 7 and later expose GlobalMemoryStatusEx in kernel32.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.available_physical)
}

#[cfg(windows)]
fn ensure_memory_for(additional_bytes: u64, context: &str) -> EngineResult<()> {
    if let Some(available) = available_physical_memory()
        && !enough_memory_for(available, additional_bytes)
    {
        return Err(format!(
            "Insufficient free RAM to {context}: need around {} MiB plus {} MiB reserve; only {} MiB physically available. Close other programs or use a smaller piano library.",
            additional_bytes.div_ceil(1024 * 1024),
            NPNO_MEMORY_RESERVE / (1024 * 1024),
            available / (1024 * 1024),
        )
        .into());
    }
    Ok(())
}

#[derive(Debug)]
pub struct Sample {
    pub root: u8,
    pub layer: u8,
    pub bank: Bank,
    pub trim_raw: i16,
    pub decay_raw: u32,
    /// RMS of the first 180 ms of this decoded recording. Computed during
    /// loading, never on the real-time thread; used to match mechanical
    /// key-release samples to the actual attack's recorded loudness.
    pub onset_rms: f32,
    /// The two reconstructed original 16-bit PCM lanes, with no DSP applied.
    pub pcm: Vec<Vec<i16>>,
}

impl Sample {
    pub fn frames(&self) -> usize {
        self.pcm.first().map_or(0, Vec::len)
    }

    fn measure_onset_rms(pcm: &[Vec<i16>], rate: u32) -> f32 {
        if pcm.len() < 2 {
            return 0.0;
        }
        bank::measure_onset_rms_slices(&pcm[0], &pcm[1], rate)
    }

    /// Relative treble/body power of the recorded strike.
    ///
    /// Measured by a 4096-point Hann FFT, rather than a crude low-pass whose
    /// residual near the crossover blurred large *recorded* spectral changes.
    /// Computed once at library import and never within the audio callback.
    /// It is a similarity heuristic, not an extracted Nord DSP curve.
    fn onset_treble_ratio(&self, rate: u32) -> f32 {
        if self.bank == Bank::Release || self.pcm.len() < 2 {
            return 0.0;
        }
        bank::measure_onset_treble_ratio_slices(&self.pcm[0], &self.pcm[1], rate)
    }
}

#[derive(Debug)]
pub struct Instrument {
    pub name: String,
    pub variant: String,
    pub sample_rate: u32,
    pub damper_top: u8,
    pub global_gain_raw: i8,
    pub samples: Vec<Sample>,
    /// Pre-analyzed brightness by original stroke index. No PCM mutations.
    sample_treble_ratio: Vec<f32>,
    has_acoustic_resonance: bool,
    /// Analyzed off-thread at import. Not official Nord loop boundaries.
    sustain_loops: Vec<Option<SustainLoop>>,
    /// Per-key, per-bank sample indices in increasing layer order.
    lookup: [[Vec<usize>; 3]; 128],
    pub fine_tune_units: [i8; 128],
    pub key_map: [u8; 128],
}

impl Instrument {
    /// Verifies the CBIN checksum before decoding; expensive initial import is
    /// intentional in this fidelity-first version. Decodes *every* supplied
    /// attack, resonance and release stroke without discarding velocity layers.
    /// Does not apply inferred gain, EQ, envelopes or pitch to original PCM.
    pub fn load(path: &Path) -> EngineResult<Self> {
        let mut source = File::open(path)?;
        #[cfg(windows)]
        ensure_memory_for(source.metadata()?.len(), "read the compressed NPNO")?;
        let piano = Piano::read_from(&mut source)?;
        let library = piano.library()?;
        if !(1..=2).contains(&library.channels()) {
            return Err(format!(
                "expected mono or stereo NPNO, got {} channels",
                library.channels()
            )
            .into());
        }
        #[cfg(windows)]
        {
            // Our playback uses two i16 lanes per frame. Mono files are
            // duplicated to stereo, so their final decoded footprint is the
            // same. Account for every recorded attack/resonance/release layer.
            let decoded_bytes = library
                .strokes()
                .iter()
                .try_fold(0_u64, |sum, stroke| {
                    sum.checked_add(u64::from(stroke.frames()) * 2 * 2)
                })
                .ok_or("NPNO decoded PCM size exceeds addressable memory")?;
            ensure_memory_for(decoded_bytes, "decode all NPNO PCM layers")?;
        }
        let (name, variant) = library.name();
        let mut lookup: [[Vec<usize>; 3]; 128] = array::from_fn(|_| array::from_fn(|_| Vec::new()));
        let mut fine_tune_units = [0i8; 128];
        let mut key_map = [npno::UNCOVERED; 128];
        for key in 0..128 {
            fine_tune_units[key] = library.fine_tune(key as u8)?;
            key_map[key] = library.key_map()[key];
        }
        let mut samples = Vec::with_capacity(library.strokes().len());
        for (idx, stroke) in library.strokes().iter().enumerate() {
            let bank = stroke
                .bank()
                .ok_or_else(|| format!("unknown bank {} at stroke {idx}", stroke.bank_code()))?;
            let decoded = npno::codec::decode(stroke, library.channels()).map_err(|error| {
                format!(
                    "invalid PCM at stroke {idx} (root {}, layer {}, bank {bank:?}): {error}",
                    stroke.root,
                    stroke.layer()
                )
            })?;
            if decoded.clipped != 0 {
                return Err(format!(
                    "stroke {idx} reconstructed {} clipped PCM samples",
                    decoded.clipped
                )
                .into());
            }
            // Electric-piano NPNO libraries can contain one PCM channel. Keep
            // the stereo host interface and every downstream voice/DSP path
            // unchanged by duplicating that one decoded channel exactly. Do
            // not synthesize a stereo spread or touch genuine stereo samples.
            let mut pcm = decoded.lanes;
            if pcm.len() == 1 {
                pcm.push(pcm[0].clone());
            }
            let onset_rms = Sample::measure_onset_rms(&pcm, npno::codec::RATE);
            samples.push(Sample {
                root: stroke.root,
                layer: stroke.layer(),
                bank,
                trim_raw: i16::from_be_bytes(stroke.record()[0x34..0x36].try_into().unwrap()),
                decay_raw: stroke.decay(),
                onset_rms,
                pcm,
            });
        }
        for key in 0..128 {
            let root = key_map[key];
            if root == npno::UNCOVERED {
                continue;
            }
            for (idx, sample) in samples.iter().enumerate() {
                if sample.root == root {
                    lookup[key][sample.bank as usize].push(idx);
                }
            }
            for bank in &mut lookup[key] {
                bank.sort_by_key(|&idx| samples[idx].layer);
            }
        }
        let sample_treble_ratio = samples
            .iter()
            .map(|sample| sample.onset_treble_ratio(npno::codec::RATE))
            .collect();
        let has_acoustic_resonance = samples.iter().any(|s| s.bank == Bank::Resonance);
        let sustain_loops = samples
            .iter()
            .map(|sample| SustainLoop::analyze(sample, npno::codec::RATE, library.channels() == 1))
            .collect();
        Ok(Self {
            name,
            variant,
            sample_rate: npno::codec::RATE,
            damper_top: library.damper_top(),
            global_gain_raw: library.gain(),
            samples,
            sample_treble_ratio,
            has_acoustic_resonance,
            sustain_loops,
            lookup,
            fine_tune_units,
            key_map,
        })
    }

    pub fn layers(&self, key: u8, bank: Bank) -> Vec<u8> {
        self.lookup[key as usize][bank as usize]
            .iter()
            .map(|&idx| self.samples[idx].layer)
            .collect()
    }

    fn choose(&self, key: u8, velocity: u8, bank: Bank, mode: VelocityMode) -> Option<usize> {
        if key > 127 || velocity == 0 {
            return None;
        }
        let choices = &self.lookup[key as usize][bank as usize];
        if choices.is_empty() {
            return None;
        }
        match mode {
            // Use the actual 0x464 layer coordinate rather than assuming
            // adjacent stored layers have uniform distance. For these files
            // 0 means the hardest strike and increasing layer coordinates
            // mean progressively softer recorded strikes. Exact Nord
            // transition thresholds remain unpublished/unverified.
            VelocityMode::Distributed => {
                let max_layer = self.samples[*choices.last()?].layer as f32;
                let target = (127 - velocity) as f32 * max_layer / 126.0;
                choices.iter().copied().min_by(|&a, &b| {
                    (self.samples[a].layer as f32 - target)
                        .abs()
                        .total_cmp(&(self.samples[b].layer as f32 - target).abs())
                })
            }
            VelocityMode::FixedLayer(target) => choices
                .iter()
                .min_by_key(|&&index| self.samples[index].layer.abs_diff(target))
                .copied(),
        }
    }

    /// Stage 3 / Piano 5-inspired optional acoustic Soft, keeping original
    /// MIDI velocity. The spectral estimate is an *offline* heuristic, not
    /// Nord firmware. A maximum of two recorded layers can be skipped so
    /// strong strikes retain their expressive attack. Any remaining treble
    /// reduction is supplied by a small independent filter on that voice.
    fn choose_acoustic_soft(
        &self,
        key: u8,
        velocity: u8,
        bank: Bank,
        mode: VelocityMode,
    ) -> Option<AcousticSoftChoice> {
        let original = self.choose(key, velocity, bank, mode)?;
        let mut result = AcousticSoftChoice {
            sample_index: original,
            layer_steps: 0,
            estimated_cut_db: 0.0,
            residual_shelf_db: SOFT_TARGET_CUT_DB,
        };
        if !self.has_acoustic_resonance {
            result.residual_shelf_db = 0.0;
            return Some(result);
        }
        if !matches!(mode, VelocityMode::Distributed) {
            return Some(result);
        }
        let choices = &self.lookup[key as usize][bank as usize];
        let rank = choices.iter().position(|&i| i == original)?;
        let base = *self.sample_treble_ratio.get(original).unwrap_or(&0.0);
        if base < 1e-8 {
            return Some(result);
        }
        let mut best = f32::INFINITY;
        for (offset, &candidate) in choices.iter().skip(rank + 1).take(2).enumerate() {
            let spectral = *self.sample_treble_ratio.get(candidate).unwrap_or(&0.0);
            if spectral < 1e-8 || spectral >= base {
                continue;
            }
            let cut_db = 10.0 * (base / spectral).log10();
            // Do not skip layers just for a barely measurable improvement or
            // select an excessively dark stroke for an otherwise hard hit.
            if !(1.25..=7.0).contains(&cut_db) {
                continue;
            }
            let source = &self.samples[original];
            let next = &self.samples[candidate];
            let level_ratio = next.onset_rms / source.onset_rms.max(1e-8);
            // The recorded note can be *louder* in a softer layer. Preserve
            // dynamics by rejecting large jumps in either direction.
            if !(0.70..=1.30).contains(&level_ratio) {
                continue;
            }
            let steps = (offset + 1) as u8;
            let score = (SOFT_TARGET_CUT_DB - cut_db).abs() + f32::from(steps - 1) * 0.75;
            if score < best {
                best = score;
                result.sample_index = candidate;
                result.layer_steps = steps;
                result.estimated_cut_db = cut_db;
            }
        }
        // At 2.5 kHz and above, gently complete the attenuation even when no
        // suitable softer recording exists. This prevents an unfiltered C/E
        // from becoming an outlier without a global EQ affecting other notes.
        result.residual_shelf_db =
            (SOFT_TARGET_CUT_DB - result.estimated_cut_db).clamp(0.0, SOFT_MAX_SHELF_DB);
        Some(result)
    }
}

impl SampleBank for Instrument {
    fn name(&self) -> &str {
        &self.name
    }

    fn variant(&self) -> &str {
        &self.variant
    }

    fn format(&self) -> BankFormat {
        BankFormat::Npno
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn damper_top(&self) -> u8 {
        self.damper_top
    }

    fn global_gain_db(&self) -> f32 {
        f32::from(self.global_gain_raw) / 10.0
    }

    fn has_acoustic_resonance(&self) -> bool {
        self.has_acoustic_resonance
    }

    fn sample_count(&self) -> usize {
        self.samples.len()
    }

    fn has_role(&self, key: u8, role: SampleRole) -> bool {
        key <= 127 && !self.lookup[usize::from(key)][role as usize].is_empty()
    }

    fn select_voices(
        &self,
        key: u8,
        velocity: u8,
        role: SampleRole,
        mode: VelocityMode,
        acoustic_soft: bool,
        out: &mut [VoiceSelection],
    ) -> usize {
        if out.is_empty() {
            return 0;
        }
        let bank = Bank::from(role);
        if acoustic_soft && role != SampleRole::Release {
            if let Some(choice) = self.choose_acoustic_soft(key, velocity, bank, mode) {
                out[0] = VoiceSelection {
                    sample_index: choice.sample_index,
                    soft_shelf_db: choice.residual_shelf_db,
                };
                return 1;
            }
            return 0;
        }
        if let Some(sample_index) = self.choose(key, velocity, bank, mode) {
            out[0] = VoiceSelection {
                sample_index,
                soft_shelf_db: 0.0,
            };
            1
        } else {
            0
        }
    }

    fn sample_pcm(&self, sample_index: usize) -> Option<StereoPcm<'_>> {
        let sample = self.samples.get(sample_index)?;
        if sample.pcm.len() < 2 {
            return None;
        }
        Some(StereoPcm {
            left: &sample.pcm[0],
            right: &sample.pcm[1],
        })
    }

    fn sample_metadata(&self, sample_index: usize, key: u8) -> Option<SampleMetadata> {
        let sample = self.samples.get(sample_index)?;
        let fine = self
            .fine_tune_units
            .get(usize::from(key))
            .copied()
            .unwrap_or(0);
        Some(SampleMetadata {
            root: sample.root,
            sample_rate: self.sample_rate,
            tune_cents: f64::from(fine) * 0.7,
            gain: 1.0,
            pan: [1.0, 1.0],
            onset_rms: sample.onset_rms,
            native_loop: None,
            decay_db_per_sec: 0.0,
            release_seconds: None,
        })
    }

    fn sustain_loop(&self, sample_index: usize) -> Option<SustainLoop> {
        self.sustain_loops.get(sample_index).copied().flatten()
    }

    fn preview_acoustic_soft(
        &self,
        key: u8,
        velocity: u8,
        mode: VelocityMode,
    ) -> Option<AcousticSoftAudit> {
        let original = self.choose(key, velocity, Bank::Attack, mode)?;
        let choice = self.choose_acoustic_soft(key, velocity, Bank::Attack, mode)?;
        Some(AcousticSoftAudit {
            original_layer: self.samples[original].layer,
            selected_layer: self.samples[choice.sample_index].layer,
            layer_steps: choice.layer_steps,
            estimated_recording_cut_db: choice.estimated_cut_db,
            residual_shelf_db: Engine::quantized_soft_shelf_db(choice.residual_shelf_db),
        })
    }
}

// The layer-ratio estimator is deliberately coarse; aiming above 5 dB
// leaves enough margin for a perceptually distinct yet gently filtered Soft
// on bright C/E notes after the source is replayed through the resampler.
pub(crate) const SOFT_TARGET_CUT_DB: f32 = 6.5;
pub(crate) const SOFT_MAX_SHELF_DB: f32 = 5.0;
const SOFT_SHELF_STEP_DB: f32 = 0.25;
const SOFT_SHELF_STEPS: usize = (SOFT_MAX_SHELF_DB / SOFT_SHELF_STEP_DB) as usize + 1;

#[derive(Debug, Clone, Copy)]
struct AcousticSoftChoice {
    sample_index: usize,
    layer_steps: u8,
    estimated_cut_db: f32,
    residual_shelf_db: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct AcousticSoftAudit {
    pub original_layer: u8,
    pub selected_layer: u8,
    pub layer_steps: u8,
    pub estimated_recording_cut_db: f32,
    pub residual_shelf_db: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VelocityMode {
    /// Experimental layer routing. Never described as identical to Nord velocity.
    Distributed,
    /// Reproducible evaluation using exactly one selected stored layer value.
    FixedLayer(u8),
}

const TAPS: usize = 32;
const PHASES: usize = 1024;
const CUTOFF_BINS: usize = 16;
// Anti-click envelopes are only a few milliseconds long and are deliberately
// distinct from Nord-style tone shaping or the experimental string simulation.
// All durations refer to OUTPUT frames (including 44.1/48/96 kHz hosts).
const NOTE_ATTACK_MS: f64 = 2.5;
const RELEASE_ATTACK_MS: f64 = 4.0;
const NOTE_DAMP_MS: f64 = 24.0;
const RETRIGGER_DAMP_MS: f64 = 9.0;
const SAMPLE_END_MS: f64 = 12.0;
const CHOKE_DAMP_MS: f64 = 6.0;
const MAX_NORMAL_VOICES: usize = 256;
const VOICE_POOL_CAPACITY: usize = MAX_NORMAL_VOICES + 48;

/// RBJ high shelf at a fixed acoustic crossover. Build each possible gain
/// once, outside the real-time callback; voices only copy a tiny state and
/// select one coefficient set. A separate state per channel preserves the
/// original stereo field without summing L/R or introducing pan.
#[derive(Clone, Copy, Debug)]
struct SoftShelf {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl SoftShelf {
    fn new(rate: f64, cut_db: f64) -> Self {
        if cut_db <= 0.0 {
            return Self {
                b0: 1.0,
                b1: 0.0,
                b2: 0.0,
                a1: 0.0,
                a2: 0.0,
            };
        }
        let hz = 2_500.0_f64.min(rate * 0.21);
        let (sin, cos) = (std::f64::consts::TAU * hz / rate).sin_cos();
        let a = 10.0_f64.powf(-cut_db / 40.0);
        let z = std::f64::consts::SQRT_2 * a.sqrt() * sin;
        let ap = a + 1.0;
        let am = a - 1.0;
        let a0 = ap - am * cos + z;
        Self {
            b0: (a * (ap + am * cos + z) / a0) as f32,
            b1: (-2.0 * a * (am + ap * cos) / a0) as f32,
            b2: (a * (ap + am * cos - z) / a0) as f32,
            a1: (2.0 * (am - ap * cos) / a0) as f32,
            a2: ((ap - am * cos - z) / a0) as f32,
        }
    }

    #[inline]
    fn process(&self, input: [f32; 2], state: &mut SoftShelfState) -> [f32; 2] {
        let mut output = [0.0; 2];
        for ch in 0..2 {
            output[ch] = self.b0 * input[ch] + state.z1[ch];
            state.z1[ch] = self.b1 * input[ch] - self.a1 * output[ch] + state.z2[ch];
            state.z2[ch] = self.b2 * input[ch] - self.a2 * output[ch];
            if state.z1[ch].abs() < 1e-20 {
                state.z1[ch] = 0.0;
            }
            if state.z2[ch].abs() < 1e-20 {
                state.z2[ch] = 0.0;
            }
        }
        output
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct SoftShelfState {
    z1: [f32; 2],
    z2: [f32; 2],
}

/// 32-tap Blackman-windowed sinc fractional-delay interpolation table.
/// No additional lossy sample conversion or approximate linear resampling.
struct SincTable {
    // Resampling upward in pitch must reduce the bandwidth to stay below
    // the HOST Nyquist frequency. A fixed 0.95-Nyquist filter aliases high
    // harmonics whenever source advancement exceeds one frame/output frame.
    // Cutoffs 0.95, 0.90 ... 0.20 (source Nyquist units).
    values: Vec<Box<[[f32; TAPS]; PHASES]>>,
}

// Building 16 x 1024 x 32 sinc coefficients involves many transcendental
// operations. Share their immutable storage across every piano rack and plugin
// instance instead of rebuilding it on each insertion or instrument switch.
static SHARED_SINC: OnceLock<Arc<SincTable>> = OnceLock::new();

impl SincTable {
    fn new() -> Self {
        let mut values = Vec::with_capacity(CUTOFF_BINS);
        for bin in 0..CUTOFF_BINS {
            let mut table = Box::new([[0.0f32; TAPS]; PHASES]);
            let cutoff = 0.95 - bin as f64 * 0.05;
            for phase in 0..PHASES {
                let frac = phase as f64 / PHASES as f64;
                let mut sum = 0.0f64;
                for (tap, slot) in table[phase].iter_mut().enumerate() {
                    let x = (tap as f64 - (TAPS / 2 - 1) as f64) - frac;
                    let t = tap as f64 / (TAPS - 1) as f64;
                    let window = 0.42 - 0.5 * (std::f64::consts::TAU * t).cos()
                        + 0.08 * (2.0 * std::f64::consts::TAU * t).cos();
                    let sinc = if x.abs() < 1e-12 {
                        cutoff
                    } else {
                        (std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
                    };
                    let value = window * sinc;
                    *slot = value as f32;
                    sum += value;
                }
                for v in &mut table[phase] {
                    *v /= sum as f32;
                }
            }
            values.push(table);
        }
        Self { values }
    }

    #[cfg(test)]
    fn read(&self, sample: &Sample, position: f64, step: f64) -> [f32; 2] {
        if sample.pcm.len() < 2 {
            return [0.0; 2];
        }
        self.read_pcm(
            StereoPcm {
                left: &sample.pcm[0],
                right: &sample.pcm[1],
            },
            position,
            step,
        )
    }

    #[inline]
    fn read_pcm(&self, pcm: StereoPcm<'_>, position: f64, step: f64) -> [f32; 2] {
        let frames = pcm.frames();
        if frames == 0 {
            return [0.0; 2];
        }
        let integer = position.floor() as i64;
        let fraction = (position - position.floor()) * PHASES as f64;
        let phase = (fraction as usize).min(PHASES - 1);
        let maximum_cutoff = 0.95 / step.max(1.0);
        // Interpolate adjacent precomputed filters. Snapping to one of just
        // 16 cutoffs made the spectral balance jump sharply when a voice's
        // pitch crossed a boundary (even from step=1 to step=1+epsilon).
        // Every coefficient sum is unity, so linear blending preserves DC.
        let fractional_bin = ((0.95 - maximum_cutoff) / 0.05).clamp(0.0, (CUTOFF_BINS - 1) as f64);
        let lower = fractional_bin.floor() as usize;
        let upper = (lower + 1).min(CUTOFF_BINS - 1);
        let blend = (fractional_bin - lower as f64) as f32;
        let low_weights = &self.values[lower][phase];
        let high_weights = &self.values[upper][phase];
        let mut out = [0.0f32; 2];
        for tap in 0..TAPS {
            let weight = low_weights[tap] + (high_weights[tap] - low_weights[tap]) * blend;
            let offset = integer + tap as i64 - (TAPS / 2 - 1) as i64;
            // Zeros before the recording, no mirroring of the transient onset.
            if offset < 0 || offset as usize >= frames {
                continue;
            }
            let idx = offset as usize;
            out[0] += (pcm.left[idx] as f32 / 32768.0) * weight;
            out[1] += (pcm.right[idx] as f32 / 32768.0) * weight;
        }
        out
    }
}

#[derive(Debug, Clone, Copy)]
struct Voice {
    key: u8,
    sample_index: usize,
    position: f64,
    step: f64,
    held: bool,
    /// A sostenuto pedal captures only voices whose keys were held when CC66
    /// was pressed. Later notes are never captured retroactively.
    sostenuto_held: bool,
    is_release_sample: bool,
    velocity: u8,
    velocity_gain: f32,
    region_gain: f32,
    pan: [f32; 2],
    /// 0 bypasses the filter exactly; nonzero indexes the precomputed gentle
    /// acoustic Soft residual. Fixed when this note starts, not at each frame.
    soft_shelf_step: u8,
    soft_shelf_state: SoftShelfState,
    elapsed_frames: u64,
    fade_total: u32,
    fade_remaining: u32,
    fade_start: f32,
    /// Optional native loop points from SF2/SFZ regions (start, end).
    native_loop: Option<(usize, usize)>,
    native_loop_fade: usize,
    loop_decay_per_frame: f32,
    /// Optional explicit release duration in seconds (SF2/SFZ).
    release_seconds: Option<f32>,
    /// New note-only optional PCM extension (never for release strokes).
    sustain_mode: u8,
    loop_gain: f32,
    extension_gain: f32,
    extension_frames: u64,
}

pub struct Engine {
    bank: Arc<dyn SampleBank>,
    /// Header gain (dB) from the loaded sample library. For NPNO banks this
    /// comes from the hardware-verified header; SF2/SFZ banks default to 0 dB.
    library_gain: f32,
    apply_library_gain: bool,
    output_rate: f64,
    sinc: Arc<SincTable>,
    soft_shelves: [SoftShelf; SOFT_SHELF_STEPS],
    timbre: TimbreProcessor,
    timbre_mode: PianoTimbre,
    /// Old sessions keep their existing EQ Soft; new sessions may select
    /// acoustic sample Soft. Electric pianos always use tailored EQ.
    acoustic_sample_soft: bool,
    resonance: SympatheticResonance,
    voices: Vec<Voice>,
    sustain_down: bool,
    /// Full sustain remains MIDI >=64. Values 1..63 provide a progressively
    /// slower partial-damper release for compatible continuous CC64 pedals.
    sustain_position: u8,
    sostenuto_down: bool,
    soft_pedal_down: bool,
    /// Nord-inspired Dynamic Compression: boosts quieter velocities while
    /// retaining their selected PCM layer/timbre. OFF is completely linear.
    dynamic_compression: u8,
    /// 0: original finite PCM, 1: continuation with naturally matched decay.
    long_sustain_mode: u8,
    sustain_decay_per_frame: f32,
    pub velocity_mode: VelocityMode,
    /// Diagnostic bypass: outputs the untouched PCM recording at native pitch
    /// and one source frame per host frame. Intended for 35,002 Hz offline A/B
    /// recordings; a host with another rate will play it at the wrong speed.
    pub audition_raw_pcm: bool,
    /// Uncolored linear output gain. Unity by default in dry mode; the DAW can
    /// explicitly adjust the final output if desired.
    pub output_gain: f32,
}

impl Engine {
    /// Neutral, linear MIDI velocity gain. No selectable Touch mode, curve,
    /// exponent, compression, minimum-level floor or additional timbral DSP.
    /// MIDI 0 remains Note Off; Note On 1..=127 maps to (0, 1] linearly.
    fn velocity_amplitude(velocity: u8) -> f32 {
        velocity.clamp(1, 127) as f32 / 127.0
    }

    /// This is a transparent, per-note gain adjustment, not a compressor with
    /// envelope follower or altered transients. Coefficients are empirical:
    /// Nord publishes the behavior of Dyn Comp 1..3 but not its gain curves.
    fn note_gain(&self, velocity: u8) -> f32 {
        let normalized = Self::velocity_amplitude(velocity);
        if self.dynamic_compression == 0 {
            return normalized;
        }
        // Concentrate the lift in soft/medium strokes. A faster taper near
        // velocity 127 avoids unexpectedly making medium-hard notes louder
        // than adjacent fully struck recorded layers.
        let boost_db = f32::from(self.dynamic_compression) * 3.0 * (1.0 - normalized).powf(1.3);
        normalized * 10.0_f32.powf(boost_db / 20.0)
    }

    fn frames_for_ms(&self, milliseconds: f64) -> u32 {
        (self.output_rate * milliseconds / 1000.0).round().max(1.0) as u32
    }

    fn fade_voice(voice: &mut Voice, frames: u32, attack_frames: u32) {
        if voice.fade_total != 0 {
            return;
        }
        voice.fade_total = frames;
        voice.fade_remaining = frames;
        // A note re-struck during the 2.5ms attack must not jump to full level
        // when its release begins before the onset ramp has completed.
        voice.fade_start = ((voice.elapsed_frames + 1) as f32 / attack_frames as f32).min(1.0);
        voice.held = false;
    }

    pub fn new(instrument: Arc<Instrument>, sample_rate: f64) -> Self {
        Self::from_bank(instrument, sample_rate)
    }

    /// Construct an engine backed by any [`SampleBank`] implementation
    /// (`.npno`, `.sf2`, `.sfz`, or synthetic test banks).
    pub fn from_bank(bank: Arc<dyn SampleBank>, sample_rate: f64) -> Self {
        let library_gain = 10.0_f32.powf(bank.global_gain_db() / 20.0);
        let output_rate = sample_rate.max(8_000.0);
        Self {
            bank,
            library_gain,
            apply_library_gain: true,
            output_rate,
            sinc: Arc::clone(SHARED_SINC.get_or_init(|| Arc::new(SincTable::new()))),
            soft_shelves: std::array::from_fn(|i| {
                SoftShelf::new(output_rate, i as f64 * f64::from(SOFT_SHELF_STEP_DB))
            }),
            timbre: TimbreProcessor::new(sample_rate),
            timbre_mode: PianoTimbre::Off,
            acoustic_sample_soft: true,
            resonance: SympatheticResonance::new(sample_rate),
            // Space for the short overlap when a 256-voice chord is damped
            // or re-struck; never force an allocation inside process().
            voices: Vec::with_capacity(VOICE_POOL_CAPACITY),
            sustain_down: false,
            sustain_position: 0,
            sostenuto_down: false,
            soft_pedal_down: false,
            dynamic_compression: 0,
            long_sustain_mode: 0,
            sustain_decay_per_frame: 10.0_f32
                .powf(-0.75 / (20.0 * sample_rate.max(8_000.0) as f32)),
            velocity_mode: VelocityMode::Distributed,
            audition_raw_pcm: false,
            output_gain: 1.0,
        }
    }

    /// Read-only access to the underlying [`SampleBank`].
    pub fn bank(&self) -> &dyn SampleBank {
        self.bank.as_ref()
    }

    pub fn active_voices(&self) -> usize {
        self.voices.len()
    }

    /// The library's own signed gain in dB, ahead of the user's Master Gain.
    pub fn library_gain_db(&self) -> f32 {
        self.bank.global_gain_db()
    }

    /// Toggle the verified NPNO header gain. Disabling this reverts to the
    /// legacy plugin's level without changing the user's Master Gain.
    pub fn set_library_gain_enabled(&mut self, enabled: bool) {
        self.apply_library_gain = enabled;
    }

    pub fn library_gain_enabled(&self) -> bool {
        self.apply_library_gain
    }

    /// OFF, 1, 2, 3. Takes effect on subsequent notes, so an existing note's
    /// attack and release retain a consistent dynamic response.
    pub fn set_dynamic_compression(&mut self, level: u8) {
        self.dynamic_compression = level.min(3);
    }

    pub fn dynamic_compression(&self) -> u8 {
        self.dynamic_compression
    }

    /// Optional sample-tail continuation. Switching affects only new notes,
    /// to avoid sudden jumps when automating the parameter mid-performance.
    pub fn set_long_sustain(&mut self, enabled: bool) {
        self.long_sustain_mode = if enabled { 1 } else { 0 };
    }

    pub fn long_sustain_enabled(&self) -> bool {
        self.long_sustain_mode != 0
    }

    pub fn analyzed_sustain_loops(&self) -> usize {
        self.bank.analyzed_sustain_loop_count()
    }

    /// Diagnostic quality of the analyzed tail for this key/velocity.
    /// None means the conservative analyzer kept the original finite stroke.
    pub fn sustain_loop_quality(&self, key: u8, velocity: u8) -> Option<f32> {
        let mut selection = [VoiceSelection::default(); 1];
        let count = self.bank.select_voices(
            key,
            velocity,
            SampleRole::Attack,
            self.velocity_mode,
            false,
            &mut selection,
        );
        if count == 0 {
            return None;
        }
        self.bank
            .sustain_loop(selection[0].sample_index)
            .map(|plan| plan.quality)
    }

    /// For acoustic Soft, optionally remap the *next* struck notes to genuine
    /// softer layers; for legacy/electrics use the previous soft shelf EQ.
    /// OFF remains bit-identical, and changing modes never rewrites PCM.
    pub fn set_timbre(&mut self, mode: PianoTimbre) {
        self.timbre_mode = mode;
        self.refresh_timbre_filter();
    }

    pub fn timbre(&self) -> PianoTimbre {
        self.timbre_mode
    }

    pub fn set_acoustic_sample_soft(&mut self, enabled: bool) {
        self.acoustic_sample_soft = enabled;
        self.refresh_timbre_filter();
    }

    pub fn acoustic_sample_soft(&self) -> bool {
        self.acoustic_sample_soft
    }

    /// Read-only A/B audit of the two recorded attack layer coordinates.
    /// The second value is the Stage-3-inspired Soft candidate, not a claim
    /// about the original keyboard's undocumented threshold formula.
    pub fn preview_acoustic_soft_layers(&self, key: u8, velocity: u8) -> Option<(u8, u8)> {
        let details = self.preview_acoustic_soft(key, velocity)?;
        Some((details.original_layer, details.selected_layer))
    }

    /// A/B diagnostics are read-only and report *estimated* spectral cuts,
    /// not firmware measurements. No samples are decoded in the audio thread.
    pub fn preview_acoustic_soft(&self, key: u8, velocity: u8) -> Option<AcousticSoftAudit> {
        self.bank
            .preview_acoustic_soft(key, velocity, self.velocity_mode)
    }

    fn soft_shelf_step(cut_db: f32) -> u8 {
        (cut_db / SOFT_SHELF_STEP_DB)
            .ceil()
            .clamp(0.0, (SOFT_SHELF_STEPS - 1) as f32) as u8
    }

    fn quantized_soft_shelf_db(cut_db: f32) -> f32 {
        f32::from(Self::soft_shelf_step(cut_db)) * SOFT_SHELF_STEP_DB
    }

    fn sample_soft_active(&self) -> bool {
        self.timbre_mode == PianoTimbre::Soft
            && self.acoustic_sample_soft
            && self.bank.supports_sample_soft()
            && !self.audition_raw_pcm
    }

    fn refresh_timbre_filter(&mut self) {
        let filter = if self.sample_soft_active() {
            // This generation's acoustic Soft uses real recorded attacks,
            // not another high shelf on top of their softer spectrum.
            PianoTimbre::Off
        } else {
            self.timbre_mode
        };
        self.timbre.set(filter);
    }

    /// Optional sympathetic resonance **prototype** independent of the
    /// recorded NPNO pedal-down bank. Disabled by default; this does not claim
    /// to match the Nord's undisclosed physically inspired DSP coefficients.
    /// A value of zero is an exact bypass and preserves the Dry reference.
    pub fn set_sympathetic_resonance(&mut self, amount: f32) {
        self.resonance.set_amount(amount);
    }

    pub fn sympathetic_resonance(&self) -> f32 {
        self.resonance.amount()
    }

    fn spawn(&mut self, key: u8, velocity: u8, role: SampleRole, release: bool, release_gain: f32) {
        let mut selections = [VoiceSelection::default(); bank::MAX_STRIKE_VOICES];
        let count = self.bank.select_voices(
            key,
            velocity,
            role,
            self.velocity_mode,
            !release && self.sample_soft_active(),
            &mut selections,
        );
        if count == 0 {
            return;
        }
        for &selection in &selections[..count] {
            self.spawn_selected(key, velocity, selection, release, release_gain);
        }
    }

    fn spawn_selected(
        &mut self,
        key: u8,
        velocity: u8,
        selection: VoiceSelection,
        release: bool,
        release_gain: f32,
    ) {
        let sample_index = selection.sample_index;
        let Some(pcm_view) = self.bank.sample_pcm(sample_index) else {
            return;
        };
        if pcm_view.frames() == 0 {
            return;
        }
        let Some(meta) = self.bank.sample_metadata(sample_index, key) else {
            return;
        };
        let soft_shelf_step = if !release && selection.soft_shelf_db > 0.0 {
            Self::soft_shelf_step(selection.soft_shelf_db)
        } else {
            0
        };
        let note_diff = f64::from(key) - f64::from(meta.root);
        let pitch = 2.0f64.powf((note_diff * 100.0 + meta.tune_cents) / 1200.0);
        let step = if self.audition_raw_pcm {
            1.0
        } else {
            f64::from(meta.sample_rate) * pitch / self.output_rate
        };
        let playing = self.voices.iter().filter(|v| v.fade_total == 0).count();
        if playing >= MAX_NORMAL_VOICES {
            // Prefer stealing an older mechanical release, then an already
            // lifted key, then an old sustained/held note. Do not hard-remove
            // it; keep a bounded 9 ms overlap so it cannot produce a click.
            let steal = self
                .voices
                .iter()
                .enumerate()
                .filter(|(_, v)| v.fade_total == 0)
                .max_by_key(|(_, v)| (v.is_release_sample as u8, (!v.held) as u8, v.elapsed_frames))
                .map(|(i, _)| i);
            if let Some(index) = steal {
                let frames = self.frames_for_ms(RETRIGGER_DAMP_MS);
                let attack = self.frames_for_ms(NOTE_ATTACK_MS);
                let release_attack = self.frames_for_ms(RELEASE_ATTACK_MS);
                let old = &mut self.voices[index];
                Self::fade_voice(
                    old,
                    frames,
                    if old.is_release_sample {
                        release_attack
                    } else {
                        attack
                    },
                );
            }
        }
        if self.voices.len() == self.voices.capacity() {
            // Extreme MIDI bursts can consume all spare fade-out slots within
            // one 9ms window. Discard the quietest retiring voice in O(1).
            let steal = self
                .voices
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let a_level = a.velocity_gain
                        * if a.fade_total == 0 {
                            1.0
                        } else {
                            a.fade_remaining as f32 / a.fade_total as f32
                        };
                    let b_level = b.velocity_gain
                        * if b.fade_total == 0 {
                            1.0
                        } else {
                            b.fade_remaining as f32 / b.fade_total as f32
                        };
                    a_level.total_cmp(&b_level)
                })
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.voices.swap_remove(steal);
        }
        let native_loop = if release {
            None
        } else {
            meta.native_loop
                .filter(|&(ls, le)| le <= pcm_view.frames() && le > ls + 32)
        };
        let native_loop_fade = native_loop.map_or(0, |(ls, le)| {
            ((meta.sample_rate as usize * 15) / 1_000).min((le - ls) / 4)
        });
        let loop_decay_per_frame = if native_loop.is_some() && meta.decay_db_per_sec > 0.0 {
            10.0_f32.powf(-meta.decay_db_per_sec / (20.0 * self.output_rate as f32))
        } else {
            1.0
        };
        self.voices.push(Voice {
            key,
            sample_index,
            position: 0.0,
            step,
            held: !release,
            sostenuto_held: false,
            is_release_sample: release,
            velocity,
            // Release is a separately recorded mechanical stroke, *not* a
            // second full-strength attack. Its gain is matched to the attack
            // velocity and recorded onset RMS in release_key().
            velocity_gain: if release {
                release_gain
            } else {
                self.note_gain(velocity)
            },
            region_gain: meta.gain,
            pan: meta.pan,
            soft_shelf_step,
            soft_shelf_state: SoftShelfState::default(),
            elapsed_frames: 0,
            fade_total: 0,
            fade_remaining: 0,
            fade_start: 1.0,
            native_loop,
            native_loop_fade,
            loop_decay_per_frame,
            release_seconds: meta.release_seconds,
            sustain_mode: if release { 0 } else { self.long_sustain_mode },
            loop_gain: 1.0,
            extension_gain: 1.0,
            extension_frames: 0,
        });
    }

    pub fn note_on(&mut self, key: u8, velocity: u8) {
        if velocity == 0 {
            self.note_off(key);
            return;
        }
        if key > 127 {
            return;
        }
        // Do not remove a sounding previous note sample at a non-zero point.
        // The short overlap suppresses sharp discontinuities without applying
        // any timbral EQ or compression to the sample material.
        let fade_frames = self.frames_for_ms(RETRIGGER_DAMP_MS);
        let attack_frames = self.frames_for_ms(NOTE_ATTACK_MS);
        let release_attack_frames = self.frames_for_ms(RELEASE_ATTACK_MS);
        for voice in &mut self.voices {
            if voice.key == key {
                Self::fade_voice(
                    voice,
                    fade_frames,
                    if voice.is_release_sample {
                        release_attack_frames
                    } else {
                        attack_frames
                    },
                );
            }
        }
        self.resonance.note_on(key);
        // CC67 (una corda/soft) requests a gentler recorded strike. Route to
        // a softer EXISTING velocity layer instead of synthesizing an EQ curve
        // or modifying the sample. Only subsequent notes are affected.
        let velocity = if self.soft_pedal_down {
            ((u16::from(velocity) * 4 + 2) / 5).max(1) as u8
        } else {
            velocity
        };
        let role = if self.sustain_down && self.bank.has_role(key, SampleRole::Resonance) {
            SampleRole::Resonance
        } else {
            SampleRole::Attack
        };
        self.spawn(key, velocity, role, false, 1.0);
    }

    pub fn note_off(&mut self, key: u8) {
        if key > 127 {
            return;
        }
        for voice in &mut self.voices {
            if voice.key == key && !voice.is_release_sample && voice.fade_total == 0 {
                voice.held = false;
            }
        }
        self.resonance.note_off(key);
        if !self.sustain_down && key <= self.bank.damper_top() {
            self.release_key(key);
        }
    }

    /// A host MIDI choke means *stop*, not *strike the key-release sample*.
    /// Retire that key's voices in a few milliseconds to avoid a discontinuity.
    pub fn choke_note(&mut self, key: u8) {
        if key > 127 {
            return;
        }
        let frames = self.frames_for_ms(CHOKE_DAMP_MS);
        let attack_frames = self.frames_for_ms(NOTE_ATTACK_MS);
        let release_frames = self.frames_for_ms(RELEASE_ATTACK_MS);
        for voice in &mut self.voices {
            if voice.key == key {
                Self::fade_voice(
                    voice,
                    frames,
                    if voice.is_release_sample {
                        release_frames
                    } else {
                        attack_frames
                    },
                );
            }
        }
        self.resonance.note_off(key);
    }

    fn release_key(&mut self, key: u8) {
        let parent = self
            .voices
            .iter()
            .filter(|voice| {
                voice.key == key
                    && !voice.held
                    && !voice.sostenuto_held
                    && !voice.is_release_sample
                    && voice.fade_total == 0
            })
            .max_by_key(|voice| voice.velocity)
            .copied();
        if let Some(parent) = parent {
            let mut release_sel = [VoiceSelection::default(); 1];
            let has_release = self.bank.select_voices(
                key,
                parent.velocity,
                SampleRole::Release,
                self.velocity_mode,
                false,
                &mut release_sel,
            ) > 0;
            let parent_level = self
                .bank
                .sample_metadata(parent.sample_index, key)
                .map_or(0.0, |meta| meta.onset_rms);
            let release_level = if has_release {
                self.bank
                    .sample_metadata(release_sel[0].sample_index, key)
                    .map_or(0.0, |meta| meta.onset_rms)
            } else {
                0.0
            };
            // Key-off PCM may have a *higher* recorded peak than the note it
            // ends. Normalize its initial average energy relative to the
            // chosen attack, avoiding artificial jumps across piano banks.
            // Never boost it: cap gain at -7dB even if the release file is
            // exceptionally quiet. This control is intentionally conservative.
            let relative_gain = (0.16 * parent_level / release_level.max(0.00001)).min(0.45);
            let age_seconds = parent.elapsed_frames as f32 / self.output_rate as f32;
            let aging = 1.0 / (1.0 + age_seconds / 3.5);
            // Match the same velocity gain used at NoteOn, including optional
            // Dyn Comp. Otherwise the mechanical release would become
            // unnaturally quiet relative to the stronger sustained note.
            // On a long extended hold the audible loop has been decaying for
            // seconds. A full-strength release stroke at that point sounds
            // like an isolated mechanical pop. Follow the actual extended
            // voice envelope (legacy voices remain unchanged).
            let extension_tail = if parent.extension_frames > 0 {
                ((self.output_rate * 20.0 - parent.extension_frames as f64)
                    / (self.output_rate * 5.0))
                    .clamp(0.0, 1.0) as f32
            } else {
                1.0
            };
            let gain = parent.velocity_gain
                * relative_gain
                * aging
                * parent.loop_gain
                * parent.extension_gain
                * extension_tail;

            // Partial damper: shorter than sustained notes, longer than the
            // fully closed damper. The endpoint at CC64=0 retains the exact
            // proven 24ms damping for NPNO; SF2/SFZ regions with an explicit
            // envelope release (and no separate release sample) honor that time.
            let half = (self.sustain_position.min(63) as f64 / 63.0).powi(2);
            let base_damp_ms = match parent.release_seconds {
                Some(seconds) if !has_release => f64::from(seconds) * 1000.0,
                _ => NOTE_DAMP_MS,
            };
            let fade_frames = self.frames_for_ms(base_damp_ms + 340.0 * half);
            let attack_frames = self.frames_for_ms(NOTE_ATTACK_MS);
            for voice in &mut self.voices {
                if voice.key == key
                    && !voice.held
                    && !voice.sostenuto_held
                    && !voice.is_release_sample
                {
                    Self::fade_voice(voice, fade_frames, attack_frames);
                }
            }
            if has_release {
                self.spawn(
                    key,
                    parent.velocity,
                    SampleRole::Release,
                    true,
                    if self.audition_raw_pcm { 1.0 } else { gain },
                );
            }
        }
    }

    pub fn sustain(&mut self, down: bool) {
        self.set_sustain_position(if down { 127 } else { 0 });
    }

    /// Seven-bit pedal position, preserving the historical full on/off action
    /// at values 64..127. Partial values vary damping time on note release.
    pub fn set_sustain_position(&mut self, position: u8) {
        let down = position >= 64;
        self.sustain_position = position.min(127);
        // Acoustic-resonance modulation is continuous even when the sampled
        // damper bank still changes at the full-pedal MIDI threshold.
        self.resonance.sustain_position(self.sustain_position);
        if self.sustain_down == down {
            return;
        }
        self.sustain_down = down;
        if !down {
            // Bounded fixed-size stack array; no heap allocations in RT path.
            let mut keys = [false; 128];
            let damper_top = self.bank.damper_top();
            for voice in &self.voices {
                if !voice.held
                    && !voice.sostenuto_held
                    && !voice.is_release_sample
                    && voice.key <= damper_top
                {
                    keys[voice.key as usize] = true;
                }
            }
            for (key, &needs_release) in keys.iter().enumerate() {
                if needs_release {
                    self.release_key(key as u8);
                }
            }
        }
    }

    /// CC66 captures only currently depressed keys. Notes struck after the
    /// pedal goes down play normally and will damp at NoteOff without CC64.
    pub fn sostenuto(&mut self, down: bool) {
        if self.sostenuto_down == down {
            return;
        }
        self.sostenuto_down = down;
        if down {
            for voice in &mut self.voices {
                if voice.held && !voice.is_release_sample && voice.fade_total == 0 {
                    voice.sostenuto_held = true;
                    self.resonance.sostenuto(voice.key, true);
                }
            }
        } else {
            let mut keys = [false; 128];
            for voice in &mut self.voices {
                if voice.sostenuto_held {
                    voice.sostenuto_held = false;
                    self.resonance.sostenuto(voice.key, false);
                    if !voice.held
                        && !voice.is_release_sample
                        && voice.fade_total == 0
                        && !self.sustain_down
                    {
                        keys[voice.key as usize] = true;
                    }
                }
            }
            for (key, &release) in keys.iter().enumerate() {
                if release {
                    self.release_key(key as u8);
                }
            }
        }
    }

    /// CC67 selects softer existing recorded layers for following notes.
    pub fn soft_pedal(&mut self, down: bool) {
        self.soft_pedal_down = down;
    }

    pub fn sustain_position(&self) -> u8 {
        self.sustain_position
    }

    pub fn sostenuto_down(&self) -> bool {
        self.sostenuto_down
    }

    pub fn soft_pedal_down(&self) -> bool {
        self.soft_pedal_down
    }

    pub fn all_notes_off(&mut self) {
        self.voices.clear();
        self.sustain_down = false;
        self.sustain_position = 0;
        self.sostenuto_down = false;
        self.soft_pedal_down = false;
        self.resonance.all_notes_off();
    }

    pub fn render_frame(&mut self) -> [f32; 2] {
        let mut out = [0.0f32; 2];
        let mut write = 0;
        let attack_frames = self.frames_for_ms(NOTE_ATTACK_MS);
        let release_attack_frames = self.frames_for_ms(RELEASE_ATTACK_MS);
        let tail_frames = self.frames_for_ms(SAMPLE_END_MS);
        for read in 0..self.voices.len() {
            let mut voice = self.voices[read];
            let Some(pcm_view) = self.bank.sample_pcm(voice.sample_index) else {
                continue;
            };
            let sample_frames = pcm_view.frames();
            if sample_frames == 0 {
                continue;
            }
            let native_loop = if !self.audition_raw_pcm {
                voice.native_loop
            } else {
                None
            };
            let looping = if native_loop.is_none()
                && voice.sustain_mode != 0
                && !self.audition_raw_pcm
            {
                self.bank
                    .sustain_loop(voice.sample_index)
                    .filter(|plan| plan.end <= sample_frames && plan.end > plan.start + plan.fade)
            } else {
                None
            };
            if let Some((ls, le)) = native_loop {
                let fade = voice.native_loop_fade;
                if le > ls + fade && voice.position >= le as f64 {
                    let length = (le - ls - fade) as f64;
                    let overshoot = voice.position - le as f64;
                    voice.position = (ls + fade) as f64 + overshoot.rem_euclid(length);
                }
                if voice.loop_decay_per_frame < 1.0 {
                    voice.extension_gain *= voice.loop_decay_per_frame;
                }
            }
            // Wrap to the END of the alternate crossfade window: the preceding
            // frame already blended it up to 100%. Carry all overshoot for
            // different host sample rates and pitch ratios.
            if let Some(plan) = looping
                && voice.position >= plan.end as f64
            {
                let length = (plan.end - plan.start - plan.fade) as f64;
                let overshoot = voice.position - plan.end as f64;
                let wraps = (overshoot / length).floor() as i32 + 1;
                voice.position =
                    plan.start as f64 + plan.fade as f64 + overshoot.rem_euclid(length);
                voice.loop_gain *= plan.next_gain.powi(wraps);
                // A fresh native recording often ends before a piano's
                // true acoustic tail. Extend with a slow independent
                // exponential falloff, even when the loop candidate's
                // local RMS is almost level (otherwise it can drone).
                voice.extension_frames = voice.extension_frames.max(1);
            }
            if voice.extension_frames > 0 {
                voice.extension_gain *= self.sustain_decay_per_frame;
                voice.extension_frames += 1;
            }
            if voice.position >= sample_frames as f64
                || (voice.fade_total > 0 && voice.fade_remaining == 0)
                || (looping.is_some() && voice.loop_gain < 0.0005)
                || (native_loop.is_some() && voice.extension_gain < 0.0005)
                || voice.extension_frames > (self.output_rate * 20.0) as u64
            {
                continue;
            }
            let mut pcm = if self.audition_raw_pcm {
                let frame = voice.position as usize;
                [
                    pcm_view.left[frame] as f32 / 32768.0,
                    pcm_view.right[frame] as f32 / 32768.0,
                ]
            } else {
                self.sinc.read_pcm(pcm_view, voice.position, voice.step)
            };
            if let Some((ls, le)) = native_loop {
                let fade = voice.native_loop_fade;
                if fade > 0 && voice.position >= (le - fade) as f64 {
                    let alt_pos = ls as f64 + voice.position - (le - fade) as f64;
                    let alt = self.sinc.read_pcm(pcm_view, alt_pos, voice.step);
                    let frac = ((voice.position - (le - fade) as f64) / fade as f64)
                        .clamp(0.0, 1.0) as f32;
                    let weight = frac * frac * (3.0 - 2.0 * frac);
                    pcm[0] = pcm[0] * (1.0 - weight) + alt[0] * weight;
                    pcm[1] = pcm[1] * (1.0 - weight) + alt[1] * weight;
                }
            }
            if let Some(plan) = looping {
                if voice.position >= (plan.end - plan.fade) as f64 {
                    let alternate_position =
                        plan.start as f64 + voice.position - (plan.end - plan.fade) as f64;
                    let alternate = self.sinc.read_pcm(pcm_view, alternate_position, voice.step);
                    let weight = plan.mix_weight(voice.position);
                    // Equal-gain: the signals were matched for phase and level
                    // during import. Avoid equal-power boosts for correlated PCM.
                    for channel in 0..2 {
                        pcm[channel] = pcm[channel] * voice.loop_gain * (1.0 - weight)
                            + alternate[channel] * voice.loop_gain * plan.next_gain * weight;
                    }
                } else {
                    pcm[0] *= voice.loop_gain;
                    pcm[1] *= voice.loop_gain;
                }
            }
            if voice.soft_shelf_step != 0 && !self.audition_raw_pcm {
                pcm = self.soft_shelves[usize::from(voice.soft_shelf_step)]
                    .process(pcm, &mut voice.soft_shelf_state);
            }
            let envelope = if self.audition_raw_pcm {
                1.0
            } else if voice.fade_total > 0 {
                voice.fade_start * voice.fade_remaining as f32 / voice.fade_total as f32
            } else {
                let ramp = if voice.is_release_sample {
                    release_attack_frames
                } else {
                    attack_frames
                };
                ((voice.elapsed_frames + 1) as f32 / ramp as f32).min(1.0)
            };
            // Near the very end of finite strokes the source may still
            // contain non-zero samples. A short, pitch-independent fade avoids
            // the endpoint becoming a one-sample discontinuity (click), but
            // never repeats or extends the source beyond its real duration.
            let source_frames_left = sample_frames as f64 - voice.position;
            let tail = if self.audition_raw_pcm || looping.is_some() || native_loop.is_some() {
                1.0
            } else {
                (source_frames_left / (voice.step * f64::from(tail_frames))).clamp(0.0, 1.0) as f32
            };
            let extension_tail = if voice.extension_frames > 0 {
                let from = self.output_rate * 15.0;
                let until = self.output_rate * 20.0;
                ((until - voice.extension_frames as f64) / (until - from)).clamp(0.0, 1.0) as f32
            } else {
                1.0
            };
            let gain =
                voice.velocity_gain * envelope * tail * voice.extension_gain * extension_tail;
            if self.audition_raw_pcm {
                out[0] += pcm[0] * gain;
                out[1] += pcm[1] * gain;
            } else {
                let scaled = gain * voice.region_gain;
                out[0] += pcm[0] * scaled * voice.pan[0];
                out[1] += pcm[1] * scaled * voice.pan[1];
            }
            voice.position += voice.step;
            voice.elapsed_frames += 1;
            if voice.fade_total > 0 {
                voice.fade_remaining = voice.fade_remaining.saturating_sub(1);
                if voice.fade_remaining == 0 {
                    continue;
                }
            }
            self.voices[write] = voice;
            write += 1;
        }
        self.voices.truncate(write);
        // `audition_raw_pcm` is an explicit 1:1 decoded-file reference and
        // bypasses the library's Nord playback gain. The user's explicit
        // output_gain remains available for diagnostic audition levels.
        // In normal playback apply the format's hardware-verified header gain
        // exactly once after mixing voices, before the optional DSP effects.
        let output_gain = if self.audition_raw_pcm || !self.apply_library_gain {
            self.output_gain
        } else {
            self.output_gain * self.library_gain
        };
        let dry = [out[0] * output_gain, out[1] * output_gain];
        let with_resonance = self.resonance.process(dry);
        self.timbre.process(with_resonance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_memory_guard_keeps_headroom_for_host_and_other_plugins() {
        const MIB: u64 = 1024 * 1024;
        assert!(!enough_memory_for(700 * MIB, 650 * MIB));
        assert!(enough_memory_for(800 * MIB, 650 * MIB));
        assert!(!enough_memory_for(300 * MIB, u64::MAX));
    }

    #[test]
    fn instruments_share_immutable_sinc_tables() {
        let instrument = synthetic_instrument();
        let mut a = Engine::new(Arc::clone(&instrument), 44_100.0);
        let mut b = Engine::new(instrument, 48_000.0);
        assert!(Arc::ptr_eq(&a.sinc, &b.sinc));
        a.note_on(60, 100);
        b.note_on(60, 100);
        for _ in 0..32 {
            assert!(a.render_frame().iter().all(|sample| sample.is_finite()));
            assert!(b.render_frame().iter().all(|sample| sample.is_finite()));
        }
    }

    fn synthetic_instrument() -> Arc<Instrument> {
        let mut lookup: [[Vec<usize>; 3]; 128] = array::from_fn(|_| array::from_fn(|_| Vec::new()));
        let samples: Vec<_> = [Bank::Attack, Bank::Resonance, Bank::Release]
            .into_iter()
            .map(|bank| Sample {
                root: 60,
                layer: 0,
                bank,
                trim_raw: 0,
                decay_raw: 0,
                onset_rms: 0.275,
                pcm: vec![vec![10_000; 8_000], vec![8_000; 8_000]],
            })
            .collect();
        for (idx, sample) in samples.iter().enumerate() {
            lookup[60][sample.bank as usize].push(idx);
        }
        let mut key_map = [npno::UNCOVERED; 128];
        key_map[60] = 60;
        Arc::new(Instrument {
            name: "synthetic".to_owned(),
            variant: "test".to_owned(),
            sample_rate: 35_002,
            damper_top: 88,
            global_gain_raw: 0,
            samples,
            sample_treble_ratio: vec![0.0; 3],
            has_acoustic_resonance: true,
            sustain_loops: vec![None; 3],
            lookup,
            fine_tune_units: [0; 128],
            key_map,
        })
    }

    #[test]
    fn sinc_interpolates_constant_pcm() {
        let table = SincTable::new();
        let sample = Sample {
            root: 60,
            layer: 0,
            bank: Bank::Attack,
            trim_raw: 0,
            decay_raw: 0,
            onset_rms: 0.4,
            pcm: vec![vec![16384; 100], vec![-8192; 100]],
        };
        let p = table.read(&sample, 50.5, 1.0);
        assert!((p[0] - 0.5).abs() < 1e-4, "{p:?}");
        assert!((p[1] + 0.25).abs() < 1e-4, "{p:?}");
    }

    #[test]
    fn pitched_up_resampling_suppresses_high_frequency_aliasing() {
        let sample = Sample {
            root: 60,
            layer: 0,
            bank: Bank::Attack,
            trim_raw: 0,
            decay_raw: 0,
            onset_rms: 0.2,
            // An above-Nyquist component for a 2x downsampling ratio.
            pcm: vec![
                (0..8192)
                    .map(|i| (i16::MAX as f64
                        * 0.8
                        * (std::f64::consts::TAU * 0.37 * i as f64).sin())
                        as i16)
                    .collect::<Vec<_>>();
                2
            ],
        };
        let table = SincTable::new();
        let mut suppressed = 0.0f64;
        let mut unsuppressed = 0.0f64;
        for i in 100..4000 {
            let pos = 2.0 * i as f64;
            let a = table.read(&sample, pos, 2.0);
            let b = table.read(&sample, pos, 1.0);
            suppressed += f64::from(a[0] * a[0]);
            unsuppressed += f64::from(b[0] * b[0]);
        }
        assert!(
            suppressed < unsuppressed * 0.03,
            "aliasing not sufficiently reduced: {suppressed}/{unsuppressed}"
        );
    }

    #[test]
    fn sinc_cutoff_is_continuous_across_resampling_band_boundaries() {
        // A 0.44 cycles/source-frame treble partial used to lose several dB
        // instantaneously at the 1.0 -> 1.000001 resampling threshold.
        let sample = Sample {
            root: 60,
            layer: 0,
            bank: Bank::Attack,
            trim_raw: 0,
            decay_raw: 0,
            onset_rms: 0.3,
            pcm: vec![
                (0..12_000)
                    .map(|i| (24_000.0 * (std::f64::consts::TAU * 0.44 * i as f64).sin()) as i16)
                    .collect::<Vec<_>>();
                2
            ],
        };
        let table = SincTable::new();
        let rms = |step: f64| -> f64 {
            let mut sum = 0.0;
            for frame in 1000..8000 {
                let a = table.read(&sample, frame as f64 * step, step)[0] as f64;
                sum += a * a;
            }
            (sum / 7000.0).sqrt()
        };
        for boundary in [1.0_f64, 0.95 / 0.90, 0.95 / 0.80, 0.95 / 0.65] {
            let before = rms(boundary - 0.000001);
            let after = rms(boundary + 0.000001);
            assert!(
                (before - after).abs() / before.max(0.00001) < 0.01,
                "abrupt spectral change at step {boundary}: {before} vs {after}"
            );
        }
    }

    #[test]
    fn pedal_down_selects_resonance_bank_and_pedal_up_releases() {
        let instrument = synthetic_instrument();
        let mut engine = Engine::new(instrument, 48_000.0);
        engine.note_on(60, 110);
        assert_eq!(engine.voices.last().unwrap().sample_index, 0);
        engine.note_off(60);
        assert_eq!(engine.voices.len(), 2); // original attack fades while release starts
        assert!(engine.voices[0].fade_remaining > 0);
        assert_eq!(engine.voices[1].sample_index, 2);
        engine.all_notes_off();

        engine.sustain(true);
        engine.note_on(60, 80);
        assert_eq!(engine.voices[0].sample_index, 1);
        engine.note_off(60);
        assert_eq!(engine.voices.len(), 1); // sustained, no release yet
        engine.sustain(false);
        assert_eq!(engine.voices.len(), 2);
        assert!(engine.voices[0].fade_remaining > 0);
        assert_eq!(engine.voices[1].sample_index, 2);
    }

    #[test]
    fn half_pedal_changes_damper_time_without_changing_full_sustain() {
        let piano = synthetic_instrument();
        let mut closed = Engine::new(Arc::clone(&piano), 48_000.0);
        closed.note_on(60, 100);
        closed.note_off(60);
        let original_fade = closed.voices[0].fade_total;
        assert_eq!(original_fade, closed.frames_for_ms(NOTE_DAMP_MS));

        let mut half = Engine::new(Arc::clone(&piano), 48_000.0);
        half.set_sustain_position(48);
        half.note_on(60, 100);
        half.note_off(60);
        assert!(!half.sustain_down);
        assert!(half.voices[0].fade_total > original_fade * 4);
        assert!(half.voices.iter().any(|voice| voice.is_release_sample));

        let mut full = Engine::new(piano, 48_000.0);
        full.set_sustain_position(127);
        full.note_on(60, 100);
        full.note_off(60);
        assert_eq!(full.voices.len(), 1);
        assert_eq!(full.voices[0].fade_total, 0);
        full.set_sustain_position(0);
        assert!(full.voices[0].fade_total > 0);
    }

    #[test]
    fn sostenuto_holds_only_existing_held_keys_and_releases_on_pedal_up() {
        let mut piano = synthetic_instrument();
        let instrument = Arc::get_mut(&mut piano).unwrap();
        for bank in [Bank::Attack, Bank::Resonance, Bank::Release] {
            let mut sample = instrument.samples[bank as usize].pcm.clone();
            sample[0].fill(6_000);
            let index = instrument.samples.len();
            instrument.samples.push(Sample {
                root: 64,
                layer: 0,
                bank,
                trim_raw: 0,
                decay_raw: 0,
                onset_rms: 0.22,
                pcm: sample,
            });
            instrument.lookup[64][bank as usize].push(index);
        }
        instrument.key_map[64] = 64;

        let mut engine = Engine::new(piano, 48_000.0);
        engine.note_on(60, 100);
        engine.sostenuto(true);
        engine.note_on(64, 100);
        engine.note_off(60);
        engine.note_off(64);
        assert!(
            engine
                .voices
                .iter()
                .any(|v| v.key == 60 && v.sostenuto_held && v.fade_total == 0)
        );
        assert!(
            engine
                .voices
                .iter()
                .any(|v| v.key == 64 && !v.is_release_sample && v.fade_total > 0)
        );
        assert!(
            !engine
                .voices
                .iter()
                .any(|v| v.key == 60 && v.is_release_sample)
        );
        engine.sostenuto(false);
        assert!(
            engine
                .voices
                .iter()
                .any(|v| v.key == 60 && v.fade_total > 0)
        );
        assert!(
            engine
                .voices
                .iter()
                .any(|v| v.key == 60 && v.is_release_sample)
        );
    }

    #[test]
    fn soft_pedal_reuses_real_soft_sample_layer_only_for_new_strikes() {
        let mut piano = synthetic_instrument();
        let instrument = Arc::get_mut(&mut piano).unwrap();
        let mut soft = instrument.samples[0].pcm.clone();
        soft[0].fill(5_000);
        let soft_index = instrument.samples.len();
        instrument.samples.push(Sample {
            root: 60,
            layer: 60,
            bank: Bank::Attack,
            trim_raw: 0,
            decay_raw: 0,
            onset_rms: 0.14,
            pcm: soft,
        });
        instrument.lookup[60][Bank::Attack as usize].push(soft_index);
        let mut engine = Engine::new(piano, 48_000.0);
        engine.note_on(60, 70);
        assert_eq!(engine.voices.last().unwrap().sample_index, 0);
        engine.all_notes_off();
        engine.soft_pedal(true);
        engine.note_on(60, 70);
        assert_eq!(engine.voices.last().unwrap().sample_index, soft_index);
        assert_eq!(engine.voices.last().unwrap().velocity, 56);
        engine.soft_pedal(false);
        assert_eq!(engine.voices.last().unwrap().velocity, 56);
    }

    #[test]
    fn recorded_acoustic_soft_selects_spectrally_gentler_layers_without_changing_velocity() {
        let mut piano = synthetic_instrument();
        let ins = Arc::get_mut(&mut piano).unwrap();
        ins.sample_treble_ratio[0] = 0.20;
        let soft_pcm = ins.samples[0].pcm.clone();
        for (layer, ratio, rms) in [(24, 0.09, 0.25), (48, 0.022, 0.20), (72, 0.003, 0.18)] {
            let idx = ins.samples.len();
            ins.samples.push(Sample {
                root: 60,
                layer,
                bank: Bank::Attack,
                trim_raw: 0,
                decay_raw: 0,
                onset_rms: rms,
                pcm: soft_pcm.clone(),
            });
            ins.sample_treble_ratio.push(ratio);
            ins.sustain_loops.push(None);
            ins.lookup[60][Bank::Attack as usize].push(idx);
        }
        let expected = ins
            .choose(60, 110, Bank::Attack, VelocityMode::Distributed)
            .unwrap();
        let softened = ins
            .choose_acoustic_soft(60, 110, Bank::Attack, VelocityMode::Distributed)
            .unwrap();
        assert_eq!(ins.samples[expected].layer, 0);
        assert_eq!(ins.samples[softened.sample_index].layer, 24);
        assert_eq!(softened.layer_steps, 1);
        assert!(softened.residual_shelf_db > 0.0);
        assert_eq!(
            ins.choose_acoustic_soft(60, 110, Bank::Attack, VelocityMode::FixedLayer(0))
                .map(|choice| choice.sample_index),
            Some(expected),
            "fixed diagnostic layer must not be remapped"
        );

        let mut regular = Engine::new(Arc::clone(&piano), 48_000.0);
        let mut legacy = Engine::new(Arc::clone(&piano), 48_000.0);
        let mut modern = Engine::new(piano, 48_000.0);
        regular.note_on(60, 110);
        legacy.set_acoustic_sample_soft(false);
        legacy.set_timbre(PianoTimbre::Soft);
        legacy.note_on(60, 110);
        modern.set_timbre(PianoTimbre::Soft);
        modern.note_on(60, 110);
        assert_eq!(regular.voices[0].sample_index, expected);
        assert_eq!(legacy.voices[0].sample_index, expected);
        assert_eq!(modern.voices[0].sample_index, softened.sample_index);
        assert_ne!(modern.voices[0].soft_shelf_step, 0);
        assert_eq!(modern.voices[0].velocity, 110);
        assert_eq!(
            modern.voices[0].velocity_gain,
            regular.voices[0].velocity_gain
        );
        assert_eq!(modern.timbre(), PianoTimbre::Soft);
        assert!((legacy.render_frame()[0] - regular.render_frame()[0]).abs() < 0.01);
        modern.set_timbre(PianoTimbre::Off);
        assert_eq!(
            modern.voices[0].sample_index, softened.sample_index,
            "already sounding samples stay stable"
        );
        modern.note_on(60, 110);
        assert_eq!(modern.voices.last().unwrap().sample_index, expected);
    }

    #[test]
    fn acoustic_soft_never_jumps_more_than_two_strokes_even_if_later_one_is_darker() {
        let mut piano = synthetic_instrument();
        let ins = Arc::get_mut(&mut piano).unwrap();
        ins.sample_treble_ratio[0] = 0.2;
        let pcm = ins.samples[0].pcm.clone();
        for (layer, ratio) in [(15, 0.18), (30, 0.06), (45, 0.0001)] {
            let index = ins.samples.len();
            ins.samples.push(Sample {
                root: 60,
                layer,
                bank: Bank::Attack,
                trim_raw: 0,
                decay_raw: 0,
                onset_rms: ins.samples[0].onset_rms,
                pcm: pcm.clone(),
            });
            ins.sample_treble_ratio.push(ratio);
            ins.sustain_loops.push(None);
            ins.lookup[60][Bank::Attack as usize].push(index);
        }
        let choice = ins
            .choose_acoustic_soft(60, 127, Bank::Attack, VelocityMode::Distributed)
            .unwrap();
        assert_eq!(choice.layer_steps, 2);
        assert_eq!(ins.samples[choice.sample_index].layer, 30);
        assert!(choice.residual_shelf_db > 0.0);

        let mut dry = Engine::new(Arc::clone(&piano), 48_000.0);
        let mut soft = Engine::new(piano, 48_000.0);
        soft.set_timbre(PianoTimbre::Soft);
        dry.note_on(60, 127);
        soft.note_on(60, 127);
        assert_eq!(dry.voices[0].velocity_gain, soft.voices[0].velocity_gain);
        assert_eq!(soft.voices[0].velocity, 127);
    }

    #[test]
    fn acoustic_soft_fallback_filters_each_stereo_voice_without_stealing_midi_dynamics() {
        let mut piano = synthetic_instrument();
        let ins = Arc::get_mut(&mut piano).unwrap();
        let frames = 10_000;
        let pcm: Vec<i16> = (0..frames)
            .map(|i| {
                (12_000.0 * (std::f64::consts::TAU * 6_000.0 * i as f64 / 35_002.0).sin()) as i16
            })
            .collect();
        ins.samples[0].pcm = vec![pcm.clone(), pcm];
        ins.sample_treble_ratio[0] = 0.25;

        let mut dry = Engine::new(Arc::clone(&piano), 48_000.0);
        let mut modern = Engine::new(Arc::clone(&piano), 48_000.0);
        modern.set_timbre(PianoTimbre::Soft);
        dry.note_on(60, 127);
        modern.note_on(60, 127);
        assert_eq!(dry.voices[0].sample_index, modern.voices[0].sample_index);
        assert_eq!(dry.voices[0].velocity_gain, modern.voices[0].velocity_gain);
        assert!(modern.voices[0].soft_shelf_step > 0);
        let (mut dry_power, mut soft_power) = (0.0f64, 0.0f64);
        for frame in 0..4_500 {
            let a = dry.render_frame();
            let b = modern.render_frame();
            assert_eq!(a[0], a[1], "identical PCM channels should stay identical");
            assert_eq!(b[0], b[1], "fallback must not invent stereo spread");
            if frame > 1_500 {
                dry_power += f64::from(a[0]).powi(2);
                soft_power += f64::from(b[0]).powi(2);
            }
        }
        assert!(
            soft_power < dry_power * 0.55 && soft_power > dry_power * 0.15,
            "Soft must gently remove treble without muting the recorded note: {soft_power}/{dry_power}"
        );

        let mut off = Engine::new(Arc::clone(&piano), 48_000.0);
        let mut off_other_setting = Engine::new(Arc::clone(&piano), 48_000.0);
        off_other_setting.set_acoustic_sample_soft(false);
        off.note_on(60, 127);
        off_other_setting.note_on(60, 127);
        for _ in 0..2_048 {
            assert_eq!(off.render_frame(), off_other_setting.render_frame());
        }

        drop(dry);
        drop(modern);
        drop(off);
        drop(off_other_setting);
        let mut electric = Arc::try_unwrap(piano).unwrap();
        electric.has_acoustic_resonance = false;
        let electric = Arc::new(electric);
        let mut legacy = Engine::new(Arc::clone(&electric), 48_000.0);
        let mut modern_ep = Engine::new(electric, 48_000.0);
        legacy.set_acoustic_sample_soft(false);
        legacy.set_timbre(PianoTimbre::Soft);
        modern_ep.set_timbre(PianoTimbre::Soft);
        legacy.note_on(60, 110);
        modern_ep.note_on(60, 110);
        assert_eq!(modern_ep.voices[0].soft_shelf_step, 0);
        for _ in 0..2_048 {
            assert_eq!(legacy.render_frame(), modern_ep.render_frame());
        }
    }

    #[test]
    fn soft_shelf_coefficients_are_finite_stable_and_stereo_symmetric_at_host_rates() {
        for rate in [44_100.0, 48_000.0, 96_000.0] {
            let shelf = SoftShelf::new(rate, 5.0);
            let mut state = SoftShelfState::default();
            let mut energy = 0.0f64;
            for n in 0..20_000 {
                let v = (std::f64::consts::TAU * 8_000.0 * n as f64 / rate).sin() as f32 * 0.2;
                let result = shelf.process([v, -v], &mut state);
                assert!(result.iter().all(|sample| sample.is_finite()));
                assert!((result[0] + result[1]).abs() < 1e-6);
                if n > 3_000 {
                    energy += f64::from(result[0]).powi(2);
                }
            }
            let rms = (energy / 17_000.0).sqrt();
            assert!((0.07..0.10).contains(&rms), "rate={rate} rms={rms}");
        }
    }

    #[test]
    fn render_output_is_finite_and_note_on_zero_means_off() {
        let mut engine = Engine::new(synthetic_instrument(), 48_000.0);
        engine.note_on(60, 110);
        assert_eq!(engine.active_voices(), 1);
        for _ in 0..256 {
            let f = engine.render_frame();
            assert!(f.into_iter().all(f32::is_finite));
        }
        engine.note_on(60, 0);
        assert!(engine.voices.iter().any(|voice| voice.is_release_sample));
    }

    #[test]
    fn raw_audition_is_exact_pcm_before_mixing() {
        let piano = synthetic_instrument();
        let expected = [piano.samples[0].pcm[0][0], piano.samples[0].pcm[1][0]];
        let mut engine = Engine::new(piano, 35_002.0);
        engine.output_gain = 1.0;
        engine.audition_raw_pcm = true;
        engine.note_on(60, 127);
        let samples = engine.render_frame();
        assert_eq!(
            samples,
            [expected[0] as f32 / 32768.0, expected[1] as f32 / 32768.0]
        );
    }

    #[test]
    fn velocity_responds_monotonically_even_when_one_sample_layer_is_shared() {
        let gains = [1, 22, 64, 100, 127].map(Engine::velocity_amplitude);
        assert!(gains.windows(2).all(|pair| pair[0] < pair[1]), "{gains:?}");
        assert!((gains[0] - 1.0 / 127.0).abs() < 1e-6, "{gains:?}");
        assert!((gains[2] - 64.0 / 127.0).abs() < 1e-6, "{gains:?}");
        assert!((gains[4] - 1.0).abs() < 0.00001);

        // This synthetic library deliberately has only ONE stored attack
        // layer, ensuring the amp response cannot be attributed to choosing
        // a different recording.
        let piano = synthetic_instrument();
        let mut quiet = Engine::new(Arc::clone(&piano), 35_002.0);
        let mut loud = Engine::new(piano, 35_002.0);
        quiet.audition_raw_pcm = true;
        loud.audition_raw_pcm = true;
        quiet.note_on(60, 22);
        loud.note_on(60, 120);
        assert!(loud.render_frame()[0] > quiet.render_frame()[0] * 4.0);
    }

    #[test]
    fn npno_header_gain_is_applied_once_to_audio_but_not_raw_pcm_audition() {
        let mut piano = synthetic_instrument();
        Arc::get_mut(&mut piano).unwrap().global_gain_raw = 50; // +5.0 dB
        let mut gained = Engine::new(Arc::clone(&piano), 35_002.0);
        assert_eq!(gained.library_gain_db(), 5.0);
        // Compare with an independent instrument containing identical PCM and
        // the same MIDI notes, but zero header gain.
        let mut dry = Engine::new(synthetic_instrument(), 35_002.0);
        gained.note_on(60, 127);
        dry.note_on(60, 127);
        for _ in 0..1_000 {
            let a = gained.render_frame();
            let b = dry.render_frame();
            let multiplier = 10.0_f32.powf(5.0 / 20.0);
            assert!((a[0] - b[0] * multiplier).abs() < 2e-6);
            assert!((a[1] - b[1] * multiplier).abs() < 2e-6);
        }
        let mut raw = Engine::new(piano, 35_002.0);
        raw.audition_raw_pcm = true;
        raw.note_on(60, 127);
        assert_eq!(raw.render_frame(), [10_000.0 / 32768.0, 8_000.0 / 32768.0]);

        // The user can instantly compare the former plugin sound level.
        gained.set_library_gain_enabled(false);
        gained.all_notes_off();
        dry.all_notes_off();
        gained.note_on(60, 127);
        dry.note_on(60, 127);
        assert_eq!(gained.render_frame(), dry.render_frame());
    }

    #[test]
    fn dynamic_compression_lifts_soft_notes_without_changing_sample_layer() {
        let piano = synthetic_instrument();
        let mut dry = Engine::new(Arc::clone(&piano), 48_000.0);
        let mut lifted = Engine::new(piano, 48_000.0);
        assert_eq!(lifted.dynamic_compression(), 0);
        assert_eq!(lifted.note_gain(64), 64.0 / 127.0);
        let before = lifted.note_gain(64);
        let levels = (1..=3).map(|level| {
            lifted.set_dynamic_compression(level);
            lifted.note_gain(64)
        });
        let levels: Vec<f32> = levels.collect();
        assert!(levels[0] > before);
        assert!(levels.windows(2).all(|pair| pair[0] < pair[1]));
        assert!((lifted.note_gain(127) - 1.0).abs() < 1e-6);

        // Gain must NEVER go backwards as a keyboard player strikes harder.
        // More aggressive curves can exceed unity just below velocity 127.
        for level in 0..=3 {
            lifted.set_dynamic_compression(level);
            let values = (1..=127).map(|v| lifted.note_gain(v)).collect::<Vec<_>>();
            assert!(values.iter().all(|&v| v > 0.0 && v <= 1.000001));
            assert!(
                values.windows(2).all(|pair| pair[1] >= pair[0]),
                "dynamic level {level}"
            );
        }
        lifted.set_dynamic_compression(3);
        dry.note_on(60, 64);
        lifted.note_on(60, 64);
        assert_eq!(dry.voices[0].sample_index, lifted.voices[0].sample_index);
        let ratio = lifted.voices[0].velocity_gain / dry.voices[0].velocity_gain;
        assert!(ratio > 1.3);
        for _ in 0..1_000 {
            let d = dry.render_frame();
            let a = lifted.render_frame();
            assert!((a[0] - d[0] * ratio).abs() < 2e-6);
        }
    }

    #[test]
    fn nord_layers_use_stored_coordinate_not_uniform_index_spacing() {
        let mut piano = synthetic_instrument();
        let instrument = Arc::get_mut(&mut piano).unwrap();
        let source = instrument.samples[0].pcm.clone();
        let indices = [0, 15, 90, 134].map(|layer| {
            let index = instrument.samples.len();
            instrument.samples.push(Sample {
                root: 60,
                layer,
                bank: Bank::Attack,
                trim_raw: 0,
                decay_raw: 0,
                onset_rms: 0.275,
                pcm: source.clone(),
            });
            index
        });
        instrument.lookup[60][Bank::Attack as usize] = indices.to_vec();
        assert_eq!(
            instrument.choose(60, 127, Bank::Attack, VelocityMode::Distributed),
            Some(indices[0])
        );
        assert_eq!(
            instrument.choose(60, 64, Bank::Attack, VelocityMode::Distributed),
            Some(indices[2])
        );
        assert_eq!(
            instrument.choose(60, 1, Bank::Attack, VelocityMode::Distributed),
            Some(indices[3])
        );
    }

    #[test]
    fn dry_note_ends_at_real_source_length_without_invented_loop() {
        let mut piano = synthetic_instrument();
        let original = Arc::get_mut(&mut piano).unwrap();
        // Three seconds recorded is intentionally shorter than the 9s key
        // hold. Strict dry mode does not synthesize an extra sustain loop.
        for sample in &mut original.samples {
            for lane in &mut sample.pcm {
                *lane = vec![8_000; 35_002 * 3];
            }
        }
        let mut engine = Engine::new(piano, 35_002.0);
        engine.note_on(60, 100);
        let mut final_second_energy = 0.0;
        for frame in 0..(35_002 * 9) {
            let sample = engine.render_frame()[0];
            if frame >= 35_002 * 8 {
                final_second_energy += sample.abs();
            }
        }
        assert_eq!(final_second_energy, 0.0, "dry mode must stop at source end");
        assert_eq!(engine.active_voices(), 0);
        engine.note_off(60);
        assert_eq!(
            engine.active_voices(),
            0,
            "source ended and note-off must not invent a new voice"
        );
    }

    #[test]
    fn optional_sustain_matches_stereo_phase_extends_tail_and_damps_at_note_off() {
        let mut piano = synthetic_instrument();
        let instrument = Arc::get_mut(&mut piano).unwrap();
        let rate = 35_002.0;
        let frequency = 440.0 * 2.0_f64.powf((60.0 - 69.0) / 12.0);
        let frames = 35_002 * 3;
        for &bank in &[Bank::Attack, Bank::Resonance] {
            let sample = &mut instrument.samples[bank as usize];
            sample.pcm = (0..2)
                .map(|channel| {
                    (0..frames)
                        .map(|i| {
                            let t = i as f64 / rate;
                            let a = std::f64::consts::TAU * frequency * t;
                            let decay = (-0.31 * t).exp();
                            let offset = if channel == 0 { 0.0 } else { 0.15 };
                            (decay
                                * (11_000.0 * (a + offset).sin()
                                    + 2_100.0 * (2.0 * a + 0.4 + offset).sin()))
                                as i16
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            instrument.sustain_loops[bank as usize] = SustainLoop::analyze(sample, 35_002, false);
            let plan = instrument.sustain_loops[bank as usize].expect("sine tail should loop");
            assert!(plan.quality > 0.62);
            assert!(plan.start > rate as usize);
            assert!(plan.end < sample.frames());
            assert!(plan.next_gain < 1.0);
        }
        assert!(instrument.sustain_loops[Bank::Release as usize].is_none());
        let mut dry = Engine::new(Arc::clone(&piano), rate);
        let mut extended = Engine::new(piano, rate);
        assert!(!dry.long_sustain_enabled());
        extended.set_long_sustain(true);
        assert!(extended.long_sustain_enabled());
        dry.note_on(60, 110);
        extended.note_on(60, 110);
        let mut original_tail = 0.0_f64;
        let mut extended_tail = 0.0_f64;
        let mut prev = 0.0_f32;
        let mut greatest_change = 0.0_f32;
        for frame in 0..(35_002 * 5) {
            let d = dry.render_frame();
            let e = extended.render_frame();
            assert!(e.iter().all(|v| v.is_finite()));
            if frame < 35_002 {
                // Before the loop both modes reproduce precisely the same
                // original stereo PCM, phase and dynamics.
                assert_eq!(d, e);
            }
            if frame >= 35_002 * 4 {
                original_tail += f64::from(d[0].abs());
                extended_tail += f64::from(e[0].abs());
                greatest_change = greatest_change.max((e[0] - prev).abs());
            }
            prev = e[0];
        }
        assert_eq!(original_tail, 0.0);
        assert!(extended_tail > 1.0, "sustain continuation disappeared");
        assert!(
            greatest_change < 0.09,
            "loop seam or synthesis click: {greatest_change}"
        );
        extended.note_off(60);
        for _ in 0..12_000 {
            extended.render_frame();
        }
        assert_eq!(extended.active_voices(), 0);
    }

    #[test]
    fn sustained_voice_does_not_drone_indefinitely_and_releases_at_aged_level() {
        let mut piano = synthetic_instrument();
        let instrument = Arc::get_mut(&mut piano).unwrap();
        let rate = 35_002.0;
        let frames = (rate * 3.0) as usize;
        let sample = &mut instrument.samples[0];
        sample.pcm = vec![
            (0..frames)
                .map(|i| {
                    (9_000.0
                        * (std::f64::consts::TAU * 261.625565 * i as f64 / rate).sin()
                        * (-0.12 * i as f64 / rate).exp()) as i16
                })
                .collect::<Vec<_>>();
            2
        ];
        instrument.sustain_loops[0] =
            SustainLoop::analyze(&instrument.samples[0], rate as u32, true);
        assert!(instrument.sustain_loops[0].is_some());
        let mut engine = Engine::new(piano, rate);
        engine.set_long_sustain(true);
        engine.note_on(60, 100);
        for _ in 0..(35_002 * 12) {
            engine.render_frame();
        }
        let parent = engine.voices[0];
        assert!(parent.extension_frames > 35_002 * 7);
        assert!(parent.extension_gain < 1.0);
        engine.note_off(60);
        let mechanical_release = engine
            .voices
            .iter()
            .find(|voice| voice.is_release_sample)
            .unwrap();
        assert!(
            mechanical_release.velocity_gain < parent.velocity_gain * 0.035,
            "release must follow the dynamically decaying source rather than jumping"
        );

        let mut engine = Engine::from_bank(Arc::clone(&engine.bank), rate);
        engine.set_long_sustain(true);
        engine.note_on(60, 100);
        for _ in 0..(35_002 * 25) {
            engine.render_frame();
        }
        assert_eq!(engine.active_voices(), 0, "no infinite tail/voice leak");
    }

    #[test]
    fn release_gain_is_low_and_depends_on_original_velocity() {
        let piano = synthetic_instrument();
        let mut fresh = Engine::new(Arc::clone(&piano), 35_002.0);
        fresh.note_on(60, 100);
        fresh.note_off(60);
        let fresh_keyoff = fresh
            .voices
            .iter()
            .find(|v| v.is_release_sample)
            .unwrap()
            .velocity_gain;
        let mut soft = Engine::new(Arc::clone(&piano), 35_002.0);
        soft.note_on(60, 16);
        soft.note_off(60);
        let soft_keyoff = soft
            .voices
            .iter()
            .find(|v| v.is_release_sample)
            .unwrap()
            .velocity_gain;

        let mut sustained = Engine::new(piano, 35_002.0);
        sustained.sustain(true);
        sustained.note_on(60, 100);
        sustained.note_off(60);
        assert_eq!(sustained.active_voices(), 1);
        sustained.sustain(false);
        let old_keyoff = sustained
            .voices
            .iter()
            .find(|v| v.is_release_sample)
            .unwrap()
            .velocity_gain;
        assert!(fresh_keyoff < 0.20 && fresh_keyoff > 0.06);
        assert!(
            soft_keyoff < fresh_keyoff * 0.20,
            "soft {soft_keyoff}, fresh {fresh_keyoff}"
        );
        assert!(
            (old_keyoff - fresh_keyoff).abs() < 1e-6,
            "same elapsed time and velocity should have matching gain"
        );
    }

    #[test]
    fn raw_pcm_diagnostic_still_preserves_unmodified_source_samples() {
        let piano = synthetic_instrument();
        let mut engine = Engine::new(piano, 35_002.0);
        engine.audition_raw_pcm = true;
        assert_eq!(
            engine.output_gain, 1.0,
            "dry output must be unity by default"
        );
        engine.note_on(60, 127);
        let first = engine.render_frame();
        assert_eq!(first, [10_000.0 / 32768.0, 8_000.0 / 32768.0]);
        engine.note_off(60);
        assert_eq!(
            engine.active_voices(),
            2,
            "old note declicks before being retired"
        );
        engine.all_notes_off();
        engine.spawn(60, 127, SampleRole::Release, true, 1.0);
        assert_eq!(
            engine.render_frame(),
            first,
            "diagnostic audition is raw release PCM"
        );
    }

    #[test]
    fn note_on_note_off_and_retrigger_have_no_full_scale_steps() {
        let mut engine = Engine::new(synthetic_instrument(), 35_002.0);
        engine.note_on(60, 127);
        let start = engine.render_frame()[0];
        assert!(
            start.abs() < 0.02,
            "nonzero sample started abruptly: {start}"
        );
        for _ in 0..500 {
            engine.render_frame();
        }
        let before = engine.render_frame()[0];
        engine.note_off(60);
        let after = engine.render_frame()[0];
        assert!(
            (after - before).abs() < 0.03,
            "click on key release: {before} -> {after}"
        );
        assert_eq!(
            engine.voices.iter().filter(|v| v.is_release_sample).count(),
            1
        );
        engine.note_off(60);
        assert_eq!(
            engine.voices.iter().filter(|v| v.is_release_sample).count(),
            1,
            "duplicate NoteOff caused overlapping release transients"
        );
        for _ in 0..1200 {
            engine.render_frame();
        }
        engine.note_on(60, 90);
        for _ in 0..500 {
            engine.render_frame();
        }
        let before = engine.render_frame()[0];
        engine.note_on(60, 100);
        let after = engine.render_frame()[0];
        assert!(
            (after - before).abs() < 0.03,
            "click on repeated key: {before} -> {after}"
        );
    }

    #[test]
    fn sample_end_fades_before_source_pcm_exhaustion() {
        let mut engine = Engine::new(synthetic_instrument(), 35_002.0);
        engine.note_on(60, 127);
        let mut last = 0.0f32;
        let mut biggest_end_step = 0.0f32;
        for frame in 0..8001 {
            let current = engine.render_frame()[0];
            if frame > 7500 {
                biggest_end_step = biggest_end_step.max((current - last).abs());
            }
            last = current;
        }
        assert!(
            biggest_end_step < 0.005,
            "PCM end discontinuity: {biggest_end_step}"
        );
        assert_eq!(engine.active_voices(), 0);
    }

    #[test]
    fn choke_fades_key_without_creating_a_release_sample() {
        let mut engine = Engine::new(synthetic_instrument(), 48_000.0);
        engine.note_on(60, 94);
        for _ in 0..400 {
            engine.render_frame();
        }
        engine.choke_note(60);
        assert!(engine.voices.iter().all(|v| !v.is_release_sample));
        for _ in 0..600 {
            engine.render_frame();
        }
        assert_eq!(engine.active_voices(), 0);
    }

    #[test]
    fn retrigger_overload_never_reallocates_realtime_voice_pool() {
        let mut engine = Engine::new(synthetic_instrument(), 48_000.0);
        let capacity = engine.voices.capacity();
        assert_eq!(capacity, VOICE_POOL_CAPACITY);
        for velocity in 0..700 {
            engine.note_on(60, (velocity % 126 + 1) as u8);
            assert_eq!(engine.voices.capacity(), capacity);
            assert!(engine.active_voices() <= VOICE_POOL_CAPACITY);
        }
        for _ in 0..2500 {
            assert!(engine.render_frame().into_iter().all(f32::is_finite));
        }
        assert!(engine.active_voices() <= MAX_NORMAL_VOICES);
    }

    #[test]
    fn release_is_quieter_after_long_pedal_hold() {
        let mut engine = Engine::new(synthetic_instrument(), 35_002.0);
        engine.sustain(true);
        engine.note_on(60, 96);
        engine.note_off(60);
        engine.voices[0].elapsed_frames = 35_002 * 5;
        engine.sustain(false);
        let old = engine
            .voices
            .iter()
            .find(|v| v.is_release_sample)
            .unwrap()
            .velocity_gain;
        let fresh = (96.0 / 127.0) * 0.16;
        assert!(
            old < fresh * 0.46,
            "old key release still loud: {old} / {fresh}"
        );
    }

    #[test]
    fn preserved_pcm_and_full_velocity_layers_on_real_nord_file_when_requested() {
        let Ok(path) = std::env::var("NORD_TEST_NPNO") else {
            return;
        };
        let instrument = Instrument::load(Path::new(&path)).expect("input should decode fully");
        // Nord XL and Lrg libraries intentionally differ in count; the Black
        // Upright Lrg has 561 recordings and is still a complete instrument.
        assert!(instrument.samples.len() > 500);
        assert_eq!(instrument.sample_rate, 35_002);
        assert!(instrument.layers(60, Bank::Attack).len() >= 6);
        // Especially important: layers above 30 are real in these 0x464 samples.
        assert!(instrument.layers(60, Bank::Attack).iter().any(|&l| l > 30));
        let mut engine = Engine::new(Arc::new(instrument), 48_000.0);
        engine.note_on(60, 95);
        let mut level = 0.0f32;
        for _ in 0..48_000 {
            let frame = engine.render_frame();
            level += frame[0].abs() + frame[1].abs();
        }
        assert!(level > 1.0, "rendered silence");
        engine.note_off(60);
        assert!(engine.active_voices() >= 1);
        engine.all_notes_off();
        assert_eq!(engine.active_voices(), 0);
    }

    #[test]
    fn mono_electric_piano_imports_as_identical_stereo_without_resonance_bank() {
        let Ok(path) = std::env::var("NORD_TEST_MONO_NPNO") else {
            return;
        };
        let mut source = File::open(&path).expect("open mono NPNO");
        let piano = Piano::read_from(&mut source).expect("valid NPNO checksum");
        assert_eq!(piano.library().expect("library").channels(), 1);

        let instrument = Instrument::load(Path::new(&path)).expect("decode mono NPNO");
        assert!(instrument.samples.len() >= 200);
        assert_eq!(instrument.sample_rate, npno::codec::RATE);
        assert!(!instrument.layers(60, Bank::Attack).is_empty());
        assert!(!instrument.layers(60, Bank::Release).is_empty());
        assert!(instrument.layers(60, Bank::Resonance).is_empty());
        for sample in &instrument.samples {
            assert_eq!(sample.pcm.len(), 2);
            assert_eq!(sample.pcm[0], sample.pcm[1]);
            assert!(sample.onset_rms.is_finite());
        }
        let instrument = Arc::new(instrument);
        let mut engine = Engine::new(Arc::clone(&instrument), 35_002.0);
        engine.note_on(60, 96);
        let mut heard = false;
        for _ in 0..2_000 {
            let [left, right] = engine.render_frame();
            assert!(left.is_finite() && right.is_finite());
            assert_eq!(left, right, "mono signal cannot gain invented stereo width");
            heard |= left != 0.0;
        }
        assert!(heard, "mono EP attack rendered silence");
        engine.sustain(true);
        engine.note_on(60, 96); // no resonance bank: fall back to attack
        assert_eq!(
            instrument.samples[engine.voices.last().unwrap().sample_index].bank,
            Bank::Attack
        );
        engine.note_off(60);
        engine.sustain(false);
        assert!(engine.voices.iter().any(|voice| voice.is_release_sample));
    }
}

//! Format-agnostic sample bank abstraction for [`crate::Engine`].
//!
//! Any piano or keyboard sample format (`.npno`, SoundFont 2 `.sf2`, SFZ `.sfz`,
//! or synthetic in-memory test banks) can implement [`SampleBank`]. All I/O,
//! parsing, decompression, and spectral/loop analysis must happen during bank
//! construction; every trait method invoked during playback is designed to be
//! lock-free, bounded-time, and zero-allocation on the real-time audio thread.

use crate::sustain::SustainLoop;
use crate::{AcousticSoftAudit, EngineResult, Instrument, VelocityMode, sf2, sfz};
use nord_format::formats::npno::Bank as NpnoBank;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

/// Maximum simultaneous sample layers spawned by a single MIDI strike.
/// Stored on the stack inside [`crate::Engine`] so multi-region SF2/SFZ
/// strikes never allocate on the audio thread.
pub const MAX_STRIKE_VOICES: usize = 16;

/// Source format identifier for a loaded [`SampleBank`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BankFormat {
    Npno,
    Sf2,
    Sfz,
    Synthetic,
}

impl BankFormat {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Npno => "NPNO",
            Self::Sf2 => "SF2",
            Self::Sfz => "SFZ",
            Self::Synthetic => "SYNTH",
        }
    }
}

impl fmt::Display for BankFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag())
    }
}

/// Logical sample role corresponding to attack, pedal-down resonance, or
/// mechanical key-release recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum SampleRole {
    Attack = 0,
    Resonance = 1,
    Release = 2,
}

impl From<NpnoBank> for SampleRole {
    #[inline]
    fn from(bank: NpnoBank) -> Self {
        match bank {
            NpnoBank::Attack => Self::Attack,
            NpnoBank::Resonance => Self::Resonance,
            NpnoBank::Release => Self::Release,
        }
    }
}

impl From<SampleRole> for NpnoBank {
    #[inline]
    fn from(role: SampleRole) -> Self {
        match role {
            SampleRole::Attack => Self::Attack,
            SampleRole::Resonance => Self::Resonance,
            SampleRole::Release => Self::Release,
        }
    }
}

/// Borrowed stereo 16-bit PCM view for zero-allocation real-time playback.
#[derive(Debug, Clone, Copy)]
pub struct StereoPcm<'a> {
    pub left: &'a [i16],
    pub right: &'a [i16],
}

impl StereoPcm<'_> {
    #[inline]
    pub fn frames(&self) -> usize {
        self.left.len().min(self.right.len())
    }
}

/// Pure `Copy` per-sample playback metadata queried during voice spawning.
#[derive(Debug, Clone, Copy)]
pub struct SampleMetadata {
    /// Original recorded MIDI root note (`0..=127`).
    pub root: u8,
    /// Native sample rate of this recording in Hz.
    pub sample_rate: u32,
    /// Fine tuning correction in cents added to `(key - root) * 100.0`.
    pub tune_cents: f64,
    /// Linear per-region gain multiplier (`1.0` = unity).
    pub gain: f32,
    /// Per-channel stereo pan scalars (`[1.0, 1.0]` = centered unity).
    pub pan: [f32; 2],
    /// Measured RMS of the first 180 ms (precomputed offline during load).
    pub onset_rms: f32,
    /// Optional native loop points `(start_frame, end_frame)` (e.g., SF2/SFZ loops).
    /// When `Some`, the voice loops natively while held even when Long Sustain is off.
    pub native_loop: Option<(usize, usize)>,
    /// Optional exponential decay rate in dB/sec applied while holding a natively
    /// looped sample (derived from SF2 `decayVolEnv`/`sustainVolEnv` or SFZ `ampeg_decay`).
    /// Zero preserves natural recorded PCM decay.
    pub decay_db_per_sec: f32,
    /// Optional explicit release fade time in seconds (e.g., SF2 `releaseVolEnv` /
    /// SFZ `ampeg_release`). `None` uses the engine's acoustic damper curve.
    pub release_seconds: Option<f32>,
}

/// One sample chosen by [`SampleBank::select_voices`] for a note-on or release.
#[derive(Debug, Clone, Copy, Default)]
pub struct VoiceSelection {
    pub sample_index: usize,
    /// Optional acoustic Soft residual high-shelf cut in dB (`0.0` = bypassed).
    pub soft_shelf_db: f32,
}

/// Summary metadata describing a loaded sample bank.
#[derive(Debug, Clone)]
pub struct BankInfo {
    pub name: String,
    pub variant: String,
    pub format: BankFormat,
    pub sample_rate: u32,
    pub sample_count: usize,
    pub damper_top: u8,
    pub global_gain_db: f32,
    pub has_acoustic_resonance: bool,
}

/// Real-time-safe sample source interface consumed by [`crate::Engine`].
///
/// Implementations perform all disk I/O, parsing, decoding, and analysis off
/// the audio thread. Every method here may be called inside the real-time
/// audio callback and must be lock-free, bounded-time, and allocation-free.
pub trait SampleBank: Send + Sync {
    /// Human-readable bank / instrument name.
    fn name(&self) -> &str;

    /// Variant or preset descriptor (e.g., `"XL 6.2"`, `"Preset 0:0"`).
    fn variant(&self) -> &str;

    /// Format family of this sample bank.
    fn format(&self) -> BankFormat;

    /// Nominal sample rate in Hz.
    fn sample_rate(&self) -> u32;

    /// Highest MIDI key affected by the damper pedal (piano treble keys above
    /// this ring freely; `127` damps all keys).
    fn damper_top(&self) -> u8;

    /// Library-level playback gain in dB applied ahead of user Master Gain.
    fn global_gain_db(&self) -> f32;

    /// Whether the bank contains a dedicated pedal-down acoustic resonance bank.
    fn has_acoustic_resonance(&self) -> bool;

    /// Whether multi-layer sample-based Soft timbre mode is supported.
    fn supports_sample_soft(&self) -> bool {
        self.has_acoustic_resonance()
    }

    /// Total number of addressable samples.
    fn sample_count(&self) -> usize;

    /// Returns `true` if at least one sample is mapped to `(key, role)`.
    fn has_role(&self, key: u8, role: SampleRole) -> bool;

    /// Populate `out` with up to `out.len()` sample selections for a MIDI event
    /// and return the count written. Must never allocate or lock.
    fn select_voices(
        &self,
        key: u8,
        velocity: u8,
        role: SampleRole,
        mode: VelocityMode,
        acoustic_soft: bool,
        out: &mut [VoiceSelection],
    ) -> usize;

    /// Borrow stereo 16-bit PCM slices for `sample_index` without allocating.
    fn sample_pcm(&self, sample_index: usize) -> Option<StereoPcm<'_>>;

    /// Query `Copy` playback metadata for `sample_index` when played at MIDI `key`.
    fn sample_metadata(&self, sample_index: usize, key: u8) -> Option<SampleMetadata>;

    /// Optional pre-analyzed sustain loop for `Long Sustain` mode.
    fn sustain_loop(&self, sample_index: usize) -> Option<SustainLoop>;

    /// Number of samples that have a valid pre-analyzed sustain loop.
    fn analyzed_sustain_loop_count(&self) -> usize {
        (0..self.sample_count())
            .filter(|&index| self.sustain_loop(index).is_some())
            .count()
    }

    /// Offline diagnostic preview for acoustic Soft layer selection.
    fn preview_acoustic_soft(
        &self,
        _key: u8,
        _velocity: u8,
        _mode: VelocityMode,
    ) -> Option<AcousticSoftAudit> {
        None
    }

    /// Build an owned summary snapshot (intended for UI / diagnostics, not RT).
    fn info(&self) -> BankInfo {
        BankInfo {
            name: self.name().to_owned(),
            variant: self.variant().to_owned(),
            format: self.format(),
            sample_rate: self.sample_rate(),
            sample_count: self.sample_count(),
            damper_top: self.damper_top(),
            global_gain_db: self.global_gain_db(),
            has_acoustic_resonance: self.has_acoustic_resonance(),
        }
    }
}

/// Automatically detect and load a sample bank from `.npno`, `.sf2`, or `.sfz`.
pub fn load_bank(path: &Path) -> EngineResult<Arc<dyn SampleBank>> {
    load_bank_with_sf2_preset(path, None)
}

/// Load a sample bank from `.npno`, `.sf2`, or `.sfz`, optionally choosing an
/// explicit `(bank, program)` preset when loading a SoundFont 2 (`.sf2`) file.
pub fn load_bank_with_sf2_preset(
    path: &Path,
    sf2_preset: Option<(u16, u16)>,
) -> EngineResult<Arc<dyn SampleBank>> {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("sf2") => {
            let bank = match sf2_preset {
                Some((bank_num, program)) => sf2::Sf2Bank::load_preset(path, bank_num, program)?,
                None => sf2::Sf2Bank::load(path)?,
            };
            Ok(Arc::new(bank))
        }
        Some("sfz") => Ok(Arc::new(sfz::SfzBank::load(path)?)),
        Some("npno") => Ok(Arc::new(Instrument::load(path)?)),
        other => Err(format!(
            "Unsupported sample bank format {:?} for {} (supported: .sf2, .sfz, .npno)",
            other.unwrap_or(""),
            path.display()
        )
        .into()),
    }
}

/// Offline RMS of the first 180 ms of a stereo 16-bit PCM recording.
pub(crate) fn measure_onset_rms_slices(left: &[i16], right: &[i16], rate: u32) -> f32 {
    let frames = left
        .len()
        .min(right.len())
        .min((f64::from(rate) * 0.18) as usize);
    if frames == 0 {
        return 0.0;
    }
    let mut energy = 0.0_f64;
    for index in 0..frames {
        let l = f64::from(left[index]) / 32768.0;
        let r = f64::from(right[index]) / 32768.0;
        energy += l * l + r * r;
    }
    (energy / (2 * frames) as f64).sqrt() as f32
}

/// Offline 4096-point Hann FFT treble/body energy ratio of a recorded attack.
/// Never called on the real-time audio thread.
pub(crate) fn measure_onset_treble_ratio_slices(left: &[i16], right: &[i16], rate: u32) -> f32 {
    const N: usize = 4096;
    let frames = left.len().min(right.len());
    if frames < N + 250 {
        return 0.0;
    }
    let mut treble = 0.0;
    let mut body = 0.0;
    let mut spectrum = vec![[0.0_f64; 2]; N];
    for channel in [left, right] {
        for (index, complex) in spectrum.iter_mut().enumerate() {
            let window =
                0.5 - 0.5 * (std::f64::consts::TAU * index as f64 / (N - 1) as f64).cos();
            *complex = [f64::from(channel[index + 250]) * window, 0.0];
        }
        let mut reversed = 0;
        for i in 1..N {
            let mut bit = N >> 1;
            while reversed & bit != 0 {
                reversed ^= bit;
                bit >>= 1;
            }
            reversed ^= bit;
            if i < reversed {
                spectrum.swap(i, reversed);
            }
        }
        let mut length = 2;
        while length <= N {
            let (sin, cos) = (-std::f64::consts::TAU / length as f64).sin_cos();
            for start in (0..N).step_by(length) {
                let (mut re, mut im) = (1.0, 0.0);
                for offset in 0..length / 2 {
                    let j = start + offset;
                    let k = j + length / 2;
                    let transformed = [
                        spectrum[k][0] * re - spectrum[k][1] * im,
                        spectrum[k][0] * im + spectrum[k][1] * re,
                    ];
                    let original = spectrum[j];
                    spectrum[j] = [original[0] + transformed[0], original[1] + transformed[1]];
                    spectrum[k] = [original[0] - transformed[0], original[1] - transformed[1]];
                    (re, im) = (re * cos - im * sin, re * sin + im * cos);
                }
            }
            length *= 2;
        }
        for (bin, complex) in spectrum.iter().enumerate().take(N / 2).skip(1) {
            let frequency = bin as f64 * rate as f64 / N as f64;
            let power = complex[0] * complex[0] + complex[1] * complex[1];
            if frequency > 2_500.0 {
                treble += power;
            } else if frequency >= 80.0 {
                body += power;
            }
        }
    }
    (treble / body.max(1e-10)) as f32
}

//! Pure-Rust SFZ (`.sfz`) loader implementing [`crate::SampleBank`].
//!
//! Supports open-source multi-sampled piano SFZ libraries (such as Salamander
//! Grand Piano, Iowa Piano, FreePats pianos, and SF2-converted SFZs):
//! `<control>` (`default_path`, `note_offset`), `<global>`, `<master>`,
//! `<group>`, `<region>`, `#define`, safe relative `#include`, spaces in sample
//! filenames, MIDI note names (`c4`, `F#3`, `eb2`, `A0`), velocity layers,
//! tuning, panning, volume, loops, `ampeg_release`, and `trigger=release`
//! mechanical key-off recordings.
//!
//! All file I/O, WAV decoding (`hound`), spectral analysis, and sustain-loop
//! analysis run off-thread during [`SfzBank::load`]. Real-time playback via
//! [`SampleBank`] is lock-free and allocation-free.

use crate::bank::{
    BankFormat, SampleBank, SampleMetadata, SampleRole, StereoPcm, VoiceSelection,
    measure_onset_rms_slices, measure_onset_treble_ratio_slices,
};
use crate::sustain::SustainLoop;
use crate::{EngineResult, SOFT_MAX_SHELF_DB, SOFT_TARGET_CUT_DB, VelocityMode};
use std::array;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_TOTAL_INCLUDES: usize = 256;
const MAX_DEFINES: usize = 512;
const MAX_DEFINE_VALUE_BYTES: usize = 1_024;
const MAX_EXPANDED_LINE_BYTES: usize = 16_384;
const MAX_TOTAL_PARSED_BYTES: usize = 8 * 1024 * 1024;
const MAX_SUBSTITUTION_PASSES: usize = 8;
const MAX_SUBSTITUTIONS_PER_FILE: usize = 100_000;

#[derive(Debug)]
struct SfzRegionData {
    role: SampleRole,
    key_low: u8,
    key_high: u8,
    vel_low: u8,
    vel_high: u8,
    root: u8,
    sample_rate: u32,
    tune_cents: f64,
    gain: f32,
    pan: [f32; 2],
    onset_rms: f32,
    treble_ratio: f32,
    native_loop: Option<(usize, usize)>,
    decay_db_per_sec: f32,
    release_seconds: Option<f32>,
    sustain_loop: Option<SustainLoop>,
    soft_partner: Option<(usize, f32)>,
    left: Arc<[i16]>,
    right: Arc<[i16]>,
}

/// Loaded SFZ sample bank ready for zero-allocation real-time playback.
#[derive(Debug)]
pub struct SfzBank {
    name: String,
    variant: String,
    sample_rate: u32,
    regions: Vec<SfzRegionData>,
    /// Per-key, per-role (`Attack`, `Resonance`, `Release`) region index tables.
    lookup: [[Vec<usize>; 3]; 128],
    multi_velocity: bool,
}

impl SfzBank {
    /// Load an `.sfz` instrument and all referenced `.wav` audio files from disk.
    pub fn load(path: &Path) -> EngineResult<Self> {
        let base_dir = path
            .parent()
            .ok_or_else(|| format!("SFZ path has no parent directory: {}", path.display()))?;
        let base_dir = if base_dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            base_dir
        };
        let script = read_bounded_utf8(path, MAX_TOTAL_PARSED_BYTES)?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("SFZ Instrument");
        Self::load_from_str(&script, base_dir, name)
    }

    /// Load an SFZ script string resolving sample files relative to `base_dir`.
    pub fn load_from_str(script: &str, base_dir: &Path, name: &str) -> EngineResult<Self> {
        let canonical_base = std::fs::canonicalize(base_dir).map_err(|err| {
            format!(
                "SFZ base directory cannot be resolved {}: {err}",
                base_dir.display()
            )
        })?;
        let mut ctx = PreprocessContext::default();
        let expanded = preprocess_sfz(script, &canonical_base, &canonical_base, &mut ctx, 0)?;
        let parsed = parse_sfz_regions(&expanded)?;
        if parsed.is_empty() {
            return Err("SFZ file defines no playable <region> entries".into());
        }

        let mut wav_cache: HashMap<PathBuf, DecodedWav> = HashMap::new();
        let mut regions = Vec::with_capacity(parsed.len());

        for (idx, raw) in parsed.into_iter().enumerate() {
            let Some(sample_rel) = raw.sample else {
                continue;
            };
            if raw.key_low > raw.key_high {
                return Err(format!("SFZ region {idx} has reversed key bounds").into());
            }
            if raw.vel_low > raw.vel_high {
                return Err(format!("SFZ region {idx} has reversed velocity bounds").into());
            }
            let joined_rel = if raw.default_path.is_empty() {
                sample_rel.clone()
            } else {
                format!("{}{}", raw.default_path, sample_rel)
            };
            let safe_rel = validate_relative_path(&joined_rel)?;
            let ext = safe_rel
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            if ext.as_deref() != Some("wav") {
                return Err(format!(
                    "SFZ region {idx} uses unsupported audio format '{}' (only PCM/float .wav is supported natively; convert compressed samples to WAV or use an .sf2 bank)",
                    safe_rel.display()
                )
                .into());
            }
            let full_path = resolve_contained_path(&canonical_base, &canonical_base, &joined_rel)?;
            let decoded = if let Some(cached) = wav_cache.get(&full_path) {
                cached.clone()
            } else {
                let loaded = read_wav_stereo_i16(&full_path)?;
                wav_cache.insert(full_path, loaded.clone());
                loaded
            };
            let (left_full, right_full, sample_rate, source_is_mono) = (
                decoded.left,
                decoded.right,
                decoded.sample_rate,
                decoded.source_is_mono,
            );

            let total_frames = left_full.len().min(right_full.len());
            let slice_start = raw.offset.unwrap_or(0).min(total_frames);
            let slice_end = raw
                .end
                .map_or(total_frames, |end| (end + 1).min(total_frames));
            if slice_end <= slice_start + 1 {
                continue;
            }
            let (left, right) = if slice_start == 0 && slice_end == total_frames {
                (left_full, right_full)
            } else if source_is_mono {
                let cropped: Arc<[i16]> = Arc::from(&left_full[slice_start..slice_end]);
                (Arc::clone(&cropped), cropped)
            } else {
                (
                    Arc::from(&left_full[slice_start..slice_end]),
                    Arc::from(&right_full[slice_start..slice_end]),
                )
            };
            let frames = left.len().min(right.len());

            let native_loop = if raw.loop_enabled {
                let ls = raw
                    .loop_start
                    .unwrap_or(0)
                    .saturating_sub(slice_start);
                let le = raw
                    .loop_end
                    .map_or(frames, |e| (e + 1).saturating_sub(slice_start))
                    .min(frames);
                if ls + 32 < le { Some((ls, le)) } else { None }
            } else {
                None
            };

            let pan_norm = (raw.pan / 100.0).clamp(-1.0, 1.0);
            let pan = [1.0 - pan_norm.max(0.0), 1.0 + pan_norm.min(0.0)];
            let gain = 10.0_f32.powf(raw.volume_db.clamp(-120.0, 24.0) / 20.0);
            let tune_cents = f64::from(raw.transpose) * 100.0 + f64::from(raw.tune_cents);

            let decay_db_per_sec = if native_loop.is_some()
                && let Some(decay_s) = raw.ampeg_decay
                && decay_s > 0.05
                && raw.ampeg_sustain < 99.0
            {
                let drop_db = if raw.ampeg_sustain <= 0.1 {
                    60.0
                } else {
                    -20.0 * (raw.ampeg_sustain / 100.0).log10()
                };
                (drop_db / decay_s).clamp(0.0, 48.0)
            } else {
                0.0
            };

            let onset_rms = measure_onset_rms_slices(&left, &right, sample_rate);
            let treble_ratio = if raw.role == SampleRole::Release {
                0.0
            } else {
                measure_onset_treble_ratio_slices(&left, &right, sample_rate)
            };
            let sustain_loop = if raw.role == SampleRole::Attack && native_loop.is_none() {
                SustainLoop::analyze_slices(&left, &right, raw.root, sample_rate, source_is_mono)
            } else {
                None
            };

            regions.push(SfzRegionData {
                role: raw.role,
                key_low: raw.key_low,
                key_high: raw.key_high,
                vel_low: raw.vel_low,
                vel_high: raw.vel_high,
                root: raw.root,
                sample_rate,
                tune_cents,
                gain,
                pan,
                onset_rms,
                treble_ratio,
                native_loop,
                decay_db_per_sec,
                release_seconds: raw.ampeg_release,
                sustain_loop,
                soft_partner: None,
                left,
                right,
            });
        }

        if regions.is_empty() {
            return Err("SFZ file contained no valid audio regions".into());
        }

        let mut lookup: [[Vec<usize>; 3]; 128] =
            array::from_fn(|_| array::from_fn(|_| Vec::new()));
        for (idx, region) in regions.iter().enumerate() {
            for key in region.key_low..=region.key_high {
                lookup[usize::from(key)][region.role as usize].push(idx);
            }
        }

        let multi_velocity = precompute_sfz_soft_partners(&mut regions);
        let nominal_rate = regions.first().map_or(44_100, |r| r.sample_rate);
        let variant = format!("SFZ ({} regions)", regions.len());

        Ok(Self {
            name: name.to_owned(),
            variant,
            sample_rate: nominal_rate,
            regions,
            lookup,
            multi_velocity,
        })
    }
}

impl SampleBank for SfzBank {
    fn name(&self) -> &str {
        &self.name
    }

    fn variant(&self) -> &str {
        &self.variant
    }

    fn format(&self) -> BankFormat {
        BankFormat::Sfz
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn damper_top(&self) -> u8 {
        90
    }

    fn global_gain_db(&self) -> f32 {
        0.0
    }

    fn has_acoustic_resonance(&self) -> bool {
        false
    }

    fn supports_sample_soft(&self) -> bool {
        self.multi_velocity
    }

    fn sample_count(&self) -> usize {
        self.regions.len()
    }

    fn has_role(&self, key: u8, role: SampleRole) -> bool {
        if key > 127 {
            return false;
        }
        !self.lookup[usize::from(key)][role as usize].is_empty()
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
        if key > 127 || velocity == 0 || out.is_empty() {
            return 0;
        }
        let candidates = &self.lookup[usize::from(key)][role as usize];
        if candidates.is_empty() {
            return 0;
        }
        let effective_vel = match mode {
            VelocityMode::Distributed => velocity,
            VelocityMode::FixedLayer(layer) => 127_u8.saturating_sub(layer.min(126)),
        };
        let mut count = 0;
        for &region_idx in candidates {
            let region = &self.regions[region_idx];
            if effective_vel < region.vel_low || effective_vel > region.vel_high {
                continue;
            }
            if count >= out.len() {
                break;
            }
            let selection = if acoustic_soft
                && role == SampleRole::Attack
                && matches!(mode, VelocityMode::Distributed)
            {
                match region.soft_partner {
                    Some((partner_idx, shelf_db)) => VoiceSelection {
                        sample_index: partner_idx,
                        soft_shelf_db: shelf_db,
                    },
                    None => VoiceSelection {
                        sample_index: region_idx,
                        soft_shelf_db: if self.multi_velocity {
                            SOFT_MAX_SHELF_DB
                        } else {
                            0.0
                        },
                    },
                }
            } else {
                VoiceSelection {
                    sample_index: region_idx,
                    soft_shelf_db: 0.0,
                }
            };
            out[count] = selection;
            count += 1;
        }
        if count == 0
            && let Some(&nearest) = candidates.iter().min_by_key(|&&idx| {
                let r = &self.regions[idx];
                if effective_vel < r.vel_low {
                    r.vel_low - effective_vel
                } else {
                    effective_vel - r.vel_high
                }
            })
        {
            out[0] = VoiceSelection {
                sample_index: nearest,
                soft_shelf_db: 0.0,
            };
            count = 1;
        }
        count
    }

    fn sample_pcm(&self, sample_index: usize) -> Option<StereoPcm<'_>> {
        let region = self.regions.get(sample_index)?;
        Some(StereoPcm {
            left: &region.left,
            right: &region.right,
        })
    }

    fn sample_metadata(&self, sample_index: usize, _key: u8) -> Option<SampleMetadata> {
        let region = self.regions.get(sample_index)?;
        Some(SampleMetadata {
            root: region.root,
            sample_rate: region.sample_rate,
            tune_cents: region.tune_cents,
            gain: region.gain,
            pan: region.pan,
            onset_rms: region.onset_rms,
            native_loop: region.native_loop,
            decay_db_per_sec: region.decay_db_per_sec,
            release_seconds: region.release_seconds,
        })
    }

    fn sustain_loop(&self, sample_index: usize) -> Option<SustainLoop> {
        self.regions.get(sample_index)?.sustain_loop
    }
}

struct SfzSoftSnapshot {
    role: SampleRole,
    key_low: u8,
    key_high: u8,
    vel_low: u8,
    vel_high: u8,
    pan: [f32; 2],
    treble_ratio: f32,
    onset_rms: f32,
}

fn precompute_sfz_soft_partners(regions: &mut [SfzRegionData]) -> bool {
    let mut has_multi_vel = false;
    let snapshots: Vec<SfzSoftSnapshot> = regions
        .iter()
        .map(|r| SfzSoftSnapshot {
            role: r.role,
            key_low: r.key_low,
            key_high: r.key_high,
            vel_low: r.vel_low,
            vel_high: r.vel_high,
            pan: r.pan,
            treble_ratio: r.treble_ratio,
            onset_rms: r.onset_rms,
        })
        .collect();

    for (i, region) in regions.iter_mut().enumerate() {
        let cur = &snapshots[i];
        if cur.role != SampleRole::Attack {
            continue;
        }
        let mut softer: Vec<usize> = snapshots
            .iter()
            .enumerate()
            .filter(|&(j, other)| {
                j != i
                    && other.role == SampleRole::Attack
                    && other.key_low <= cur.key_high
                    && other.key_high >= cur.key_low
                    && other.vel_high < cur.vel_low
                    && (other.pan[0] - cur.pan[0]).abs() < 0.05
                    && (other.pan[1] - cur.pan[1]).abs() < 0.05
            })
            .map(|(j, _)| j)
            .collect();
        if !softer.is_empty() {
            has_multi_vel = true;
        }
        if cur.treble_ratio < 1e-8 || softer.is_empty() {
            continue;
        }
        softer.sort_by(|&a, &b| snapshots[b].vel_high.cmp(&snapshots[a].vel_high));
        let mut best_score = f32::INFINITY;
        let mut best_choice = None;
        for (offset, &cand) in softer.iter().take(2).enumerate() {
            let other = &snapshots[cand];
            if other.treble_ratio < 1e-8 || other.treble_ratio >= cur.treble_ratio {
                continue;
            }
            let cut_db = 10.0 * (cur.treble_ratio / other.treble_ratio).log10();
            if !(1.25..=7.0).contains(&cut_db) {
                continue;
            }
            let level_ratio = other.onset_rms / cur.onset_rms.max(1e-8);
            if !(0.55..=1.40).contains(&level_ratio) {
                continue;
            }
            let score = (SOFT_TARGET_CUT_DB - cut_db).abs() + offset as f32 * 0.75;
            if score < best_score {
                best_score = score;
                let residual = (SOFT_TARGET_CUT_DB - cut_db).clamp(0.0, SOFT_MAX_SHELF_DB);
                best_choice = Some((cand, residual));
            }
        }
        region.soft_partner = best_choice;
    }
    has_multi_vel
}

// ---------------------------------------------------------------------------
// SFZ Preprocessor (#define / #include) & Parser
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PreprocessContext {
    defines: Vec<(String, String)>,
    total_includes: usize,
    total_parsed_bytes: usize,
    total_output_bytes: usize,
    total_substitutions: usize,
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> EngineResult<String> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "SFZ file exceeds maximum allowed size ({max_bytes} bytes): {}",
            path.display()
        )
        .into());
    }
    String::from_utf8(bytes)
        .map_err(|err| format!("SFZ file is not valid UTF-8 {}: {err}", path.display()).into())
}

fn replace_bounded(
    input: &str,
    key: &str,
    val: &str,
    max_bytes: usize,
    total_substitutions: &mut usize,
) -> EngineResult<Option<String>> {
    let Some(first) = input.find(key) else {
        return Ok(None);
    };
    let mut out = String::with_capacity(input.len().min(max_bytes));
    let mut rest = input;
    let mut match_pos = first;
    loop {
        let prefix = &rest[..match_pos];
        if out.len() + prefix.len() + val.len() > max_bytes {
            return Err(format!(
                "SFZ #define expansion exceeds maximum line size ({max_bytes} bytes)"
            )
            .into());
        }
        *total_substitutions += 1;
        if *total_substitutions > MAX_SUBSTITUTIONS_PER_FILE {
            return Err(format!(
                "SFZ #define substitution limit exceeded ({MAX_SUBSTITUTIONS_PER_FILE})"
            )
            .into());
        }
        out.push_str(prefix);
        out.push_str(val);
        rest = &rest[match_pos + key.len()..];
        match rest.find(key) {
            Some(next) => match_pos = next,
            None => break,
        }
    }
    if out.len() + rest.len() > max_bytes {
        return Err(format!(
            "SFZ #define expansion exceeds maximum line size ({max_bytes} bytes)"
        )
        .into());
    }
    out.push_str(rest);
    Ok(Some(out))
}

fn expand_defines_line(line: &str, ctx: &mut PreprocessContext) -> EngineResult<String> {
    if line.len() > MAX_EXPANDED_LINE_BYTES {
        return Err(format!(
            "SFZ line exceeds maximum allowed length ({MAX_EXPANDED_LINE_BYTES} bytes)"
        )
        .into());
    }
    let mut substituted = line.to_owned();
    if ctx.defines.is_empty() || !substituted.contains('$') {
        return Ok(substituted);
    }
    for _pass in 0..MAX_SUBSTITUTION_PASSES {
        let mut changed = false;
        for (k, v) in &ctx.defines {
            if !substituted.contains('$') {
                break;
            }
            if let Some(next) = replace_bounded(
                &substituted,
                k.as_str(),
                v.as_str(),
                MAX_EXPANDED_LINE_BYTES,
                &mut ctx.total_substitutions,
            )? {
                substituted = next;
                changed = true;
            }
        }
        if !changed {
            return Ok(substituted);
        }
    }
    if substituted.contains('$')
        && ctx
            .defines
            .iter()
            .any(|(k, _)| substituted.contains(k.as_str()))
    {
        return Err(format!(
            "SFZ #define expansion exceeded maximum pass depth ({MAX_SUBSTITUTION_PASSES}; possible recursive macro)"
        )
        .into());
    }
    Ok(substituted)
}

fn preprocess_sfz(
    script: &str,
    canonical_base: &Path,
    current_dir: &Path,
    ctx: &mut PreprocessContext,
    depth: usize,
) -> EngineResult<String> {
    if depth > MAX_INCLUDE_DEPTH {
        return Err("SFZ #include depth limit exceeded".into());
    }
    ctx.total_parsed_bytes = ctx.total_parsed_bytes.saturating_add(script.len());
    if ctx.total_parsed_bytes > MAX_TOTAL_PARSED_BYTES {
        return Err(format!(
            "SFZ total parsed size limit exceeded ({MAX_TOTAL_PARSED_BYTES} bytes)"
        )
        .into());
    }
    let mut output = String::with_capacity(script.len().min(MAX_TOTAL_PARSED_BYTES));
    for raw_line in script.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#define")
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            if let (Some(key), Some(val)) = (parts.next(), parts.next()) {
                let key = key.trim();
                let val = val.trim();
                if key.starts_with('$') && key.len() > 1 {
                    if val.len() > MAX_DEFINE_VALUE_BYTES {
                        return Err(format!(
                            "SFZ #define value for '{key}' exceeds maximum size ({MAX_DEFINE_VALUE_BYTES} bytes)"
                        )
                        .into());
                    }
                    if let Some((_, existing)) = ctx.defines.iter_mut().find(|(k, _)| k == key) {
                        *existing = val.to_owned();
                    } else {
                        if ctx.defines.len() >= MAX_DEFINES {
                            return Err(format!(
                                "SFZ #define entry limit exceeded ({MAX_DEFINES})"
                            )
                            .into());
                        }
                        ctx.defines.push((key.to_owned(), val.to_owned()));
                        ctx.defines.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
                    }
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#include")
            && (rest.is_empty()
                || rest.starts_with(char::is_whitespace)
                || rest.starts_with('"')
                || rest.starts_with('\''))
        {
            ctx.total_includes += 1;
            if ctx.total_includes > MAX_TOTAL_INCLUDES {
                return Err(format!(
                    "SFZ #include total file limit exceeded ({MAX_TOTAL_INCLUDES})"
                )
                .into());
            }
            let target = rest.trim().trim_matches('"').trim_matches('\'');
            let canonical_include = resolve_contained_path(canonical_base, current_dir, target)?;
            let remaining = MAX_TOTAL_PARSED_BYTES.saturating_sub(ctx.total_parsed_bytes);
            let included_text = read_bounded_utf8(&canonical_include, remaining).map_err(|err| {
                format!(
                    "SFZ failed to #include {}: {err}",
                    canonical_include.display()
                )
            })?;
            let sub_base = canonical_include.parent().unwrap_or(canonical_base);
            let expanded =
                preprocess_sfz(&included_text, canonical_base, sub_base, ctx, depth + 1)?;
            output.push_str(&expanded);
            output.push('\n');
            continue;
        }
        let substituted = expand_defines_line(line, ctx)?;
        ctx.total_output_bytes = ctx.total_output_bytes.saturating_add(substituted.len() + 1);
        if ctx.total_output_bytes > MAX_TOTAL_PARSED_BYTES {
            return Err(format!(
                "SFZ expanded document size limit exceeded ({MAX_TOTAL_PARSED_BYTES} bytes)"
            )
            .into());
        }
        output.push_str(&substituted);
        output.push('\n');
    }
    Ok(output)
}

#[derive(Clone)]
struct SfzState {
    default_path: String,
    note_offset: i32,
    role: SampleRole,
    key_low: u8,
    key_high: u8,
    root: u8,
    vel_low: u8,
    vel_high: u8,
    pan: f32,
    volume_db: f32,
    tune_cents: f32,
    transpose: i32,
    loop_enabled: bool,
    loop_start: Option<usize>,
    loop_end: Option<usize>,
    offset: Option<usize>,
    end: Option<usize>,
    ampeg_release: Option<f32>,
    ampeg_decay: Option<f32>,
    ampeg_sustain: f32,
    sample: Option<String>,
}

impl Default for SfzState {
    fn default() -> Self {
        Self {
            default_path: String::new(),
            note_offset: 0,
            role: SampleRole::Attack,
            key_low: 0,
            key_high: 127,
            root: 60,
            vel_low: 0,
            vel_high: 127,
            pan: 0.0,
            volume_db: 0.0,
            tune_cents: 0.0,
            transpose: 0,
            loop_enabled: false,
            loop_start: None,
            loop_end: None,
            offset: None,
            end: None,
            ampeg_release: None,
            ampeg_decay: None,
            ampeg_sustain: 100.0,
            sample: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Control,
    Global,
    Master,
    Group,
    Region,
    Ignored,
}

fn parse_sfz_regions(script: &str) -> EngineResult<Vec<SfzState>> {
    let mut control = SfzState::default();
    let mut global = SfzState::default();
    let mut master = SfzState::default();
    let mut group = SfzState::default();
    let mut current_region: Option<SfzState> = None;
    let mut section = Section::None;
    let mut regions = Vec::new();

    for line in script.lines() {
        let mut cursor = line.trim();
        while !cursor.is_empty() {
            if cursor.starts_with('<')
                && let Some(close) = cursor.find('>')
            {
                let header = &cursor[..=close];
                cursor = cursor[close + 1..].trim_start();
                if let Some(finished) = current_region.take() {
                    regions.push(finished);
                }
                match header {
                    "<control>" => section = Section::Control,
                    "<global>" => {
                        global = SfzState {
                            default_path: control.default_path.clone(),
                            note_offset: control.note_offset,
                            ..SfzState::default()
                        };
                        master = global.clone();
                        group = global.clone();
                        section = Section::Global;
                    }
                    "<master>" => {
                        master = global.clone();
                        group = master.clone();
                        section = Section::Master;
                    }
                    "<group>" => {
                        group = master.clone();
                        section = Section::Group;
                    }
                    "<region>" => {
                        current_region = Some(group.clone());
                        section = Section::Region;
                    }
                    _ => section = Section::Ignored,
                }
                continue;
            }

            // Parse `opcode=value`. For `sample=` and `default_path=`, values may
            // contain spaces and continue until the next `<header>` or next `opcode=`.
            let Some(eq_pos) = cursor.find('=') else {
                break;
            };
            let key = cursor[..eq_pos].trim();
            let after_eq = &cursor[eq_pos + 1..];
            let (value, rest) = if matches!(key, "sample" | "default_path") {
                split_path_opcode_value(after_eq)
            } else {
                let end = after_eq
                    .find(|c: char| c.is_whitespace() || c == '<')
                    .unwrap_or(after_eq.len());
                (&after_eq[..end], after_eq[end..].trim_start())
            };
            cursor = rest;

            match section {
                Section::Control => {
                    apply_opcode(&mut control, key, value)?;
                    global.default_path.clone_from(&control.default_path);
                    global.note_offset = control.note_offset;
                    master.default_path.clone_from(&control.default_path);
                    master.note_offset = control.note_offset;
                    group.default_path.clone_from(&control.default_path);
                    group.note_offset = control.note_offset;
                }
                Section::Global => {
                    apply_opcode(&mut global, key, value)?;
                    master = global.clone();
                    group = global.clone();
                }
                Section::Master => {
                    apply_opcode(&mut master, key, value)?;
                    group = master.clone();
                }
                Section::Group => {
                    apply_opcode(&mut group, key, value)?;
                }
                Section::Region => {
                    if let Some(region) = current_region.as_mut() {
                        apply_opcode(region, key, value)?;
                    }
                }
                Section::None | Section::Ignored => {}
            }
        }
    }

    if let Some(finished) = current_region.take() {
        regions.push(finished);
    }

    Ok(regions)
}

/// Split the value of `sample=` or `default_path=` allowing spaces in filenames,
/// terminating at the next `<header>` or next `identifier=` opcode on the same line.
fn split_path_opcode_value(after_eq: &str) -> (&str, &str) {
    let bytes = after_eq.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            return (after_eq[..i].trim_end(), &after_eq[i..]);
        }
        if bytes[i].is_ascii_whitespace() {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'<' {
                return (after_eq[..i].trim_end(), &after_eq[j..]);
            }
            // Check whether the next whitespace-delimited token looks like `opcode=`.
            let mut k = j;
            while k < bytes.len()
                && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_')
            {
                k += 1;
            }
            if k > j && k < bytes.len() && bytes[k] == b'=' {
                return (after_eq[..i].trim_end(), &after_eq[j..]);
            }
            i = j;
            continue;
        }
        i += 1;
    }
    (after_eq.trim_end(), "")
}

fn apply_opcode(state: &mut SfzState, key: &str, value: &str) -> EngineResult<()> {
    match key {
        "default_path" => {
            state.default_path = value.replace('\\', "/");
            if !state.default_path.is_empty() && !state.default_path.ends_with('/') {
                state.default_path.push('/');
            }
        }
        "note_offset" => {
            state.note_offset = value
                .parse::<i32>()
                .map_err(|_| format!("Invalid SFZ note_offset: {value}"))?
                .clamp(-127, 127);
        }
        "sample" => {
            state.sample = Some(value.replace('\\', "/"));
        }
        "key" => {
            let note = apply_note_offset(parse_sfz_note(value)?, state.note_offset);
            state.key_low = note;
            state.key_high = note;
            state.root = note;
        }
        "lokey" => state.key_low = apply_note_offset(parse_sfz_note(value)?, state.note_offset),
        "hikey" => state.key_high = apply_note_offset(parse_sfz_note(value)?, state.note_offset),
        "pitch_keycenter" => {
            state.root = apply_note_offset(parse_sfz_note(value)?, state.note_offset);
        }
        "lovel" => state.vel_low = parse_midi_u8(value, key)?,
        "hivel" => state.vel_high = parse_midi_u8(value, key)?,
        "pan" => state.pan = parse_f32_range(value, -100.0, 100.0, key)?,
        "volume" => state.volume_db = parse_f32_range(value, -144.0, 24.0, key)?,
        "tune" => state.tune_cents = parse_f32_range(value, -12_000.0, 12_000.0, key)?,
        "transpose" => {
            state.transpose = value
                .parse::<i32>()
                .map_err(|_| format!("Invalid SFZ transpose: {value}"))?
                .clamp(-127, 127);
        }
        "loop_mode" => match value {
            "no_loop" | "one_shot" => state.loop_enabled = false,
            "loop_continuous" | "loop_sustain" => state.loop_enabled = true,
            _ => return Err(format!("Unsupported SFZ loop_mode: {value}").into()),
        },
        "loop_start" => {
            state.loop_start = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid SFZ loop_start: {value}"))?,
            );
        }
        "loop_end" => {
            state.loop_end = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid SFZ loop_end: {value}"))?,
            );
        }
        "offset" => {
            state.offset = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid SFZ offset: {value}"))?,
            );
        }
        "end" => {
            state.end = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid SFZ end: {value}"))?,
            );
        }
        "ampeg_release" => {
            let seconds = parse_f32_range(value, 0.005, 30.0, key)?;
            state.ampeg_release = Some(seconds);
        }
        "ampeg_decay" => {
            let seconds = parse_f32_range(value, 0.001, 60.0, key)?;
            state.ampeg_decay = Some(seconds);
        }
        "ampeg_sustain" => {
            state.ampeg_sustain = parse_f32_range(value, 0.0, 100.0, key)?;
        }
        "trigger" => match value {
            "attack" | "first" | "legato" => state.role = SampleRole::Attack,
            "release" | "release_key" => state.role = SampleRole::Release,
            _ => {}
        },
        _ => {}
    }
    Ok(())
}

fn apply_note_offset(note: u8, offset: i32) -> u8 {
    (i32::from(note) + offset).clamp(0, 127) as u8
}

/// Parse an SFZ MIDI key specified either as a number (`0..=127`) or scientific
/// pitch name (`c4` = 60, `a0` = 21, `f#3` = 54, `eb2` = 39, `c-1` = 0).
pub fn parse_sfz_note(raw: &str) -> EngineResult<u8> {
    let trimmed = raw.trim();
    if let Ok(number) = trimmed.parse::<u8>() {
        if number <= 127 {
            return Ok(number);
        }
        return Err(format!("SFZ MIDI note out of range: {number}").into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut chars = lower.chars().peekable();
    let letter = chars
        .next()
        .ok_or_else(|| format!("Empty SFZ note name: {raw}"))?;
    let base: i32 = match letter {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return Err(format!("Invalid SFZ note name: {raw}").into()),
    };
    let accidental: i32 = match chars.peek().copied() {
        Some('#') => {
            chars.next();
            1
        }
        Some('b') => {
            chars.next();
            -1
        }
        _ => 0,
    };
    let octave_str: String = chars.collect();
    let octave: i32 = octave_str
        .parse()
        .map_err(|_| format!("Invalid SFZ note octave in '{raw}'"))?;
    let midi = (octave + 1) * 12 + base + accidental;
    if !(0..=127).contains(&midi) {
        return Err(format!("SFZ note '{raw}' resolves outside MIDI 0..=127 ({midi})").into());
    }
    Ok(midi as u8)
}

fn parse_midi_u8(value: &str, name: &str) -> EngineResult<u8> {
    let number: u8 = value
        .parse()
        .map_err(|_| format!("Invalid SFZ {name}: {value}"))?;
    if number > 127 {
        return Err(format!("SFZ {name} out of range: {number}").into());
    }
    Ok(number)
}

fn parse_f32_range(value: &str, min: f32, max: f32, name: &str) -> EngineResult<f32> {
    let parsed: f32 = value
        .parse()
        .map_err(|_| format!("Invalid SFZ {name}: {value}"))?;
    if !parsed.is_finite() {
        return Err(format!("SFZ {name} must be finite: {value}").into());
    }
    Ok(parsed.clamp(min, max))
}

fn validate_relative_path(raw: &str) -> EngineResult<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute() {
        return Err(format!("SFZ paths must be relative: {raw}").into());
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(format!("Unsafe SFZ path traversal rejected: {raw}").into()),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("Empty SFZ path: {raw}").into());
    }
    Ok(clean)
}

fn resolve_contained_path(
    canonical_base: &Path,
    current_dir: &Path,
    raw: &str,
) -> EngineResult<PathBuf> {
    let safe_rel = validate_relative_path(raw)?;
    let candidate = current_dir.join(&safe_rel);
    let canonical_target = std::fs::canonicalize(&candidate)
        .map_err(|err| format!("SFZ unable to resolve path {}: {err}", candidate.display()))?;
    if !canonical_target.starts_with(canonical_base) {
        return Err(format!(
            "SFZ path escapes base directory (symlink containment violation): {raw}"
        )
        .into());
    }
    Ok(canonical_target)
}

#[derive(Clone)]
struct DecodedWav {
    left: Arc<[i16]>,
    right: Arc<[i16]>,
    sample_rate: u32,
    source_is_mono: bool,
}

fn read_wav_stereo_i16(path: &Path) -> EngineResult<DecodedWav> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|err| format!("Unable to open WAV {}: {err}", path.display()))?;
    let spec = reader.spec();
    if !(1..=2).contains(&spec.channels) {
        return Err(format!(
            "Unsupported WAV channel count {} in {}",
            spec.channels,
            path.display()
        )
        .into());
    }
    if !(8_000..=384_000).contains(&spec.sample_rate) {
        return Err(format!(
            "Unsupported WAV sample rate {} Hz in {}",
            spec.sample_rate,
            path.display()
        )
        .into());
    }

    let interleaved: Vec<i16> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => reader.samples::<i16>().collect::<Result<Vec<_>, _>>()?,
        (hound::SampleFormat::Int, 8) => reader
            .samples::<i8>()
            .map(|res| res.map(|s| i16::from(s) << 8))
            .collect::<Result<Vec<_>, _>>()?,
        (hound::SampleFormat::Int, 24) => reader
            .samples::<i32>()
            .map(|res| res.map(|s| (s >> 8).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16))
            .collect::<Result<Vec<_>, _>>()?,
        (hound::SampleFormat::Int, 32) => reader
            .samples::<i32>()
            .map(|res| res.map(|s| (s >> 16) as i16))
            .collect::<Result<Vec<_>, _>>()?,
        (hound::SampleFormat::Float, 32) => reader
            .samples::<f32>()
            .map(|res| {
                res.map(|s| {
                    let clamped = if s.is_finite() {
                        s.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    (clamped * 32767.0).round() as i16
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        other => {
            return Err(format!(
                "Unsupported WAV format {other:?} in {}",
                path.display()
            )
            .into());
        }
    };

    if spec.channels == 1 {
        let mono: Arc<[i16]> = Arc::from(interleaved);
        Ok(DecodedWav {
            left: Arc::clone(&mono),
            right: mono,
            sample_rate: spec.sample_rate,
            source_is_mono: true,
        })
    } else {
        let frames = interleaved.len() / 2;
        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        for &[l, r] in interleaved.as_chunks::<2>().0 {
            left.push(l);
            right.push(r);
        }
        Ok(DecodedWav {
            left: Arc::from(left),
            right: Arc::from(right),
            sample_rate: spec.sample_rate,
            source_is_mono: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Engine;

    fn write_test_wav(path: &Path, rate: u32, channels: u16, freq_hz: f64, frames: usize, amp: f32) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..frames {
            let phase = std::f64::consts::TAU * freq_hz * i as f64 / f64::from(rate);
            let sample = (phase.sin() as f32 * amp * 32767.0) as i16;
            writer.write_sample(sample).unwrap();
            if channels == 2 {
                writer.write_sample(sample / 2).unwrap();
            }
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn parses_midi_note_names_and_numbers() {
        assert_eq!(parse_sfz_note("60").unwrap(), 60);
        assert_eq!(parse_sfz_note("c4").unwrap(), 60);
        assert_eq!(parse_sfz_note("C4").unwrap(), 60);
        assert_eq!(parse_sfz_note("A0").unwrap(), 21);
        assert_eq!(parse_sfz_note("c-1").unwrap(), 0);
        assert_eq!(parse_sfz_note("g9").unwrap(), 127);
        assert_eq!(parse_sfz_note("F#3").unwrap(), 54);
        assert_eq!(parse_sfz_note("eb2").unwrap(), 39);
        assert!(parse_sfz_note("128").is_err());
        assert!(parse_sfz_note("h4").is_err());
    }

    #[test]
    fn loads_sfz_with_spaces_note_names_velocity_layers_and_release_trigger() {
        let dir = std::env::temp_dir().join(format!(
            "nord-sfz-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let samples_dir = dir.join("My Samples");
        write_test_wav(&samples_dir.join("Grand Soft C4.wav"), 44_100, 2, 261.63, 4_000, 0.35);
        write_test_wav(&samples_dir.join("Grand Loud C4.wav"), 44_100, 2, 261.63, 4_000, 0.75);
        write_test_wav(&samples_dir.join("Key Release.wav"), 44_100, 1, 180.0, 2_000, 0.25);

        let sfz = r#"
// Synthetic open-source SFZ piano test
#define $REL 0.35
<control>
default_path=My Samples/

<global>
ampeg_release=$REL

<group>
lokey=c3 hikey=c5 pitch_keycenter=c4
<region> lovel=1 hivel=63 sample=Grand Soft C4.wav
<region> lovel=64 hivel=127 sample=Grand Loud C4.wav

<group>
trigger=release
lokey=c3 hikey=c5 pitch_keycenter=c4
<region> sample=Key Release.wav
"#;
        let sfz_path = dir.join("OpenGrand.sfz");
        std::fs::write(&sfz_path, sfz).unwrap();

        let bank = Arc::new(SfzBank::load(&sfz_path).unwrap());
        assert_eq!(bank.name(), "OpenGrand");
        assert_eq!(bank.format(), BankFormat::Sfz);
        assert_eq!(bank.sample_count(), 3);
        assert!(bank.has_role(60, SampleRole::Attack));
        assert!(bank.has_role(60, SampleRole::Release));

        let mut engine = Engine::from_bank(bank, 48_000.0);
        engine.note_on(60, 110);
        assert_eq!(engine.active_voices(), 1);
        let mut peak = 0.0_f32;
        for _ in 0..1_024 {
            let [l, r] = engine.render_frame();
            assert!(l.is_finite() && r.is_finite());
            peak = peak.max(l.abs()).max(r.abs());
        }
        assert!(peak > 0.2, "SFZ attack produced silence: {peak}");

        // Note off should spawn the SFZ trigger=release sample alongside the fading attack.
        engine.note_off(60);
        assert_eq!(engine.active_voices(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_path_traversal_and_absolute_paths_in_sfz() {
        assert!(validate_relative_path("../escape.wav").is_err());
        assert!(validate_relative_path("a/../../escape.wav").is_err());
        assert!(validate_relative_path("/etc/passwd").is_err());
        assert!(validate_relative_path("Samples/Piano C4.wav").is_ok());
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escapes_in_include_and_sample_paths() {
        use std::os::unix::fs::symlink;

        let root = unique_temp_dir("nord-sfz-symlink");
        let base_dir = root.join("bank");
        let outside_dir = root.join("outside");
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let outside_wav = outside_dir.join("secret.wav");
        write_test_wav(&outside_wav, 44_100, 1, 261.63, 2_000, 0.5);
        let outside_sfz = outside_dir.join("secret.sfz");
        std::fs::write(&outside_sfz, "<region> key=60 sample=inside.wav\n").unwrap();

        let inside_wav = base_dir.join("inside.wav");
        write_test_wav(&inside_wav, 44_100, 1, 261.63, 2_000, 0.5);

        // 1. Symlink escape on #include must be rejected.
        symlink(&outside_sfz, base_dir.join("escape_inc.sfz")).unwrap();
        let inc_err = SfzBank::load_from_str("#include \"escape_inc.sfz\"\n", &base_dir, "IncTest")
            .unwrap_err()
            .to_string();
        assert!(
            inc_err.contains("escapes base directory"),
            "unexpected #include symlink error: {inc_err}"
        );

        // 2. Direct file symlink escape on sample= must be rejected.
        symlink(&outside_wav, base_dir.join("escape_sample.wav")).unwrap();
        let sample_err = SfzBank::load_from_str(
            "<region> key=60 sample=escape_sample.wav\n",
            &base_dir,
            "SampleTest",
        )
        .unwrap_err()
        .to_string();
        assert!(
            sample_err.contains("escapes base directory"),
            "unexpected sample= symlink error: {sample_err}"
        );

        // 3. Directory symlink escape on sample= must also be rejected.
        symlink(&outside_dir, base_dir.join("linked_outside")).unwrap();
        let dir_err = SfzBank::load_from_str(
            "<region> key=60 sample=linked_outside/secret.wav\n",
            &base_dir,
            "DirLinkTest",
        )
        .unwrap_err()
        .to_string();
        assert!(
            dir_err.contains("escapes base directory"),
            "unexpected dir symlink error: {dir_err}"
        );

        // 4. Symlink pointing strictly inside base_dir remains permitted.
        symlink(&inside_wav, base_dir.join("alias_inside.wav")).unwrap();
        let ok_bank = SfzBank::load_from_str(
            "<region> key=60 sample=alias_inside.wav\n",
            &base_dir,
            "InsideLink",
        )
        .expect("internal symlink within base_dir should be allowed");
        assert_eq!(ok_bank.sample_count(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_define_billion_laughs_recursive_macros_and_count_caps() {
        let dir = unique_temp_dir("nord-sfz-define-dos");
        std::fs::create_dir_all(&dir).unwrap();
        write_test_wav(&dir.join("c4.wav"), 44_100, 1, 261.63, 2_000, 0.5);

        // 1. Exponential billion-laughs macro expansion bomb.
        let bomb = "\
#define $A XXXXXXXXXX
#define $B $A$A$A$A$A$A$A$A$A$A
#define $C $B$B$B$B$B$B$B$B$B$B
#define $D $C$C$C$C$C$C$C$C$C$C
#define $E $D$D$D$D$D$D$D$D$D$D
#define $F $E$E$E$E$E$E$E$E$E$E
<region> key=60 sample=$F.wav
";
        let bomb_err = SfzBank::load_from_str(bomb, &dir, "Bomb")
            .unwrap_err()
            .to_string();
        assert!(
            bomb_err.contains("exceeds maximum") || bomb_err.contains("limit exceeded"),
            "unexpected billion-laughs error: {bomb_err}"
        );

        // 2. Self-referential and mutually recursive #define macros.
        let self_rec = "#define $A $A\n<region> key=60 sample=$A.wav\n";
        assert!(
            SfzBank::load_from_str(self_rec, &dir, "SelfRec")
                .unwrap_err()
                .to_string()
                .contains("pass depth")
        );
        let mutual_rec = "#define $A $B\n#define $B $A\n<region> key=60 sample=$A.wav\n";
        assert!(
            SfzBank::load_from_str(mutual_rec, &dir, "MutualRec")
                .unwrap_err()
                .to_string()
                .contains("pass depth")
        );

        // 3. #define entry count cap.
        let mut many_defines = String::new();
        for i in 0..=MAX_DEFINES {
            many_defines.push_str(&format!("#define $K{i} 1\n"));
        }
        many_defines.push_str("<region> key=60 sample=c4.wav\n");
        assert!(
            SfzBank::load_from_str(&many_defines, &dir, "ManyDefines")
                .unwrap_err()
                .to_string()
                .contains("entry limit")
        );

        // 4. #define value size cap.
        let huge_val = format!(
            "#define $HUGE {}\n<region> key=60 sample=c4.wav\n",
            "A".repeat(MAX_DEFINE_VALUE_BYTES + 1)
        );
        assert!(
            SfzBank::load_from_str(&huge_val, &dir, "HugeDefine")
                .unwrap_err()
                .to_string()
                .contains("exceeds maximum size")
        );

        // 5. Valid chained #define continues to work deterministically.
        let valid_chain = "\
#define $DIR .
#define $SAMPLE $DIR/c4.wav
<region> key=60 sample=$SAMPLE
";
        let ok = SfzBank::load_from_str(valid_chain, &dir, "ValidChain").unwrap();
        assert_eq!(ok.sample_count(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_include_fanout_bomb_and_depth_caps() {
        let dir = unique_temp_dir("nord-sfz-include-dos");
        std::fs::create_dir_all(&dir).unwrap();
        write_test_wav(&dir.join("c4.wav"), 44_100, 1, 261.63, 2_000, 0.5);

        // 1. Fan-out bomb at depth 2: root includes mid 20x, mid includes leaf 20x = 420 includes > MAX_TOTAL_INCLUDES.
        std::fs::write(dir.join("leaf.sfz"), "<region> key=60 sample=c4.wav\n").unwrap();
        let mid_script = "#include \"leaf.sfz\"\n".repeat(20);
        std::fs::write(dir.join("mid.sfz"), &mid_script).unwrap();
        let root_script = "#include \"mid.sfz\"\n".repeat(20);
        let fanout_err = SfzBank::load_from_str(&root_script, &dir, "Fanout")
            .unwrap_err()
            .to_string();
        assert!(
            fanout_err.contains("total file limit exceeded"),
            "unexpected fanout error: {fanout_err}"
        );

        // 2. Depth cap: chain of MAX_INCLUDE_DEPTH + 1 includes.
        for i in 0..=MAX_INCLUDE_DEPTH {
            let next = if i == MAX_INCLUDE_DEPTH {
                "<region> key=60 sample=c4.wav\n".to_owned()
            } else {
                format!("#include \"d{}.sfz\"\n", i + 1)
            };
            std::fs::write(dir.join(format!("d{i}.sfz")), next).unwrap();
        }
        let depth_err = SfzBank::load_from_str("#include \"d0.sfz\"\n", &dir, "DepthBomb")
            .unwrap_err()
            .to_string();
        assert!(
            depth_err.contains("depth limit exceeded"),
            "unexpected depth error: {depth_err}"
        );

        // 3. Expanded document size cap (small input expanding beyond MAX_TOTAL_PARSED_BYTES).
        let big_val = "X".repeat(1_000);
        let repeated_line = format!("<region> sample={}.wav\n", "$BIG".repeat(15));
        let line_count = (MAX_TOTAL_PARSED_BYTES / 15_000) + 2;
        let mut doc_bomb = format!("#define $BIG {big_val}\n");
        for _ in 0..line_count {
            doc_bomb.push_str(&repeated_line);
        }
        let size_err = SfzBank::load_from_str(&doc_bomb, &dir, "DocBomb")
            .unwrap_err()
            .to_string();
        assert!(
            size_err.contains("size limit exceeded"),
            "unexpected doc size error: {size_err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

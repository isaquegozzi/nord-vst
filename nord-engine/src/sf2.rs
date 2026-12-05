//! Pure-Rust SoundFont 2 (`.sf2`) loader implementing [`crate::SampleBank`].
//!
//! Parses standard RIFF/`sfbk` SoundFont 2.01 files without external runtime
//! dependencies or unsafe code. All disk I/O, chunk validation, stereo sample
//! pair merging, spectral analysis, and sustain-loop analysis happen during
//! [`Sf2Bank::load`] / [`Sf2Bank::load_preset`]. Real-time playback via
//! [`SampleBank`] is lock-free and performs zero heap allocations.

use crate::bank::{
    BankFormat, SampleBank, SampleMetadata, SampleRole, StereoPcm, VoiceSelection,
    measure_onset_rms_slices, measure_onset_treble_ratio_slices,
};
use crate::sustain::SustainLoop;
use crate::{EngineResult, SOFT_MAX_SHELF_DB, SOFT_TARGET_CUT_DB, VelocityMode};
use std::array;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// Summary of a preset listed in a SoundFont 2 `phdr` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sf2PresetInfo {
    pub name: String,
    pub bank: u16,
    pub program: u16,
}

#[derive(Debug)]
struct Sf2Region {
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
    /// Precomputed softer velocity-layer substitute `(sample_index, residual_shelf_db)`
    /// for acoustic Sample Soft mode; O(1) lookup with zero RT math.
    soft_partner: Option<(usize, f32)>,
    left: Arc<[i16]>,
    right: Arc<[i16]>,
}

/// Loaded SoundFont 2 preset ready for zero-allocation real-time playback.
#[derive(Debug)]
pub struct Sf2Bank {
    name: String,
    variant: String,
    sample_rate: u32,
    regions: Vec<Sf2Region>,
    key_lookup: [Vec<usize>; 128],
    multi_velocity: bool,
}

/// Parse an optional `NORD_SF2_PRESET` selector like `"0:4"` (`bank:program`)
/// or `"4"` (bank 0, program 4).
pub fn parse_preset_selector(spec: &str) -> Option<(u16, u16)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((bank, prog)) = trimmed.split_once(':') {
        let bank = bank.trim().parse::<u16>().ok()?;
        let prog = prog.trim().parse::<u16>().ok()?;
        Some((bank, prog))
    } else {
        let prog = trimmed.parse::<u16>().ok()?;
        Some((0, prog))
    }
}

/// List all playable presets inside an `.sf2` file without decoding audio PCM.
pub fn list_presets(path: &Path) -> EngineResult<Vec<Sf2PresetInfo>> {
    let bytes = std::fs::read(path)?;
    list_presets_from_bytes(&bytes)
}

/// List all playable presets inside in-memory `.sf2` bytes.
pub fn list_presets_from_bytes(bytes: &[u8]) -> EngineResult<Vec<Sf2PresetInfo>> {
    let sections = parse_riff_sections(bytes)?;
    let phdr_span = sections
        .pdta
        .get(b"phdr")
        .copied()
        .ok_or("SoundFont 2 missing pdta/phdr chunk")?;
    let phdrs = parse_phdrs(bytes, phdr_span)?;
    if phdrs.len() < 2 {
        return Err("SoundFont 2 contains no playable presets".into());
    }
    Ok(phdrs[..phdrs.len() - 1]
        .iter()
        .map(|entry| Sf2PresetInfo {
            name: entry.name.clone(),
            bank: entry.bank,
            program: entry.preset,
        })
        .collect())
}

impl Sf2Bank {
    /// Load the default piano/melodic preset from a SoundFont 2 file.
    ///
    /// If `NORD_SF2_PRESET` is set (e.g. `"0:0"` or `"4"`), that preset is
    /// requested. Otherwise prefers GM Bank 0 Program 0 (Acoustic Grand Piano),
    /// then the lowest melodic preset (`bank < 128`), then the first preset.
    pub fn load(path: &Path) -> EngineResult<Self> {
        let env_preset = std::env::var("NORD_SF2_PRESET")
            .ok()
            .and_then(|value| parse_preset_selector(&value));
        let bytes = std::fs::read(path)?;
        let fallback_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("SoundFont 2");
        Self::from_bytes(&bytes, env_preset, fallback_name)
    }

    /// Load a specific `(bank, program)` preset from a SoundFont 2 file.
    pub fn load_preset(path: &Path, bank: u16, program: u16) -> EngineResult<Self> {
        let bytes = std::fs::read(path)?;
        let fallback_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("SoundFont 2");
        Self::from_bytes(&bytes, Some((bank, program)), fallback_name)
    }

    /// Parse a SoundFont 2 preset directly from in-memory bytes.
    pub fn from_bytes(
        bytes: &[u8],
        requested_preset: Option<(u16, u16)>,
        fallback_name: &str,
    ) -> EngineResult<Self> {
        let sections = parse_riff_sections(bytes)?;
        let smpl_span = sections
            .sdta
            .get(b"smpl")
            .copied()
            .ok_or("SoundFont 2 missing sdta/smpl 16-bit PCM chunk")?;
        let smpl_bytes = &bytes[smpl_span.0..smpl_span.1];
        if !smpl_bytes.len().is_multiple_of(2) {
            return Err("SoundFont 2 sdta/smpl chunk has odd byte length".into());
        }
        let total_smpl_frames = smpl_bytes.len() / 2;

        let phdrs = parse_phdrs(
            bytes,
            *sections.pdta.get(b"phdr").ok_or("SF2 missing pdta/phdr")?,
        )?;
        let pbags = parse_bags(
            bytes,
            *sections.pdta.get(b"pbag").ok_or("SF2 missing pdta/pbag")?,
        )?;
        let pgens = parse_gens(
            bytes,
            *sections.pdta.get(b"pgen").ok_or("SF2 missing pdta/pgen")?,
        )?;
        let insts = parse_insts(
            bytes,
            *sections.pdta.get(b"inst").ok_or("SF2 missing pdta/inst")?,
        )?;
        let ibags = parse_bags(
            bytes,
            *sections.pdta.get(b"ibag").ok_or("SF2 missing pdta/ibag")?,
        )?;
        let igens = parse_gens(
            bytes,
            *sections.pdta.get(b"igen").ok_or("SF2 missing pdta/igen")?,
        )?;
        let shdrs = parse_shdrs(
            bytes,
            *sections.pdta.get(b"shdr").ok_or("SF2 missing pdta/shdr")?,
        )?;

        if phdrs.len() < 2 || insts.len() < 2 || shdrs.len() < 2 {
            return Err("SoundFont 2 contains no instruments or samples".into());
        }

        let playable_presets = phdrs.len() - 1;
        let preset_index = select_preset_index(&phdrs[..playable_presets], requested_preset)?;
        let preset = &phdrs[preset_index];
        let next_preset = &phdrs[preset_index + 1];

        let bank_title = sections
            .info
            .get(b"INAM")
            .map(|&(start, end)| read_zstr(&bytes[start..end]))
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| fallback_name.to_owned());

        let preset_zones = collect_zones(&pbags, &pgens, preset.bag_idx, next_preset.bag_idx)?;
        let mut preset_global: HashMap<u16, u16> = HashMap::new();
        let mut raw_regions: Vec<RawSf2Region> = Vec::new();
        let mut pcm_cache: HashMap<(usize, usize), Arc<[i16]>> = HashMap::new();

        for (zone_idx, pzone) in preset_zones.iter().enumerate() {
            if !pzone.contains_key(&GEN_INSTRUMENT) {
                if zone_idx == 0 {
                    preset_global = pzone.clone();
                }
                continue;
            }
            let inst_id = usize::from(pzone[&GEN_INSTRUMENT]);
            if inst_id + 1 >= insts.len() {
                return Err(format!("SF2 invalid instrument index {inst_id}").into());
            }
            let inst_zones = collect_zones(
                &ibags,
                &igens,
                insts[inst_id].bag_idx,
                insts[inst_id + 1].bag_idx,
            )?;
            let mut inst_global: HashMap<u16, u16> = HashMap::new();

            for (iz_idx, izone) in inst_zones.iter().enumerate() {
                if !izone.contains_key(&GEN_SAMPLE_ID) {
                    if iz_idx == 0 {
                        inst_global = izone.clone();
                    }
                    continue;
                }
                let sample_id = usize::from(izone[&GEN_SAMPLE_ID]);
                if sample_id + 1 >= shdrs.len() {
                    return Err(format!("SF2 invalid sample index {sample_id}").into());
                }
                let shdr = &shdrs[sample_id];
                // Skip ROM samples (bit 15 set in sample_type).
                if (shdr.sample_type & 0x8000) != 0 {
                    continue;
                }
                let (key_low, key_high) = intersect_ranges([
                    unpack_range(preset_global.get(&GEN_KEY_RANGE).copied()),
                    unpack_range(pzone.get(&GEN_KEY_RANGE).copied()),
                    unpack_range(inst_global.get(&GEN_KEY_RANGE).copied()),
                    unpack_range(izone.get(&GEN_KEY_RANGE).copied()),
                ]);
                let (vel_low, vel_high) = intersect_ranges([
                    unpack_range(preset_global.get(&GEN_VEL_RANGE).copied()),
                    unpack_range(pzone.get(&GEN_VEL_RANGE).copied()),
                    unpack_range(inst_global.get(&GEN_VEL_RANGE).copied()),
                    unpack_range(izone.get(&GEN_VEL_RANGE).copied()),
                ]);
                if key_low > key_high || vel_low > vel_high {
                    continue;
                }

                // Instrument-level generators override global instrument generators;
                // preset-level generators add to instrument generators per SF2 2.01 spec.
                let inst_gen = |id: u16| izone.get(&id).or_else(|| inst_global.get(&id)).copied();
                let preset_gen = |id: u16| pzone.get(&id).or_else(|| preset_global.get(&id)).copied();

                let start_offset = i64::from(as_i16(inst_gen(GEN_START_ADDRS_OFFSET)))
                    + 32_768 * i64::from(as_i16(inst_gen(GEN_START_ADDRS_COARSE)));
                let end_offset = i64::from(as_i16(inst_gen(GEN_END_ADDRS_OFFSET)))
                    + 32_768 * i64::from(as_i16(inst_gen(GEN_END_ADDRS_COARSE)));
                let start_loop_offset = i64::from(as_i16(inst_gen(GEN_STARTLOOP_ADDRS_OFFSET)))
                    + 32_768 * i64::from(as_i16(inst_gen(GEN_STARTLOOP_ADDRS_COARSE)));
                let end_loop_offset = i64::from(as_i16(inst_gen(GEN_ENDLOOP_ADDRS_OFFSET)))
                    + 32_768 * i64::from(as_i16(inst_gen(GEN_ENDLOOP_ADDRS_COARSE)));

                let start = (i64::from(shdr.start) + start_offset).max(0) as usize;
                let end = (i64::from(shdr.end) + end_offset).max(0) as usize;
                if start >= end || end > total_smpl_frames || end - start < 2 {
                    continue;
                }
                if !(8_000..=384_000).contains(&shdr.sample_rate) {
                    continue;
                }
                let frames = end - start;

                let root = match inst_gen(GEN_OVERRIDING_ROOT_KEY) {
                    Some(v) if v <= 127 => v as u8,
                    _ if shdr.original_pitch <= 127 => shdr.original_pitch,
                    _ => 60,
                };

                let coarse =
                    i32::from(as_i16(inst_gen(GEN_COARSE_TUNE))) + i32::from(as_i16(preset_gen(GEN_COARSE_TUNE)));
                let fine =
                    i32::from(as_i16(inst_gen(GEN_FINE_TUNE))) + i32::from(as_i16(preset_gen(GEN_FINE_TUNE)));
                let tune_cents =
                    f64::from(coarse) * 100.0 + f64::from(fine) + f64::from(shdr.pitch_correction);

                let pan_raw = (i32::from(as_i16(inst_gen(GEN_PAN)))
                    + i32::from(as_i16(preset_gen(GEN_PAN))))
                .clamp(-500, 500);

                let atten_cb = (i32::from(as_i16(inst_gen(GEN_INITIAL_ATTENUATION)))
                    + i32::from(as_i16(preset_gen(GEN_INITIAL_ATTENUATION))))
                .clamp(-240, 1440);
                // SF2 spec Section 8.1.2: centibels (0.1 dB). Positive values attenuate.
                let gain = 10.0_f32.powf(-(atten_cb as f32) / 200.0);

                let sample_modes = inst_gen(GEN_SAMPLE_MODES).unwrap_or(0) & 3;
                let native_loop = if matches!(sample_modes, 1 | 3) {
                    let ls = (i64::from(shdr.start_loop) + start_loop_offset) - start as i64;
                    let le = (i64::from(shdr.end_loop) + end_loop_offset) - start as i64;
                    if ls >= 0 && le > ls + 32 && (le as usize) <= frames {
                        Some((ls as usize, le as usize))
                    } else {
                        None
                    }
                } else {
                    None
                };

                // Volume envelope decay & release (timecents -> seconds = 2^(tc/1200)).
                let decay_tc = i32::from(as_i16_default(inst_gen(GEN_DECAY_VOL_ENV), -12_000))
                    + i32::from(as_i16(preset_gen(GEN_DECAY_VOL_ENV)));
                let sustain_cb = (i32::from(as_i16(inst_gen(GEN_SUSTAIN_VOL_ENV)))
                    + i32::from(as_i16(preset_gen(GEN_SUSTAIN_VOL_ENV))))
                .clamp(0, 1000);
                let decay_db_per_sec = if native_loop.is_some() && sustain_cb > 0 && decay_tc > -11_500 {
                    let decay_s = 2.0_f32.powf(decay_tc as f32 / 1200.0).clamp(0.05, 60.0);
                    // In SF2, decayVolEnv is the time to drop 100 dB (full scale).
                    // Cap at 48 dB/s so looped percussive tones still sound natural.
                    let target_db = (sustain_cb as f32 * 0.1).min(100.0);
                    let rate = (100.0 / decay_s).min(48.0);
                    if target_db > 1.0 { rate } else { 0.0 }
                } else {
                    0.0
                };

                let release_tc = i32::from(as_i16_default(inst_gen(GEN_RELEASE_VOL_ENV), -12_000))
                    + i32::from(as_i16(preset_gen(GEN_RELEASE_VOL_ENV)));
                let release_seconds = if release_tc > -11_500 {
                    Some(2.0_f32.powf(release_tc as f32 / 1200.0).clamp(0.024, 12.0))
                } else {
                    None
                };

                let pcm = if let Some(cached) = pcm_cache.get(&(start, end)) {
                    Arc::clone(cached)
                } else {
                    let mut buf = Vec::with_capacity(frames);
                    let slice = &smpl_bytes[start * 2..end * 2];
                    for &pair in slice.as_chunks::<2>().0 {
                        buf.push(i16::from_le_bytes(pair));
                    }
                    let shared: Arc<[i16]> = Arc::from(buf);
                    pcm_cache.insert((start, end), Arc::clone(&shared));
                    shared
                };

                raw_regions.push(RawSf2Region {
                    inst_id,
                    sample_id,
                    sample_link: usize::from(shdr.sample_link),
                    sample_type: shdr.sample_type,
                    key_low,
                    key_high,
                    vel_low,
                    vel_high,
                    root,
                    sample_rate: shdr.sample_rate,
                    tune_cents,
                    gain,
                    pan_raw,
                    native_loop,
                    decay_db_per_sec,
                    release_seconds,
                    pcm,
                });
            }
        }

        if raw_regions.is_empty() {
            return Err(format!(
                "SF2 preset '{}' ({}:{}) has no playable sample regions",
                preset.name, preset.bank, preset.preset
            )
            .into());
        }

        // Merge stereo-linked L/R mono regions into single stereo regions where
        // boundaries, pitch, loop, and envelope match. This halves voice count
        // and preserves phase-locked stereo for SustainLoop and SoftShelf.
        let mut consumed = vec![false; raw_regions.len()];
        let mut regions: Vec<Sf2Region> = Vec::with_capacity(raw_regions.len());

        for i in 0..raw_regions.len() {
            if consumed[i] {
                continue;
            }
            let a = &raw_regions[i];
            let mut paired = None;
            let a_is_left = (a.sample_type & 4) != 0 || a.pan_raw <= -450;
            let a_is_right = (a.sample_type & 2) != 0 || a.pan_raw >= 450;
            if a_is_left || a_is_right {
                for (j, b) in raw_regions.iter().enumerate().skip(i + 1) {
                    if consumed[j] || b.inst_id != a.inst_id {
                        continue;
                    }
                    let opposite_channel = if a_is_left {
                        (b.sample_type & 2) != 0 || b.pan_raw >= 450
                    } else {
                        (b.sample_type & 4) != 0 || b.pan_raw <= -450
                    };
                    if !opposite_channel {
                        continue;
                    }
                    let linked = (a.sample_link == b.sample_id && b.sample_link == a.sample_id)
                        || (a.pan_raw == -b.pan_raw && a.pan_raw.abs() >= 450);
                    let compatible = linked
                        && a.key_low == b.key_low
                        && a.key_high == b.key_high
                        && a.vel_low == b.vel_low
                        && a.vel_high == b.vel_high
                        && a.root == b.root
                        && a.sample_rate == b.sample_rate
                        && (a.tune_cents - b.tune_cents).abs() < 1e-3
                        && (a.gain - b.gain).abs() < 1e-4
                        && a.native_loop == b.native_loop
                        && (a.decay_db_per_sec - b.decay_db_per_sec).abs() < 1e-3
                        && a.release_seconds == b.release_seconds
                        && a.pcm.len() == b.pcm.len();
                    if compatible {
                        paired = Some(j);
                        break;
                    }
                }
            }

            let (left, right, pan, source_is_mono) = if let Some(j) = paired {
                consumed[j] = true;
                let b = &raw_regions[j];
                let (l, r) = if a_is_left {
                    (Arc::clone(&a.pcm), Arc::clone(&b.pcm))
                } else {
                    (Arc::clone(&b.pcm), Arc::clone(&a.pcm))
                };
                (l, r, [1.0_f32, 1.0_f32], false)
            } else {
                let p = (a.pan_raw as f32 / 500.0).clamp(-1.0, 1.0);
                let pan = [1.0 - p.max(0.0), 1.0 + p.min(0.0)];
                (Arc::clone(&a.pcm), Arc::clone(&a.pcm), pan, true)
            };
            consumed[i] = true;

            let onset_rms = measure_onset_rms_slices(&left, &right, a.sample_rate);
            let treble_ratio = measure_onset_treble_ratio_slices(&left, &right, a.sample_rate);
            let sustain_loop = if a.native_loop.is_none() {
                SustainLoop::analyze_slices(&left, &right, a.root, a.sample_rate, source_is_mono)
            } else {
                None
            };

            regions.push(Sf2Region {
                key_low: a.key_low,
                key_high: a.key_high,
                vel_low: a.vel_low,
                vel_high: a.vel_high,
                root: a.root,
                sample_rate: a.sample_rate,
                tune_cents: a.tune_cents,
                gain: a.gain,
                pan,
                onset_rms,
                treble_ratio,
                native_loop: a.native_loop,
                decay_db_per_sec: a.decay_db_per_sec,
                release_seconds: a.release_seconds,
                sustain_loop,
                soft_partner: None,
                left,
                right,
            });
        }

        let mut key_lookup: [Vec<usize>; 128] = array::from_fn(|_| Vec::new());
        for (idx, region) in regions.iter().enumerate() {
            for key in region.key_low..=region.key_high {
                key_lookup[usize::from(key)].push(idx);
            }
        }

        // Precompute optional acoustic Soft layer substitutions for multi-velocity
        // SoundFonts (e.g. Salamander SF2) completely offline during load.
        let multi_velocity = precompute_soft_partners(&mut regions);

        let nominal_rate = regions
            .first()
            .map_or(44_100, |region| region.sample_rate);
        let display_name = if preset.name.is_empty() {
            bank_title
        } else {
            preset.name.clone()
        };
        let variant = format!("SF2 {}:{}", preset.bank, preset.preset);

        Ok(Self {
            name: display_name,
            variant,
            sample_rate: nominal_rate,
            regions,
            key_lookup,
            multi_velocity,
        })
    }
}

impl SampleBank for Sf2Bank {
    fn name(&self) -> &str {
        &self.name
    }

    fn variant(&self) -> &str {
        &self.variant
    }

    fn format(&self) -> BankFormat {
        BankFormat::Sf2
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn damper_top(&self) -> u8 {
        // Acoustic piano standard: top treble notes above E6 ring freely,
        // while keeping normal damping up to MIDI 90 (F#6).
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
        if key > 127 || role != SampleRole::Attack {
            return false;
        }
        !self.key_lookup[usize::from(key)].is_empty()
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
        if key > 127 || velocity == 0 || role != SampleRole::Attack || out.is_empty() {
            return 0;
        }
        let candidates = &self.key_lookup[usize::from(key)];
        if candidates.is_empty() {
            return 0;
        }
        let mut count = 0;
        let effective_vel = match mode {
            VelocityMode::Distributed => velocity,
            VelocityMode::FixedLayer(layer) => 127_u8.saturating_sub(layer.min(126)),
        };
        for &region_idx in candidates {
            let region = &self.regions[region_idx];
            if effective_vel < region.vel_low || effective_vel > region.vel_high {
                continue;
            }
            if count >= out.len() {
                break;
            }
            let selection = if acoustic_soft && matches!(mode, VelocityMode::Distributed) {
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
        // Fallback if a SoundFont has a gap in velocity ranges: pick nearest region.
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

struct SoftSnapshot {
    key_low: u8,
    key_high: u8,
    vel_low: u8,
    vel_high: u8,
    pan: [f32; 2],
    treble_ratio: f32,
    onset_rms: f32,
}

fn precompute_soft_partners(regions: &mut [Sf2Region]) -> bool {
    let mut has_multi_vel = false;
    let snapshots: Vec<SoftSnapshot> = regions
        .iter()
        .map(|r| SoftSnapshot {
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
        let mut softer_candidates: Vec<usize> = snapshots
            .iter()
            .enumerate()
            .filter(|&(j, other)| {
                j != i
                    && other.key_low <= cur.key_high
                    && other.key_high >= cur.key_low
                    && other.vel_high < cur.vel_low
                    && (other.pan[0] - cur.pan[0]).abs() < 0.05
                    && (other.pan[1] - cur.pan[1]).abs() < 0.05
            })
            .map(|(j, _)| j)
            .collect();
        if !softer_candidates.is_empty() {
            has_multi_vel = true;
        }
        if cur.treble_ratio < 1e-8 || softer_candidates.is_empty() {
            continue;
        }
        // Sort from closest softer velocity band downward; inspect at most 2 steps.
        softer_candidates.sort_by(|&a, &b| snapshots[b].vel_high.cmp(&snapshots[a].vel_high));
        let mut best_score = f32::INFINITY;
        let mut best_choice = None;
        for (offset, &cand) in softer_candidates.iter().take(2).enumerate() {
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
// SoundFont 2.01 binary RIFF / sfbk parser helpers
// ---------------------------------------------------------------------------

const GEN_START_ADDRS_OFFSET: u16 = 0;
const GEN_END_ADDRS_OFFSET: u16 = 1;
const GEN_STARTLOOP_ADDRS_OFFSET: u16 = 2;
const GEN_ENDLOOP_ADDRS_OFFSET: u16 = 3;
const GEN_START_ADDRS_COARSE: u16 = 4;
const GEN_END_ADDRS_COARSE: u16 = 12;
const GEN_PAN: u16 = 17;
const GEN_DECAY_VOL_ENV: u16 = 36;
const GEN_SUSTAIN_VOL_ENV: u16 = 37;
const GEN_RELEASE_VOL_ENV: u16 = 38;
const GEN_INSTRUMENT: u16 = 41;
const GEN_KEY_RANGE: u16 = 43;
const GEN_VEL_RANGE: u16 = 44;
const GEN_STARTLOOP_ADDRS_COARSE: u16 = 45;
const GEN_INITIAL_ATTENUATION: u16 = 48;
const GEN_ENDLOOP_ADDRS_COARSE: u16 = 50;
const GEN_COARSE_TUNE: u16 = 51;
const GEN_FINE_TUNE: u16 = 52;
const GEN_SAMPLE_ID: u16 = 53;
const GEN_SAMPLE_MODES: u16 = 54;
const GEN_OVERRIDING_ROOT_KEY: u16 = 58;

struct RiffSections {
    info: HashMap<[u8; 4], (usize, usize)>,
    sdta: HashMap<[u8; 4], (usize, usize)>,
    pdta: HashMap<[u8; 4], (usize, usize)>,
}

struct Phdr {
    name: String,
    preset: u16,
    bank: u16,
    bag_idx: usize,
}

struct Inst {
    bag_idx: usize,
}

struct Shdr {
    start: u32,
    end: u32,
    start_loop: u32,
    end_loop: u32,
    sample_rate: u32,
    original_pitch: u8,
    pitch_correction: i8,
    sample_link: u16,
    sample_type: u16,
}

struct RawSf2Region {
    inst_id: usize,
    sample_id: usize,
    sample_link: usize,
    sample_type: u16,
    key_low: u8,
    key_high: u8,
    vel_low: u8,
    vel_high: u8,
    root: u8,
    sample_rate: u32,
    tune_cents: f64,
    gain: f32,
    pan_raw: i32,
    native_loop: Option<(usize, usize)>,
    decay_db_per_sec: f32,
    release_seconds: Option<f32>,
    pcm: Arc<[i16]>,
}

fn read_u16_le(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn read_u32_le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_zstr(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    raw[..end]
        .iter()
        .map(|&b| b as char)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn as_i16(value: Option<u16>) -> i16 {
    value.map_or(0, |v| v as i16)
}

fn as_i16_default(value: Option<u16>, default: i16) -> i16 {
    value.map_or(default, |v| v as i16)
}

fn unpack_range(value: Option<u16>) -> (u8, u8) {
    match value {
        Some(v) => ((v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8),
        None => (0, 127),
    }
}

fn intersect_ranges(bounds: [(u8, u8); 4]) -> (u8, u8) {
    let mut low = 0_u8;
    let mut high = 127_u8;
    for (lo, hi) in bounds {
        low = low.max(lo);
        high = high.min(hi.min(127));
    }
    (low, high)
}

fn parse_riff_chunks(
    bytes: &[u8],
    first: usize,
    end: usize,
) -> EngineResult<Vec<([u8; 4], usize, usize)>> {
    let mut out = Vec::new();
    let mut at = first;
    while at + 8 <= end {
        let tag: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
        let size = read_u32_le(bytes, at + 4) as usize;
        let start = at + 8;
        let stop = start
            .checked_add(size)
            .filter(|&offset| offset <= end)
            .ok_or_else(|| format!("SF2 truncated chunk {:?}", String::from_utf8_lossy(&tag)))?;
        out.push((tag, start, stop));
        at = stop
            .checked_add(size & 1)
            .ok_or("SF2 chunk offset overflow")?;
    }
    Ok(out)
}

fn parse_riff_sections(bytes: &[u8]) -> EngineResult<RiffSections> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"sfbk" {
        return Err("File is not a valid SoundFont 2 (RIFF/sfbk) container".into());
    }
    let declared = read_u32_le(bytes, 4) as usize;
    let end = declared
        .checked_add(8)
        .filter(|&size| size <= bytes.len())
        .ok_or("SoundFont 2 RIFF size exceeds file length")?;

    let mut info = None;
    let mut sdta = None;
    let mut pdta = None;

    for (tag, start, stop) in parse_riff_chunks(bytes, 12, end)? {
        if &tag != b"LIST" || start + 4 > stop {
            continue;
        }
        let list_type: [u8; 4] = bytes[start..start + 4].try_into().unwrap();
        let mut sub = HashMap::new();
        for (sub_tag, sub_start, sub_stop) in parse_riff_chunks(bytes, start + 4, stop)? {
            sub.insert(sub_tag, (sub_start, sub_stop));
        }
        match &list_type {
            b"INFO" => info = Some(sub),
            b"sdta" => sdta = Some(sub),
            b"pdta" => pdta = Some(sub),
            _ => {}
        }
    }

    Ok(RiffSections {
        info: info.unwrap_or_default(),
        sdta: sdta.ok_or("SoundFont 2 missing sdta LIST section")?,
        pdta: pdta.ok_or("SoundFont 2 missing pdta LIST section")?,
    })
}

fn parse_phdrs(bytes: &[u8], (start, end): (usize, usize)) -> EngineResult<Vec<Phdr>> {
    const RECORD: usize = 38;
    if !(end - start).is_multiple_of(RECORD) {
        return Err("SF2 invalid phdr record size".into());
    }
    let mut out = Vec::with_capacity((end - start) / RECORD);
    for chunk in bytes[start..end].as_chunks::<RECORD>().0 {
        out.push(Phdr {
            name: read_zstr(&chunk[0..20]),
            preset: read_u16_le(chunk, 20),
            bank: read_u16_le(chunk, 22),
            bag_idx: usize::from(read_u16_le(chunk, 24)),
        });
    }
    Ok(out)
}

fn parse_bags(bytes: &[u8], (start, end): (usize, usize)) -> EngineResult<Vec<usize>> {
    const RECORD: usize = 4;
    if !(end - start).is_multiple_of(RECORD) {
        return Err("SF2 invalid bag record size".into());
    }
    Ok(bytes[start..end]
        .as_chunks::<RECORD>()
        .0
        .iter()
        .map(|chunk| usize::from(read_u16_le(chunk, 0)))
        .collect())
}

fn parse_gens(bytes: &[u8], (start, end): (usize, usize)) -> EngineResult<Vec<(u16, u16)>> {
    const RECORD: usize = 4;
    if !(end - start).is_multiple_of(RECORD) {
        return Err("SF2 invalid gen record size".into());
    }
    Ok(bytes[start..end]
        .as_chunks::<RECORD>()
        .0
        .iter()
        .map(|chunk| (read_u16_le(chunk, 0), read_u16_le(chunk, 2)))
        .collect())
}

fn parse_insts(bytes: &[u8], (start, end): (usize, usize)) -> EngineResult<Vec<Inst>> {
    const RECORD: usize = 22;
    if !(end - start).is_multiple_of(RECORD) {
        return Err("SF2 invalid inst record size".into());
    }
    Ok(bytes[start..end]
        .as_chunks::<RECORD>()
        .0
        .iter()
        .map(|chunk| Inst {
            bag_idx: usize::from(read_u16_le(chunk, 20)),
        })
        .collect())
}

fn parse_shdrs(bytes: &[u8], (start, end): (usize, usize)) -> EngineResult<Vec<Shdr>> {
    const RECORD: usize = 46;
    if !(end - start).is_multiple_of(RECORD) {
        return Err("SF2 invalid shdr record size".into());
    }
    Ok(bytes[start..end]
        .as_chunks::<RECORD>()
        .0
        .iter()
        .map(|chunk| Shdr {
            start: read_u32_le(chunk, 20),
            end: read_u32_le(chunk, 24),
            start_loop: read_u32_le(chunk, 28),
            end_loop: read_u32_le(chunk, 32),
            sample_rate: read_u32_le(chunk, 36),
            original_pitch: chunk[40],
            pitch_correction: chunk[41] as i8,
            sample_link: read_u16_le(chunk, 42),
            sample_type: read_u16_le(chunk, 44),
        })
        .collect())
}

fn collect_zones(
    bags: &[usize],
    gens: &[(u16, u16)],
    first_bag: usize,
    last_bag: usize,
) -> EngineResult<Vec<HashMap<u16, u16>>> {
    if first_bag > last_bag || last_bag >= bags.len() {
        return Err("SF2 bag index out of bounds".into());
    }
    let mut zones = Vec::with_capacity(last_bag - first_bag);
    for bag_idx in first_bag..last_bag {
        let g_start = bags[bag_idx];
        let g_end = bags[bag_idx + 1];
        if g_start > g_end || g_end > gens.len() {
            return Err("SF2 generator index out of bounds".into());
        }
        let mut map = HashMap::with_capacity(g_end - g_start);
        for &(op, val) in &gens[g_start..g_end] {
            map.insert(op, val);
        }
        zones.push(map);
    }
    Ok(zones)
}

fn select_preset_index(
    presets: &[Phdr],
    requested: Option<(u16, u16)>,
) -> EngineResult<usize> {
    if let Some((bank, prog)) = requested {
        return presets
            .iter()
            .position(|entry| entry.bank == bank && entry.preset == prog)
            .ok_or_else(|| format!("SF2 preset {bank}:{prog} not found").into());
    }
    // 1. Prefer GM Bank 0, Program 0 (Acoustic Grand Piano).
    if let Some(idx) = presets
        .iter()
        .position(|entry| entry.bank == 0 && entry.preset == 0)
    {
        return Ok(idx);
    }
    // 2. Otherwise pick the lowest melodic preset (bank < 128, skipping percussion).
    if let Some((idx, _)) = presets
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.bank < 128)
        .min_by_key(|(_, entry)| (entry.bank, entry.preset))
    {
        return Ok(idx);
    }
    // 3. Fallback to the first preset in the file.
    Ok(0)
}

#[cfg(test)]
pub(crate) mod test_builder {
    //! Deterministic in-memory SoundFont 2 builder for reproducible unit tests
    //! without external binary fixtures.

    #[derive(Clone)]
    pub(crate) struct TestSf2Sample {
        pub name: &'static str,
        pub pcm: Vec<i16>,
        pub sample_rate: u32,
        pub original_pitch: u8,
        pub pitch_correction: i8,
        pub loop_start: u32,
        pub loop_end: u32,
        pub sample_link: u16,
        pub sample_type: u16,
    }

    #[derive(Clone)]
    pub(crate) struct TestSf2Zone {
        pub sample_id: u16,
        pub key_range: Option<(u8, u8)>,
        pub vel_range: Option<(u8, u8)>,
        pub pan: Option<i16>,
        pub attenuation_cb: Option<i16>,
        pub sample_modes: Option<u16>,
        pub decay_tc: Option<i16>,
        pub sustain_cb: Option<i16>,
        pub release_tc: Option<i16>,
        pub overriding_root: Option<u8>,
    }

    pub(crate) struct TestSf2Preset {
        pub name: &'static str,
        pub bank: u16,
        pub program: u16,
        pub zones: Vec<TestSf2Zone>,
    }

    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
    }

    fn push_list(out: &mut Vec<u8>, list_type: &[u8; 4], body: &[u8]) {
        let mut payload = Vec::with_capacity(4 + body.len());
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(body);
        push_chunk(out, b"LIST", &payload);
    }

    fn push_name20(out: &mut Vec<u8>, text: &str) {
        let mut buf = [0u8; 20];
        let src = text.as_bytes();
        let len = src.len().min(19);
        buf[..len].copy_from_slice(&src[..len]);
        out.extend_from_slice(&buf);
    }

    pub(crate) fn build_sf2(
        bank_name: &str,
        samples: &[TestSf2Sample],
        presets: &[TestSf2Preset],
    ) -> Vec<u8> {
        let mut info_body = Vec::new();
        push_chunk(&mut info_body, b"ifil", &[2, 0, 1, 0]);
        let mut inam = bank_name.as_bytes().to_vec();
        inam.push(0);
        push_chunk(&mut info_body, b"INAM", &inam);

        let mut smpl_bytes = Vec::new();
        let mut shdr_bytes = Vec::new();
        let mut frame_cursor = 0u32;
        for sample in samples {
            let start = frame_cursor;
            for &s in &sample.pcm {
                smpl_bytes.extend_from_slice(&s.to_le_bytes());
            }
            let end = start + sample.pcm.len() as u32;
            // SF2 2.01 requires 46 zero samples of trailing padding after each sample.
            for _ in 0..46 {
                smpl_bytes.extend_from_slice(&0i16.to_le_bytes());
            }
            frame_cursor = end + 46;

            push_name20(&mut shdr_bytes, sample.name);
            shdr_bytes.extend_from_slice(&start.to_le_bytes());
            shdr_bytes.extend_from_slice(&end.to_le_bytes());
            shdr_bytes.extend_from_slice(&(start + sample.loop_start).to_le_bytes());
            shdr_bytes.extend_from_slice(&(start + sample.loop_end).to_le_bytes());
            shdr_bytes.extend_from_slice(&sample.sample_rate.to_le_bytes());
            shdr_bytes.push(sample.original_pitch);
            shdr_bytes.push(sample.pitch_correction as u8);
            shdr_bytes.extend_from_slice(&sample.sample_link.to_le_bytes());
            shdr_bytes.extend_from_slice(&sample.sample_type.to_le_bytes());
        }
        // Terminal EOS sample header.
        push_name20(&mut shdr_bytes, "EOS");
        shdr_bytes.extend_from_slice(&[0u8; 26]);

        let mut sdta_body = Vec::new();
        push_chunk(&mut sdta_body, b"smpl", &smpl_bytes);

        let mut phdr_bytes = Vec::new();
        let mut pbag_bytes = Vec::new();
        let mut pgen_bytes = Vec::new();
        let mut inst_bytes = Vec::new();
        let mut ibag_bytes = Vec::new();
        let mut igen_bytes = Vec::new();

        let mut pbag_idx = 0u16;
        let mut pgen_idx = 0u16;
        let mut ibag_idx = 0u16;
        let mut igen_idx = 0u16;

        for (inst_id, preset) in presets.iter().enumerate() {
            push_name20(&mut phdr_bytes, preset.name);
            phdr_bytes.extend_from_slice(&preset.program.to_le_bytes());
            phdr_bytes.extend_from_slice(&preset.bank.to_le_bytes());
            phdr_bytes.extend_from_slice(&pbag_idx.to_le_bytes());
            phdr_bytes.extend_from_slice(&[0u8; 12]);

            // One preset bag pointing to instrument `inst_id`.
            pbag_bytes.extend_from_slice(&pgen_idx.to_le_bytes());
            pbag_bytes.extend_from_slice(&0u16.to_le_bytes());
            pbag_idx += 1;

            pgen_bytes.extend_from_slice(&41u16.to_le_bytes());
            pgen_bytes.extend_from_slice(&(inst_id as u16).to_le_bytes());
            pgen_idx += 1;

            push_name20(&mut inst_bytes, preset.name);
            inst_bytes.extend_from_slice(&ibag_idx.to_le_bytes());

            for zone in &preset.zones {
                ibag_bytes.extend_from_slice(&igen_idx.to_le_bytes());
                ibag_bytes.extend_from_slice(&0u16.to_le_bytes());
                ibag_idx += 1;

                let mut push_gen = |op: u16, val: u16| {
                    igen_bytes.extend_from_slice(&op.to_le_bytes());
                    igen_bytes.extend_from_slice(&val.to_le_bytes());
                    igen_idx += 1;
                };
                if let Some((lo, hi)) = zone.key_range {
                    push_gen(43, u16::from(lo) | (u16::from(hi) << 8));
                }
                if let Some((lo, hi)) = zone.vel_range {
                    push_gen(44, u16::from(lo) | (u16::from(hi) << 8));
                }
                if let Some(pan) = zone.pan {
                    push_gen(17, pan as u16);
                }
                if let Some(atten) = zone.attenuation_cb {
                    push_gen(48, atten as u16);
                }
                if let Some(modes) = zone.sample_modes {
                    push_gen(54, modes);
                }
                if let Some(decay) = zone.decay_tc {
                    push_gen(36, decay as u16);
                }
                if let Some(sustain) = zone.sustain_cb {
                    push_gen(37, sustain as u16);
                }
                if let Some(release) = zone.release_tc {
                    push_gen(38, release as u16);
                }
                if let Some(root) = zone.overriding_root {
                    push_gen(58, u16::from(root));
                }
                // SampleID must be the last generator in an instrument zone.
                push_gen(53, zone.sample_id);
            }
        }
        // Terminal EOP / EOI / bags / gens.
        push_name20(&mut phdr_bytes, "EOP");
        phdr_bytes.extend_from_slice(&0u16.to_le_bytes());
        phdr_bytes.extend_from_slice(&0u16.to_le_bytes());
        phdr_bytes.extend_from_slice(&pbag_idx.to_le_bytes());
        phdr_bytes.extend_from_slice(&[0u8; 12]);

        pbag_bytes.extend_from_slice(&pgen_idx.to_le_bytes());
        pbag_bytes.extend_from_slice(&0u16.to_le_bytes());
        pgen_bytes.extend_from_slice(&[0u8; 4]);

        push_name20(&mut inst_bytes, "EOI");
        inst_bytes.extend_from_slice(&ibag_idx.to_le_bytes());

        ibag_bytes.extend_from_slice(&igen_idx.to_le_bytes());
        ibag_bytes.extend_from_slice(&0u16.to_le_bytes());
        igen_bytes.extend_from_slice(&[0u8; 4]);

        let mut pdta_body = Vec::new();
        push_chunk(&mut pdta_body, b"phdr", &phdr_bytes);
        push_chunk(&mut pdta_body, b"pbag", &pbag_bytes);
        push_chunk(&mut pdta_body, b"pmod", &[0u8; 10]);
        push_chunk(&mut pdta_body, b"pgen", &pgen_bytes);
        push_chunk(&mut pdta_body, b"inst", &inst_bytes);
        push_chunk(&mut pdta_body, b"ibag", &ibag_bytes);
        push_chunk(&mut pdta_body, b"imod", &[0u8; 10]);
        push_chunk(&mut pdta_body, b"igen", &igen_bytes);
        push_chunk(&mut pdta_body, b"shdr", &shdr_bytes);

        let mut sfbk_body = Vec::new();
        sfbk_body.extend_from_slice(b"sfbk");
        push_list(&mut sfbk_body, b"INFO", &info_body);
        push_list(&mut sfbk_body, b"sdta", &sdta_body);
        push_list(&mut sfbk_body, b"pdta", &pdta_body);

        let mut riff = Vec::with_capacity(8 + sfbk_body.len());
        push_chunk(&mut riff, b"RIFF", &sfbk_body);
        riff
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Engine;
    use test_builder::{TestSf2Preset, TestSf2Sample, TestSf2Zone, build_sf2};

    fn sine_pcm(rate: u32, freq_hz: f64, frames: usize, amp: f64) -> Vec<i16> {
        (0..frames)
            .map(|i| {
                let phase = std::f64::consts::TAU * freq_hz * i as f64 / f64::from(rate);
                (phase.sin() * amp * 32767.0) as i16
            })
            .collect()
    }

    #[test]
    fn parses_synthetic_gm_sf2_prefers_piano_pairs_stereo_and_renders() {
        let rate = 44_100;
        let frames = 8_000;
        let left_pcm = sine_pcm(rate, 261.625565, frames, 0.5);
        let right_pcm = sine_pcm(rate, 261.625565, frames, 0.25);
        let ep_pcm = sine_pcm(rate, 523.25113, frames, 0.4);

        let sf2 = build_sf2(
            "Open Piano Test",
            &[
                TestSf2Sample {
                    name: "C4_L",
                    pcm: left_pcm,
                    sample_rate: rate,
                    original_pitch: 60,
                    pitch_correction: 0,
                    loop_start: 0,
                    loop_end: 0,
                    sample_link: 1,
                    sample_type: 4, // leftSample
                },
                TestSf2Sample {
                    name: "C4_R",
                    pcm: right_pcm,
                    sample_rate: rate,
                    original_pitch: 60,
                    pitch_correction: 0,
                    loop_start: 0,
                    loop_end: 0,
                    sample_link: 0,
                    sample_type: 2, // rightSample
                },
                TestSf2Sample {
                    name: "EP_C4",
                    pcm: ep_pcm,
                    sample_rate: rate,
                    original_pitch: 60,
                    pitch_correction: 0,
                    loop_start: 0,
                    loop_end: 0,
                    sample_link: 0,
                    sample_type: 1, // monoSample
                },
            ],
            &[
                // Intentionally place program 4 BEFORE program 0 to verify GM 0:0 priority.
                TestSf2Preset {
                    name: "Electric Piano 1",
                    bank: 0,
                    program: 4,
                    zones: vec![TestSf2Zone {
                        sample_id: 2,
                        key_range: Some((0, 127)),
                        vel_range: Some((0, 127)),
                        pan: None,
                        attenuation_cb: None,
                        sample_modes: None,
                        decay_tc: None,
                        sustain_cb: None,
                        release_tc: Some(-1200),
                        overriding_root: None,
                    }],
                },
                TestSf2Preset {
                    name: "Acoustic Grand",
                    bank: 0,
                    program: 0,
                    zones: vec![
                        TestSf2Zone {
                            sample_id: 0,
                            key_range: Some((48, 72)),
                            vel_range: Some((1, 127)),
                            pan: Some(-500),
                            attenuation_cb: None,
                            sample_modes: None,
                            decay_tc: None,
                            sustain_cb: None,
                            release_tc: Some(-1200),
                            overriding_root: None,
                        },
                        TestSf2Zone {
                            sample_id: 1,
                            key_range: Some((48, 72)),
                            vel_range: Some((1, 127)),
                            pan: Some(500),
                            attenuation_cb: None,
                            sample_modes: None,
                            decay_tc: None,
                            sustain_cb: None,
                            release_tc: Some(-1200),
                            overriding_root: None,
                        },
                    ],
                },
            ],
        );

        let presets = list_presets_from_bytes(&sf2).unwrap();
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name, "Electric Piano 1");
        assert_eq!(presets[1].name, "Acoustic Grand");

        let grand = Arc::new(Sf2Bank::from_bytes(&sf2, None, "fallback").unwrap());
        assert_eq!(grand.name(), "Acoustic Grand");
        assert_eq!(grand.format(), BankFormat::Sf2);
        // L/R linked samples must coalesce into a single stereo region!
        assert_eq!(grand.sample_count(), 1);
        let mut engine = Engine::from_bank(grand, 48_000.0);
        engine.note_on(60, 127);
        assert_eq!(engine.active_voices(), 1);
        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;
        for _ in 0..2_048 {
            let [l, r] = engine.render_frame();
            assert!(l.is_finite() && r.is_finite());
            peak_l = peak_l.max(l.abs());
            peak_r = peak_r.max(r.abs());
        }
        assert!(peak_l > 0.35, "left channel too quiet: {peak_l}");
        assert!(peak_r > 0.15 && peak_r < peak_l * 0.7, "stereo field lost: L={peak_l} R={peak_r}");

        // Explicit preset selection (0:4 Electric Piano 1) loads the mono EP.
        let ep = Arc::new(Sf2Bank::from_bytes(&sf2, Some((0, 4)), "fallback").unwrap());
        assert_eq!(ep.name(), "Electric Piano 1");
        let mut ep_engine = Engine::from_bank(ep, 48_000.0);
        ep_engine.note_on(60, 100);
        for _ in 0..512 {
            let [l, r] = ep_engine.render_frame();
            assert!((l - r).abs() < 1e-6, "mono sample should stay centered");
        }
    }

    #[test]
    fn looped_sf2_with_volume_decay_sustains_and_decays_naturally() {
        let rate = 44_100;
        let frames = 4_000;
        let sf2 = build_sf2(
            "Looped GM Piano",
            &[TestSf2Sample {
                name: "C4_Loop",
                pcm: sine_pcm(rate, 261.625565, frames, 0.6),
                sample_rate: rate,
                original_pitch: 60,
                pitch_correction: 0,
                loop_start: 1_000,
                loop_end: 3_000,
                sample_link: 0,
                sample_type: 1,
            }],
            &[TestSf2Preset {
                name: "Looped Piano",
                bank: 0,
                program: 0,
                zones: vec![TestSf2Zone {
                    sample_id: 0,
                    key_range: Some((0, 127)),
                    vel_range: Some((1, 127)),
                    pan: None,
                    attenuation_cb: None,
                    sample_modes: Some(1), // continuous loop
                    decay_tc: Some(2_400), // 4s to drop 100 dB -> 25 dB/sec
                    sustain_cb: Some(1000),
                    release_tc: Some(-2400), // 0.25s release
                    overriding_root: None,
                }],
            }],
        );
        let bank = Arc::new(Sf2Bank::from_bytes(&sf2, None, "loop").unwrap());
        let mut engine = Engine::from_bank(bank, 44_100.0);
        engine.note_on(60, 127);
        let mut early_energy = 0.0_f64;
        let mut late_energy = 0.0_f64;
        for frame in 0..44_100 {
            let [l, _] = engine.render_frame();
            assert!(l.is_finite());
            if (2_000..4_000).contains(&frame) {
                early_energy += f64::from(l * l);
            } else if (36_000..38_000).contains(&frame) {
                late_energy += f64::from(l * l);
            }
        }
        assert!(early_energy > 10.0, "looped voice should produce sound");
        assert!(late_energy > 0.001, "looped voice should continue past 4000 source frames");
        assert!(late_energy < early_energy * 0.25, "decayVolEnv must decay looped tail: early={early_energy} late={late_energy}");

        // Release fades cleanly to zero voices.
        engine.note_off(60);
        for _ in 0..22_050 {
            engine.render_frame();
        }
        assert_eq!(engine.active_voices(), 0);
    }

    #[test]
    fn rejects_invalid_or_truncated_sf2_containers() {
        assert!(Sf2Bank::from_bytes(b"not a soundfont", None, "bad").is_err());
        assert!(list_presets_from_bytes(b"RIFF\x04\x00\x00\x00WAVE").is_err());
        assert!(parse_preset_selector("0:4") == Some((0, 4)));
        assert!(parse_preset_selector("5") == Some((0, 5)));
        assert!(parse_preset_selector("").is_none());
    }
}

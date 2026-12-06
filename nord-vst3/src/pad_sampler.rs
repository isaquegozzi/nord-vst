//! Sample-based PAD rack for user-owned NSMP4 samples and converted SF2/SFZ bells.
//!
//! `load` is a non-realtime operation: it validates the container, resolves its
//! keyboard zones, and decodes every stroke. MIDI and `render_frame` use only
//! preallocated state and decoded PCM, and never access disk or allocate.
//!
//! The Nord-format crate implements the community-researched NSMP v4 codec;
//! sample files themselves are installed separately by their owner.

use nord_format::formats::nsmp::codec;
use nord_format::{Entity, Sample};
use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::Arc;

const VOICE_COUNT: usize = 64;
const MIN_RELEASE_SECONDS: f32 = 0.005;
const CHOKE_FADE_SECONDS: f32 = 0.012;
const MAX_ENVELOPE_SECONDS: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PadKind {
    Warm1 = 0,
    SuperM = 1,
    Bells = 2,
    BellsClassic = 3,
    Ambiance1 = 4,
    BlackUpright = 5,
    HammondOrgan = 6,
}

impl PadKind {
    pub const ALL: [PadKind; 7] = [
        PadKind::Warm1,
        PadKind::SuperM,
        PadKind::Bells,
        PadKind::BellsClassic,
        PadKind::Ambiance1,
        PadKind::BlackUpright,
        PadKind::HammondOrgan,
    ];

    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::SuperM,
            2 => Self::Bells,
            3 => Self::BellsClassic,
            4 => Self::Ambiance1,
            5 => Self::BlackUpright,
            6 => Self::HammondOrgan,
            _ => Self::Warm1,
        }
    }

    pub const fn filename(self) -> &'static str {
        match self {
            Self::Warm1 => "Warm Pad 1_NLA1 CL 4.1.nsmp4",
            Self::SuperM => "Super M Pad_CL 4.1.nsmp4",
            Self::Bells => "bells-sf2/Fantasia-Bells-Premium.sfz",
            Self::BellsClassic => "bells-sf2/Fantasia-Bells-Classic.sfz",
            Self::Ambiance1 => "sf2-extra/Ambiance-1-Pad.sfz",
            Self::BlackUpright => "sf2-extra/Nord-Black-Upright.sfz",
            Self::HammondOrgan => "sf2-extra/Hammond-Organ.sfz",
        }
    }
}

/// Retain original PCM16 samples at their on-disk width. Converting hundreds
/// of Black Upright samples to duplicated stereo f32 used ~4x its SF2 size,
/// which is prohibitive on older Windows hosts with 2–3 GB of RAM.
enum SampleFrames {
    FloatStereo(Vec<[f32; 2]>),
    Pcm16Mono(Vec<i16>),
    Pcm16Stereo(Vec<[i16; 2]>),
}

impl SampleFrames {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::FloatStereo(frames) => frames.len(),
            Self::Pcm16Mono(frames) => frames.len(),
            Self::Pcm16Stereo(frames) => frames.len(),
        }
    }

    #[inline]
    fn frame(&self, index: usize) -> [f32; 2] {
        match self {
            Self::FloatStereo(frames) => frames[index],
            Self::Pcm16Mono(frames) => {
                let sample = f32::from(frames[index]) * (1.0 / 32768.0);
                [sample, sample]
            }
            Self::Pcm16Stereo(frames) => {
                let sample = frames[index];
                [
                    f32::from(sample[0]) * (1.0 / 32768.0),
                    f32::from(sample[1]) * (1.0 / 32768.0),
                ]
            }
        }
    }
}

struct Zone {
    low_note: u8,
    top_note: u8,
    root_key: u8,
    velocity_low: u8,
    velocity_high: u8,
    gain: f32,
    /// Per-channel pan is applied during rendering so multiple regions can
    /// share one immutable sample without copying/rescaling its PCM.
    pan: [f32; 2],
    frames: Arc<SampleFrames>,
    /// A decoded NSMP marker, in audio frames. `None` means one-shot playback.
    loop_start: Option<usize>,
    /// Exclusive loop endpoint; NSMP zones loop to the end of their sample.
    loop_end: Option<usize>,
    /// Frames to overlap at the loop seam, precomputed outside the audio thread.
    crossfade: usize,
    /// Playback increment for MIDI notes 0..127 at the host sample rate.
    steps: [f64; 128],
}

#[derive(Clone, Copy)]
struct Voice {
    zone: usize,
    note: u8,
    position: f64,
    step: f64,
    envelope: f32,
    gain: f32,
    attack_step: f32,
    release_step: f32,
    released: bool,
    key_down: bool,
    active: bool,
    age: u64,
}

impl Voice {
    const EMPTY: Self = Self {
        zone: 0,
        note: 0,
        position: 0.0,
        step: 1.0,
        envelope: 0.0,
        gain: 0.0,
        attack_step: 1.0,
        release_step: 1.0,
        released: false,
        key_down: false,
        active: false,
        age: 0,
    };

    fn release(&mut self, seconds: f32, rate: f32) {
        if !self.active || self.released {
            return;
        }
        self.released = true;
        // Exact finite linear fade from the current envelope, including when a
        // player lifts a key before the attack has finished.
        self.release_step = self.envelope / (seconds * rate).max(1.0);
    }

    fn choke(&mut self, seconds: f32, rate: f32) {
        if !self.active {
            return;
        }
        self.key_down = false;
        if self.envelope <= 0.0 {
            self.active = false;
            return;
        }
        let choke_step = self.envelope / (seconds * rate).max(1.0);
        if self.released {
            // Accelerate longer release tails to the choke ramp without
            // slowing down a voice that is already fading faster.
            self.release_step = self.release_step.max(choke_step);
        } else {
            self.released = true;
            self.release_step = choke_step;
        }
    }
}

pub struct PadEngine {
    zones: Vec<Zone>,
    voices: [Voice; VOICE_COUNT],
    sample_rate: f32,
    attack_seconds: f32,
    release_seconds: f32,
    sustain_down: bool,
    note_age: u64,
    /// SF2 maps combine stereo channels and multiple velocity layers.
    /// NSMP instruments retain single-zone selection.
    layered: bool,
}

impl PadEngine {
    /// Decode the complete instrument on the loader thread, never on the DSP thread.
    pub fn load(path: &Path, sample_rate: f64) -> Result<Self, String> {
        if !sample_rate.is_finite() || !(8_000.0..=384_000.0).contains(&sample_rate) {
            return Err(format!("PAD sample rate is invalid: {sample_rate}"));
        }
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sfz"))
        {
            return Self::load_sfz(path, sample_rate);
        }
        Self::load_nsmp4(path, sample_rate)
    }

    fn load_nsmp4(path: &Path, sample_rate: f64) -> Result<Self, String> {
        let file = nord_format::from_path(path)
            .map_err(|error| format!("Unable to read NSMP4 {}: {error}", path.display()))?;
        let Entity::Sample(Sample::V3(sample)) = file else {
            return Err(format!("{} is not a modern NSMP sample", path.display()));
        };
        let Some(layout) = codec::Layout::from_version(sample.header.version) else {
            return Err(format!(
                "Unsupported NSMP generation {}",
                sample.header.version
            ));
        };
        if layout != codec::Layout::V4 {
            return Err(format!("Expected NSMP4 audio, found {layout:?}"));
        }

        let metadata = sample
            .zones()
            .map_err(|error| format!("NSMP4 keyboard map: {error}"))?;
        if metadata.is_empty() {
            return Err("NSMP4 has no keyboard zones".to_string());
        }
        let mut zones = Vec::with_capacity(metadata.len());
        for (index, mapping) in metadata.iter().enumerate() {
            let (stroke_at, stroke) = sample
                .zone_stream(index)
                .map_err(|error| format!("NSMP4 zone {index} stroke: {error}"))?;

            // The same decoder that reconstructs the authentic audio also tells
            // us the location of the marker within the original stroke.
            let stream = codec::walk(stroke, stroke_at, layout)
                .map_err(|error| format!("NSMP4 zone {index} record: {error:?}"))?;
            let audio = codec::decode(stroke, stroke_at, layout)
                .map_err(|error| format!("NSMP4 zone {index} decode: {error:?}"))?;
            let channel_count = usize::from(audio.channels);
            if channel_count != 1 && channel_count != 2 {
                return Err(format!("NSMP4 zone {index} has {channel_count} channels"));
            }
            let frames: Vec<[f32; 2]> = audio
                .samples
                .chunks_exact(channel_count)
                .map(|channel| {
                    let left = f32::from(channel[0]) * (1.0 / 32768.0);
                    let right = f32::from(*channel.get(1).unwrap_or(&channel[0])) * (1.0 / 32768.0);
                    [left, right]
                })
                .collect();
            if frames.len() < 2 {
                return Err(format!("NSMP4 zone {index} has insufficient audio"));
            }

            let mark = stream
                .records
                .iter()
                .find(|record| record.mark)
                .map(|record| record.first_field / channel_count);
            // A mark may be absent on one-shot samples or point into a tiny
            // tail. Ignore invalid pointers rather than risking runaway loops.
            let loop_start = mark.filter(|&start| start + 64 < frames.len());
            let crossfade = loop_start.map_or(0, |start| {
                ((codec::FIELD_RATE as usize * 15) / 1_000).min((frames.len() - start) / 4)
            });

            let gain = match codec::zone_gain_db(stroke, layout) {
                Some(db) if db == f32::NEG_INFINITY => 0.0,
                Some(db) if db.is_finite() => 10.0_f32.powf(db.clamp(-100.0, 24.0) / 20.0),
                Some(_) => return Err(format!("NSMP4 zone {index} gain is not finite")),
                None => 1.0,
            };
            let steps = std::array::from_fn(|note| {
                (f64::from(codec::FIELD_RATE) / sample_rate)
                    * 2.0_f64.powf((note as f64 - f64::from(mapping.root_key)) / 12.0)
            });
            let low_note = mapping.low_note.unwrap_or_else(|| {
                metadata
                    .iter()
                    .filter(|zone| zone.top_note < mapping.top_note)
                    .map(|zone| zone.top_note)
                    .max()
                    .map_or(0, |low| low.saturating_add(1))
            });
            if low_note > mapping.top_note {
                return Err(format!("NSMP4 zone {index} has reversed key bounds"));
            }
            let (velocity_low, velocity_high) = mapping
                .velocity
                .map_or((0, 127), |window| (window.low, window.high));
            zones.push(Zone {
                low_note,
                top_note: mapping.top_note,
                root_key: mapping.root_key,
                velocity_low,
                velocity_high,
                gain,
                pan: [1.0, 1.0],
                frames: Arc::new(SampleFrames::FloatStereo(frames)),
                loop_start,
                loop_end: None,
                crossfade,
                steps,
            });
        }
        Ok(Self::new(zones, sample_rate, 1.2, false))
    }

    fn new(zones: Vec<Zone>, sample_rate: f64, release_seconds: f32, layered: bool) -> Self {
        Self {
            zones,
            voices: [Voice::EMPTY; VOICE_COUNT],
            sample_rate: sample_rate as f32,
            attack_seconds: 0.015,
            release_seconds,
            sustain_down: false,
            note_age: 0,
            layered,
        }
    }

    /// A small SFZ subset for converted SoundFonts: PCM WAV, stereo panning,
    /// layered key/velocity regions and sample loops.
    /// No SFZ engine, file access, or sample decoding runs in audio callbacks.
    fn load_sfz(path: &Path, sample_rate: f64) -> Result<Self, String> {
        let script = std::fs::read_to_string(path)
            .map_err(|error| format!("Unable to read bell map {}: {error}", path.display()))?;
        let folder = path.parent().ok_or("SFZ file has no parent folder")?;
        let folder = if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        };
        let canonical_folder = std::fs::canonicalize(folder).map_err(|error| {
            format!(
                "Unable to resolve bell SFZ folder {}: {error}",
                folder.display()
            )
        })?;
        let mut regions = Vec::new();
        let mut current: Option<SfzRegion> = None;
        let mut release_seconds = 1.2;
        for token in script
            .lines()
            .map(|line| line.split("//").next().unwrap_or(""))
            .flat_map(str::split_whitespace)
        {
            match token {
                "<global>" | "<group>" => {
                    if let Some(region) = current.take() {
                        regions.push(region);
                    }
                }
                "<region>" => {
                    if let Some(region) = current.replace(SfzRegion::default()) {
                        regions.push(region);
                    }
                }
                _ => {
                    let Some((key, value)) = token.split_once('=') else {
                        continue;
                    };
                    if key == "ampeg_release" {
                        let seconds: f32 = value.parse().map_err(|_| "Invalid SFZ release")?;
                        if !seconds.is_finite() {
                            return Err("SFZ release must be finite".into());
                        }
                        release_seconds = seconds.clamp(MIN_RELEASE_SECONDS, MAX_ENVELOPE_SECONDS);
                        continue;
                    }
                    let Some(region) = current.as_mut() else {
                        continue;
                    };
                    match key {
                        "lokey" => region.low_note = parse_midi_number(value)?,
                        "hikey" => region.top_note = parse_midi_number(value)?,
                        "lovel" => region.velocity_low = parse_midi_number(value)?,
                        "hivel" => region.velocity_high = parse_midi_number(value)?,
                        "pitch_keycenter" => region.root_key = parse_midi_number(value)?,
                        "sample" => region.sample = Some(value.to_owned()),
                        "pan" => region.pan = parse_sfz_float(value, -100.0, 100.0, key)?,
                        "volume" => region.volume_db = parse_sfz_float(value, -120.0, 24.0, key)?,
                        "tune" => {
                            region.tune_cents = parse_sfz_float(value, -12000.0, 12000.0, key)?
                        }
                        "loop_start" => region.loop_start = Some(parse_sfz_offset(value, key)?),
                        "loop_end" => region.loop_end = Some(parse_sfz_offset(value, key)?),
                        "loop_mode" => match value {
                            "no_loop" | "one_shot" => region.loop_enabled = false,
                            "loop_continuous" | "loop_sustain" => region.loop_enabled = true,
                            _ => return Err(format!("Unsupported SFZ loop mode {value}")),
                        },
                        // Unsupported choices would change which sample should
                        // play; reject them rather than silently misrepresenting it.
                        "lorand" | "hirand" | "seq_length" | "seq_position" => {
                            return Err(format!("Unsupported bell SFZ opcode {key}"));
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some(region) = current {
            regions.push(region);
        }
        if regions.is_empty() {
            return Err("Bell SFZ has no regions".into());
        }
        let mut zones = Vec::with_capacity(regions.len());
        // The SF2 preset may reference the same sample in multiple velocity
        // layers/regions. Decode each WAV only once; all zones borrow its Arc.
        let mut samples: HashMap<String, (Arc<SampleFrames>, u32)> = HashMap::new();
        for (index, region) in regions.into_iter().enumerate() {
            if region.low_note > region.top_note {
                return Err(format!("SFZ region {index} has reversed key bounds"));
            }
            if region.velocity_low > region.velocity_high {
                return Err(format!("SFZ region {index} has reversed velocity bounds"));
            }
            let filename = region
                .sample
                .ok_or_else(|| format!("SFZ region {index} has no sample"))?;
            let relative = Path::new(&filename);
            if !relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
                || !relative
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
            {
                return Err(format!("Unsupported or unsafe bell sample path {filename}"));
            }
            let candidate = canonical_folder.join(relative);
            let canonical_sample = std::fs::canonicalize(&candidate).map_err(|error| {
                format!(
                    "Unable to resolve bell sample {}: {error}",
                    candidate.display()
                )
            })?;
            if !canonical_sample.starts_with(&canonical_folder) {
                return Err(format!(
                    "Bell sample path escapes SFZ folder (symlink violation): {filename}"
                ));
            }
            let (frames, source_rate) = if let Some((frames, rate)) = samples.get(&filename) {
                (Arc::clone(frames), *rate)
            } else {
                let (frames, rate) = read_wav_frames(&canonical_sample)?;
                let frames = Arc::new(frames);
                samples.insert(filename, (Arc::clone(&frames), rate));
                (frames, rate)
            };
            if frames.len() < 2 {
                return Err(format!("SFZ region {index} has insufficient audio"));
            }
            // A shared sample may have different pan/attenuation in different
            // SFZ regions, so apply these scalars only when a voice renders.
            let pan = region.pan * 0.01;
            let gain = 10.0_f32.powf(region.volume_db / 20.0);
            let channel_pan = [1.0 - pan.max(0.0), 1.0 + pan.min(0.0)];
            let (loop_start, loop_end, crossfade) = if region.loop_enabled {
                let start = region
                    .loop_start
                    .ok_or_else(|| format!("SFZ region {index} has no loop_start"))?;
                let end = region
                    .loop_end
                    .ok_or_else(|| format!("SFZ region {index} has no loop_end"))?;
                if end > frames.len() || start + 64 >= end {
                    return Err(format!("SFZ region {index} has invalid loop endpoints"));
                }
                let fade = ((source_rate as usize * 15) / 1000).min((end - start) / 4);
                (Some(start), Some(end), fade)
            } else {
                (None, None, 0)
            };
            let steps = std::array::from_fn(|note| {
                (f64::from(source_rate) / sample_rate)
                    * 2.0_f64.powf(
                        (note as f64 - f64::from(region.root_key)
                            + f64::from(region.tune_cents) / 100.0)
                            / 12.0,
                    )
            });
            zones.push(Zone {
                low_note: region.low_note,
                top_note: region.top_note,
                root_key: region.root_key,
                velocity_low: region.velocity_low,
                velocity_high: region.velocity_high,
                gain,
                pan: channel_pan,
                frames,
                loop_start,
                loop_end,
                crossfade,
                steps,
            });
        }
        Ok(Self::new(zones, sample_rate, release_seconds, true))
    }

    /// Set the envelope durations in seconds; all work is constant time.
    pub fn set_attack_release(&mut self, attack_seconds: f32, release_seconds: f32) {
        if attack_seconds.is_finite() {
            self.attack_seconds = attack_seconds.clamp(0.0, MAX_ENVELOPE_SECONDS);
        }
        if release_seconds.is_finite() {
            self.release_seconds = release_seconds.clamp(MIN_RELEASE_SECONDS, MAX_ENVELOPE_SECONDS);
        }
    }

    pub fn note_on(&mut self, note: u8, velocity: u8) {
        if velocity == 0 {
            self.note_off(note);
            return;
        }
        if note > 127 {
            return;
        }
        let matches = |zone: &Zone| {
            (zone.low_note..=zone.top_note).contains(&note)
                && (zone.velocity_low..=zone.velocity_high).contains(&velocity)
        };
        // All simultaneously valid SF2 zones must sound: the converted stereo
        // pairs occupy separate regions, and layered presets mix instruments.
        // A bounded stack list guarantees no allocation on the audio thread.
        let mut chosen = [0usize; VOICE_COUNT];
        let mut count = 0;
        if self.layered {
            for (index, zone) in self.zones.iter().enumerate() {
                if matches(zone) && count < VOICE_COUNT {
                    chosen[count] = index;
                    count += 1;
                }
            }
        } else if let Some((index, _)) = self
            .zones
            .iter()
            .enumerate()
            .filter(|(_, zone)| matches(zone))
            .min_by_key(|(_, zone)| u8::abs_diff(note, zone.root_key))
        {
            chosen[0] = index;
            count = 1;
        }
        if count == 0 {
            return;
        }
        let velocity_gain = (f32::from(velocity) / 127.0).powf(1.4);
        let attack_step = if self.attack_seconds <= 0.0 {
            1.0
        } else {
            1.0 / (self.attack_seconds * self.sample_rate).max(1.0)
        };
        self.note_age = self.note_age.wrapping_add(1);
        for &zone_index in &chosen[..count] {
            let zone = &self.zones[zone_index];
            // First claim a free slot, then the quietest released or oldest
            // voice. Both selection and storage are fixed-size operations.
            let slot = self
                .voices
                .iter()
                .position(|voice| !voice.active)
                .or_else(|| {
                    self.voices
                        .iter()
                        .enumerate()
                        .filter(|(_, voice)| voice.released)
                        .min_by(|(_, a), (_, b)| {
                            a.envelope.total_cmp(&b.envelope).then(a.age.cmp(&b.age))
                        })
                        .map(|(index, _)| index)
                })
                .unwrap_or_else(|| {
                    self.voices
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, voice)| voice.age)
                        .map(|(index, _)| index)
                        .unwrap_or(0)
                });
            self.voices[slot] = Voice {
                zone: zone_index,
                note,
                position: 0.0,
                step: zone.steps[usize::from(note)],
                envelope: 0.0,
                gain: velocity_gain * zone.gain,
                attack_step,
                release_step: 0.0,
                released: false,
                key_down: true,
                active: true,
                age: self.note_age,
            };
        }
    }

    pub fn note_off(&mut self, note: u8) {
        for voice in &mut self.voices {
            if voice.active && voice.note == note && voice.key_down {
                voice.key_down = false;
                if !self.sustain_down {
                    voice.release(self.release_seconds, self.sample_rate);
                }
            }
        }
    }

    pub fn choke_note(&mut self, note: u8) {
        for voice in &mut self.voices {
            if voice.note == note {
                voice.choke(CHOKE_FADE_SECONDS, self.sample_rate);
            }
        }
    }

    pub fn set_sustain_position(&mut self, value: u8) {
        let down = value >= 64;
        if self.sustain_down && !down {
            for voice in &mut self.voices {
                if voice.active && !voice.key_down {
                    voice.release(self.release_seconds, self.sample_rate);
                }
            }
        }
        self.sustain_down = down;
    }

    pub fn all_notes_off(&mut self) {
        self.voices.fill(Voice::EMPTY);
        self.sustain_down = false;
    }

    /// One stereo output frame, bounded by 64 active voices, allocation-free.
    #[inline]
    pub fn render_frame(&mut self) -> [f32; 2] {
        let mut out = [0.0f32; 2];
        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            let zone = &self.zones[voice.zone];
            let len = zone.frames.len();
            let end_at = zone.loop_end.unwrap_or(len);
            if voice.position >= (len - 1) as f64 && zone.loop_start.is_none() {
                voice.active = false;
                continue;
            }
            if let Some(start) = zone.loop_start {
                let end = end_at as f64;
                if voice.position >= end {
                    let loop_resume = start + zone.crossfade;
                    let span = end_at.saturating_sub(loop_resume).max(1) as f64;
                    voice.position = loop_resume as f64 + (voice.position - end) % span;
                }
            }
            if voice.released {
                voice.envelope -= voice.release_step;
                if voice.envelope <= 0.0 {
                    voice.active = false;
                    continue;
                }
            } else {
                voice.envelope = (voice.envelope + voice.attack_step).min(1.0);
            }

            let current = interpolate(zone, voice.position);
            let current = if let Some(start) = zone.loop_start {
                let fade = zone.crossfade;
                let begins = end_at.saturating_sub(fade);
                if fade > 0 && voice.position >= begins as f64 {
                    let alpha = ((voice.position - begins as f64) / fade as f64) as f32;
                    let incoming = interpolate(zone, start as f64 + voice.position - begins as f64);
                    [
                        current[0] * (1.0 - alpha) + incoming[0] * alpha,
                        current[1] * (1.0 - alpha) + incoming[1] * alpha,
                    ]
                } else {
                    current
                }
            } else {
                current
            };
            let gain = voice.envelope * voice.gain;
            out[0] += current[0] * gain * zone.pan[0];
            out[1] += current[1] * gain * zone.pan[1];
            voice.position += voice.step;
        }
        out
    }
}

struct SfzRegion {
    low_note: u8,
    top_note: u8,
    root_key: u8,
    velocity_low: u8,
    velocity_high: u8,
    pan: f32,
    volume_db: f32,
    tune_cents: f32,
    loop_enabled: bool,
    loop_start: Option<usize>,
    loop_end: Option<usize>,
    sample: Option<String>,
}

impl Default for SfzRegion {
    fn default() -> Self {
        Self {
            low_note: 0,
            top_note: 127,
            root_key: 60,
            velocity_low: 0,
            velocity_high: 127,
            pan: 0.0,
            volume_db: 0.0,
            tune_cents: 0.0,
            loop_enabled: false,
            loop_start: None,
            loop_end: None,
            sample: None,
        }
    }
}

fn parse_sfz_float(value: &str, min: f32, max: f32, name: &str) -> Result<f32, String> {
    let parsed: f32 = value
        .parse()
        .map_err(|_| format!("Invalid SFZ {name}: {value}"))?;
    if !parsed.is_finite() || !(min..=max).contains(&parsed) {
        return Err(format!("SFZ {name} out of range: {value}"));
    }
    Ok(parsed)
}

fn parse_sfz_offset(value: &str, name: &str) -> Result<usize, String> {
    value
        .parse()
        .map_err(|_| format!("Invalid SFZ {name}: {value}"))
}

fn parse_midi_number(value: &str) -> Result<u8, String> {
    let note: u8 = value
        .parse()
        .map_err(|_| format!("Invalid SFZ MIDI note {value}"))?;
    if note > 127 {
        return Err(format!("SFZ MIDI note out of range: {note}"));
    }
    Ok(note)
}

/// Parse ordinary little-endian RIFF/WAVE audio on the loader thread only.
/// Keep common SF2-converted 16-bit PCM compact; decode higher bit depths to f32.
/// Handles PCM 16/24/32 and IEEE float32, mono or stereo, without dependencies.
fn read_wav_frames(path: &Path) -> Result<(SampleFrames, u32), String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("Unable to read bell WAV {}: {error}", path.display()))?;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(format!("{} is not a RIFF/WAVE file", path.display()));
    }
    let declared = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let end = declared
        .checked_add(8)
        .filter(|&size| size <= bytes.len())
        .ok_or("Truncated RIFF data")?;
    let mut at = 12usize;
    let mut format = None;
    let mut audio = None;
    while at + 8 <= end {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let first = at + 8;
        let last = first
            .checked_add(size)
            .filter(|&offset| offset <= end)
            .ok_or("Truncated WAV chunk")?;
        match &bytes[at..at + 4] {
            b"fmt " if size >= 16 => {
                let meta = &bytes[first..last];
                format = Some((
                    u16::from_le_bytes(meta[0..2].try_into().unwrap()),
                    u16::from_le_bytes(meta[2..4].try_into().unwrap()),
                    u32::from_le_bytes(meta[4..8].try_into().unwrap()),
                    u16::from_le_bytes(meta[12..14].try_into().unwrap()),
                    u16::from_le_bytes(meta[14..16].try_into().unwrap()),
                ));
            }
            b"data" => audio = Some(&bytes[first..last]),
            _ => {}
        }
        at = last.checked_add(size & 1).ok_or("WAV chunk overflow")?;
    }
    let (codec, channels, rate, align, bits) = format.ok_or("WAV has no fmt chunk")?;
    let data = audio.ok_or("WAV has no data chunk")?;
    if !(1..=2).contains(&channels) || !(8_000..=384_000).contains(&rate) {
        return Err("Unsupported bell WAV channels or sample rate".into());
    }
    if !matches!((codec, bits), (1, 16 | 24 | 32) | (3, 32)) {
        return Err(format!("Unsupported bell WAV format {codec}/{bits} bits"));
    }
    let byte_width = usize::from(bits / 8);
    let stride = usize::from(channels) * byte_width;
    if usize::from(align) != stride || data.len() % stride != 0 {
        return Err("Bell WAV has invalid frame alignment".into());
    }
    if (codec, bits) == (1, 16) {
        if channels == 1 {
            let mut frames = Vec::with_capacity(data.len() / 2);
            for &sample in data.as_chunks::<2>().0 {
                frames.push(i16::from_le_bytes(sample));
            }
            return Ok((SampleFrames::Pcm16Mono(frames), rate));
        }
        let mut frames = Vec::with_capacity(data.len() / 4);
        for &sample in data.as_chunks::<4>().0 {
            frames.push([
                i16::from_le_bytes([sample[0], sample[1]]),
                i16::from_le_bytes([sample[2], sample[3]]),
            ]);
        }
        return Ok((SampleFrames::Pcm16Stereo(frames), rate));
    }
    let mut frames = Vec::with_capacity(data.len() / stride);
    for frame in data.chunks_exact(stride) {
        let sample = |channel: usize| -> Result<f32, String> {
            let offset = channel * byte_width;
            let bytes = &frame[offset..offset + byte_width];
            let normalized = match (codec, bits) {
                (1, 16) => f32::from(i16::from_le_bytes(bytes.try_into().unwrap())) / 32768.0,
                (1, 24) => {
                    let value = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]);
                    ((value << 8) >> 8) as f32 / 8_388_608.0
                }
                (1, 32) => i32::from_le_bytes(bytes.try_into().unwrap()) as f32 / 2_147_483_648.0,
                (3, 32) => f32::from_le_bytes(bytes.try_into().unwrap()),
                _ => unreachable!(),
            };
            if !normalized.is_finite() {
                return Err("Bell WAV contains non-finite audio".into());
            }
            Ok(normalized)
        };
        let left = sample(0)?;
        let right = if channels == 2 { sample(1)? } else { left };
        frames.push([left, right]);
    }
    Ok((SampleFrames::FloatStereo(frames), rate))
}

#[inline]
fn interpolate(zone: &Zone, position: f64) -> [f32; 2] {
    let a = (position as usize).min(zone.frames.len() - 1);
    let b = (a + 1).min(zone.frames.len() - 1);
    let fraction = (position - a as f64) as f32;
    let x = zone.frames.frame(a);
    let y = zone.frames.frame(b);
    [
        x[0] + (y[0] - x[0]) * fraction,
        x[1] + (y[1] - x[1]) * fraction,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_path(name: &str) -> Option<std::path::PathBuf> {
        let root = std::env::var_os("NORD_TEST_PAD_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../pad-samples/nord-user")
            });
        let path = root.join(name);
        path.exists().then_some(path)
    }

    #[test]
    fn pad_ids_remain_stable() {
        assert_eq!(PadKind::from_index(0).filename(), PadKind::Warm1.filename());
        assert_eq!(
            PadKind::from_index(1).filename(),
            PadKind::SuperM.filename()
        );
        assert_eq!(PadKind::from_index(2), PadKind::Bells);
        assert_eq!(PadKind::from_index(3), PadKind::BellsClassic);
        assert_eq!(PadKind::from_index(4), PadKind::Ambiance1);
        assert_eq!(PadKind::from_index(5), PadKind::BlackUpright);
        assert_eq!(PadKind::from_index(6), PadKind::HammondOrgan);
        assert_eq!(PadKind::ALL.len(), 7);
    }

    #[test]
    fn real_pad_files_decode_and_produce_audible_pcm() {
        for kind in [PadKind::Warm1, PadKind::SuperM] {
            let Some(path) = sample_path(kind.filename()) else {
                continue;
            };
            let mut instrument = PadEngine::load(&path, 48_000.0).unwrap();
            assert!(instrument.zones.len() >= 13);
            assert!(instrument
                .zones
                .iter()
                .all(|zone| zone.loop_start.is_some()));
            if std::env::var_os("NORD_PAD_LOOP_DIAG").is_some() {
                for zone in &instrument.zones {
                    let start = zone.loop_start.unwrap();
                    let end = zone.frames.len();
                    let jump = (zone.frames.frame(end - 1)[0] - zone.frames.frame(start)[0]).abs();
                    let average_level = (start..end)
                        .map(|index| zone.frames.frame(index)[0].abs())
                        .sum::<f32>()
                        / (end - start) as f32;
                    eprintln!(
                        "{kind:?} root={} jump={jump:.5} avg={average_level:.5}",
                        zone.root_key
                    );
                }
            }
            let note = 60;
            instrument.note_on(note, 100);
            let mut peak = 0.0_f32;
            let mut energy = 0.0_f64;
            for _ in 0..48_000 {
                for sample in instrument.render_frame() {
                    assert!(sample.is_finite());
                    peak = peak.max(sample.abs());
                    energy += f64::from(sample.abs());
                }
            }
            assert!(peak > 0.001, "{kind:?} produced no audible pad audio");
            assert!(energy > 10.0, "{kind:?} has negligible audio energy");

            // Both files encode looped material. Holding past their source
            // length must continue producing decoded PCM for the pad.
            let mut sustained_energy = 0.0_f64;
            for index in 0..(48_000 * 7) {
                let frame = instrument.render_frame();
                assert!(frame.iter().all(|value| value.is_finite()));
                if index >= 48_000 * 6 {
                    sustained_energy += f64::from(frame[0].abs() + frame[1].abs());
                }
            }
            assert!(
                sustained_energy > 1.0,
                "{kind:?} loop fell silent after the PCM buffer ended"
            );

            instrument.set_sustain_position(127);
            instrument.note_off(note);
            let peak_held = (0..4096)
                .map(|_| instrument.render_frame()[0].abs())
                .fold(0.0_f32, f32::max);
            assert!(peak_held > 0.0001, "{kind:?} sustain must hold sound");
            instrument.set_attack_release(0.0, 0.01);
            instrument.set_sustain_position(0);
            for _ in 0..4096 {
                instrument.render_frame();
            }
            assert!(instrument.voices.iter().all(|voice| !voice.active));
        }
    }

    #[test]
    fn converted_fantasia_bells_preserve_stereo_velocity_and_play() {
        for (kind, expected_zones) in [(PadKind::Bells, 128), (PadKind::BellsClassic, 32)] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../pad-samples")
                .join(kind.filename());
            if !path.is_file() {
                // Optional local private sample fixture; skipped in public CI.
                continue;
            }
            let mut sampler = PadEngine::load(&path, 48_000.0).unwrap();
            assert_eq!(sampler.zones.len(), expected_zones, "{kind:?}");
            assert!(sampler.layered);
            assert!(sampler.zones.iter().all(|zone| zone.loop_start.is_none()));
            sampler.set_attack_release(0.0, 0.01);
            sampler.note_on(60, 110);
            let audible_voices: Vec<_> = sampler
                .voices
                .iter()
                .filter(|voice| voice.active && voice.note == 60)
                .collect();
            assert!(
                audible_voices.len() >= 2,
                "{kind:?} lost its stereo channels"
            );
            for voice in &audible_voices {
                let zone = &sampler.zones[voice.zone];
                assert!((zone.low_note..=zone.top_note).contains(&60));
                assert!((zone.velocity_low..=zone.velocity_high).contains(&110));
            }
            let mut peaks = [0.0_f32; 2];
            let mut energy = [0.0_f64; 2];
            for _ in 0..48_000 {
                let frame = sampler.render_frame();
                for channel in 0..2 {
                    assert!(frame[channel].is_finite());
                    peaks[channel] = peaks[channel].max(frame[channel].abs());
                    energy[channel] += f64::from(frame[channel].abs());
                }
            }
            assert!(
                peaks[0] > 0.01 && peaks[1] > 0.01,
                "{kind:?} lost a stereo channel"
            );
            assert!(
                energy[0] > 10.0 && energy[1] > 10.0,
                "{kind:?} nearly silent"
            );
            sampler.note_off(60);
            for _ in 0..2048 {
                assert!(sampler.render_frame().iter().all(|value| value.is_finite()));
            }
            assert!(sampler.voices.iter().all(|voice| !voice.active));
        }
    }

    #[test]
    fn converted_extra_soundfonts_preserve_pcm16_regions_and_play() {
        for (kind, expected_zones, expected_loops) in [
            (PadKind::Ambiance1, 10, 0),
            (PadKind::BlackUpright, 396, 0),
            (PadKind::HammondOrgan, 30, 28),
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../pad-samples")
                .join(kind.filename());
            if !path.is_file() {
                // Optional local private sample fixture; skipped in public CI.
                continue;
            }
            let mut sampler = PadEngine::load(&path, 48_000.0).unwrap();
            assert_eq!(sampler.zones.len(), expected_zones, "{kind:?}");
            assert!(sampler.layered);
            assert!(sampler
                .zones
                .iter()
                .all(|zone| matches!(zone.frames.as_ref(), SampleFrames::Pcm16Mono(_))));
            assert_eq!(
                sampler
                    .zones
                    .iter()
                    .filter(|zone| zone.loop_start.is_some())
                    .count(),
                expected_loops,
                "{kind:?} lost sample loops"
            );
            sampler.set_attack_release(0.0, 0.05);
            sampler.note_on(60, 100);
            assert!(
                sampler.voices.iter().filter(|voice| voice.active).count() >= 2,
                "{kind:?} lost layered/stereo regions"
            );
            let mut peak = [0.0_f32; 2];
            for _ in 0..48_000 {
                let frame = sampler.render_frame();
                for channel in 0..2 {
                    assert!(frame[channel].is_finite());
                    peak[channel] = peak[channel].max(frame[channel].abs());
                }
            }
            assert!(
                peak[0] > 0.0001 && peak[1] > 0.0001,
                "{kind:?} lost audible stereo output: {peak:?}"
            );
        }
    }

    #[test]
    fn rejects_invalid_wav_and_out_of_range_sfz_note() {
        assert!(parse_midi_number("128").is_err());
        assert!(parse_midi_number("-1").is_err());
        assert!(read_wav_frames(Path::new("does-not-exist.wav")).is_err());
    }

    fn write_synthetic_pcm16_wav(path: &Path, rate: u32, freq_hz: f64, frames: usize) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let data_bytes = (frames * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let phase = std::f64::consts::TAU * freq_hz * i as f64 / f64::from(rate);
            let sample = (phase.sin() * 14_000.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn synthetic_sfz_pad_loads_loops_pans_and_renders_stereo() {
        let dir = std::env::temp_dir().join(format!(
            "nord-pad-sfz-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        write_synthetic_pcm16_wav(&dir.join("pad_l.wav"), 44_100, 220.0, 4_000);
        write_synthetic_pcm16_wav(&dir.join("pad_r.wav"), 44_100, 330.0, 4_000);
        let sfz_path = dir.join("SyntheticPad.sfz");
        std::fs::write(
            &sfz_path,
            "<region> sample=pad_l.wav lokey=48 hikey=72 pitch_keycenter=60 pan=-100 loop_mode=loop_continuous loop_start=500 loop_end=3500 ampeg_release=0.05\n\
             <region> sample=pad_r.wav lokey=48 hikey=72 pitch_keycenter=60 pan=100 loop_mode=loop_continuous loop_start=500 loop_end=3500 ampeg_release=0.05\n",
        )
        .unwrap();

        let mut pad = PadEngine::load(&sfz_path, 48_000.0).unwrap();
        assert_eq!(pad.zones.len(), 2);
        pad.set_attack_release(0.0, 0.02);
        pad.note_on(60, 110);
        assert_eq!(pad.voices.iter().filter(|v| v.active).count(), 2);

        let mut peaks = [0.0_f32; 2];
        for _ in 0..8_000 {
            let [l, r] = pad.render_frame();
            assert!(l.is_finite() && r.is_finite());
            peaks[0] = peaks[0].max(l.abs());
            peaks[1] = peaks[1].max(r.abs());
        }
        assert!(peaks[0] > 0.1 && peaks[1] > 0.1, "peaks={peaks:?}");

        pad.set_sustain_position(127);
        pad.note_off(60);
        assert!(pad.voices.iter().any(|v| v.active && !v.released));
        pad.set_sustain_position(0);
        for _ in 0..2_048 {
            pad.render_frame();
        }
        assert!(pad.voices.iter().all(|v| !v.active));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn choke_note_fades_out_smoothly_over_12ms_without_click() {
        let dir = std::env::temp_dir().join(format!(
            "nord-pad-choke-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Use a low-frequency 110 Hz sine so natural sample-to-sample waveform slope is tiny.
        write_synthetic_pcm16_wav(&dir.join("tone.wav"), 48_000, 110.0, 8_000);
        let sfz_path = dir.join("ChokePad.sfz");
        std::fs::write(
            &sfz_path,
            "<region> sample=tone.wav lokey=0 hikey=127 pitch_keycenter=60 loop_mode=loop_continuous loop_start=500 loop_end=7000 ampeg_release=2.0\n",
        )
        .unwrap();

        let mut pad = PadEngine::load(&sfz_path, 48_000.0).unwrap();
        pad.set_attack_release(0.0, 2.0);
        pad.note_on(60, 127);

        // Advance until the sine wave is near a peak (~quarter period at 110 Hz = ~109 samples)
        // so an abrupt cut to 0 would create a massive ~0.4 step discontinuity.
        let mut prev = [0.0_f32; 2];
        for _ in 0..109 {
            prev = pad.render_frame();
        }
        assert!(
            prev[0].abs() > 0.35,
            "expected high amplitude right before choke, got {}",
            prev[0]
        );

        pad.choke_note(60);

        let expected_fade_frames = (48_000.0 * CHOKE_FADE_SECONDS).round() as usize; // 576
        let mut max_step = 0.0_f32;
        let mut mid_envelope = 0.0_f32;
        for frame in 0..(expected_fade_frames + 64) {
            let cur = pad.render_frame();
            assert!(cur[0].is_finite() && cur[1].is_finite());
            max_step = max_step
                .max((cur[0] - prev[0]).abs())
                .max((cur[1] - prev[1]).abs());
            prev = cur;
            if frame == expected_fade_frames / 2 {
                mid_envelope = pad.voices[0].envelope;
            }
        }
        assert!(
            max_step < 0.02,
            "choke_note caused an audible click discontinuity: max_step={max_step}"
        );
        assert!(
            (0.35..=0.65).contains(&mid_envelope),
            "expected smooth midway envelope around 0.5 at 6ms, got {mid_envelope}"
        );
        assert!(
            pad.voices.iter().all(|v| !v.active),
            "choked voice must deactivate cleanly once 12ms ramp completes"
        );
        assert_eq!(pad.render_frame(), [0.0, 0.0]);

        // Also verify choking a voice that is ALREADY in a long 2.0s release accelerates
        // smoothly to ~12ms instead of ignoring the choke or clicking.
        pad.note_on(60, 127);
        for _ in 0..109 {
            prev = pad.render_frame();
        }
        pad.note_off(60);
        for _ in 0..16 {
            prev = pad.render_frame();
        }
        assert!(pad.voices.iter().any(|v| v.active && v.released));
        pad.choke_note(60);
        let mut release_choke_max_step = 0.0_f32;
        for _ in 0..(expected_fade_frames + 32) {
            let cur = pad.render_frame();
            release_choke_max_step = release_choke_max_step
                .max((cur[0] - prev[0]).abs())
                .max((cur[1] - prev[1]).abs());
            prev = cur;
        }
        assert!(
            release_choke_max_step < 0.02,
            "choking an already-releasing voice clicked: max_step={release_choke_max_step}"
        );
        assert!(
            pad.voices.iter().all(|v| !v.active),
            "choking a slow-releasing voice must finish within ~12ms"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn sfz_pad_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!(
            "nord-pad-symlink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pad_dir = root.join("pad");
        let outside_dir = root.join("outside");
        std::fs::create_dir_all(&pad_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside_wav = outside_dir.join("secret.wav");
        write_synthetic_pcm16_wav(&outside_wav, 44_100, 220.0, 2_000);
        symlink(&outside_wav, pad_dir.join("escape.wav")).unwrap();

        let sfz_path = pad_dir.join("EscapePad.sfz");
        std::fs::write(
            &sfz_path,
            "<region> sample=escape.wav lokey=48 hikey=72 pitch_keycenter=60\n",
        )
        .unwrap();

        let err = match PadEngine::load(&sfz_path, 48_000.0) {
            Ok(_) => panic!("symlink escape in pad SFZ must be rejected"),
            Err(err) => err,
        };
        assert!(
            err.contains("escapes SFZ folder"),
            "unexpected pad symlink error: {err}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}

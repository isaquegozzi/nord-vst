//! Experimental wrapper. Original NPNO decoding and DSP live in nord-engine.
//! No proprietary samples are linked to or included in the plugin binaries.

use nih_plug::prelude::*;
use nih_plug_egui::{EguiState, create_egui_editor};
use nord_engine::{Engine, PianoTimbre};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

mod pad_sampler;
mod selection;
mod ui_panel;
mod velocity;
use pad_sampler::{PadEngine, PadKind};
use selection::{FAILED, LOADING, Loaded, PianoKind, READY, Request, Status, UNLOADED, UiBridge};
use velocity::{VelocityTelemetry, remap_velocity};

/// Keep the old notebook viable: the earliest STI IS1412 machines have only
/// 2-3 GiB of RAM and an integrated GPU with unreliable modern OpenGL.
/// NORD_SAFE_MODE=1 forces asynchronous initial sample loading and NIH-plug's
/// host-provided generic parameter editor instead of initializing egui/OpenGL.
/// NORD_SAFE_MODE=0 explicitly opts out of the automatic low-RAM fallback.
fn safe_mode_requested() -> bool {
    match std::env::var("NORD_SAFE_MODE").ok().as_deref() {
        Some("1" | "true" | "TRUE" | "on") => return true,
        Some("0" | "false" | "FALSE" | "off") => return false,
        _ => {}
    }
    #[cfg(target_os = "windows")]
    {
        windows_is_low_memory()
    }
    #[cfg(not(target_os = "windows"))]
    false
}

/// Windows API available since XP; no CRT or WMI dependency. This identifies
/// low-end hosts without probing their display driver or executing subprocesses.
#[cfg(target_os = "windows")]
fn windows_is_low_memory() -> bool {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(info: *mut MemoryStatusEx) -> i32;
    }
    let mut info = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // One-shot during plugin activation/editor creation, never in the RT path.
    unsafe { GlobalMemoryStatusEx(&mut info) != 0 && info.total_phys < 4 * 1024 * 1024 * 1024 }
}

#[derive(Params)]
struct NordParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,

    #[id = "piano"]
    piano: IntParam,

    // Preserve the old `piano` host normalization (0..5). Adding options to
    // that range would remap saved automation: old Italian=1.0 -> new DX7!
    // 0=legacy acoustic/0..5, 1=EP8/internal ID6, 2=DX7/internal ID7.
    #[id = "electric"]
    electric: IntParam,

    /// Rack B has a new stable parameter; IDs 0..7 map directly to PianoKind.
    #[id = "pianob"]
    piano_b: IntParam,

    /// Independent per-rack levels: linear gain, 0 = mute and 100 = unity.
    #[id = "rackavol"]
    rack_a_level: IntParam,

    #[id = "rackbvol"]
    rack_b_level: IntParam,

    #[id = "rackbon"]
    rack_b_enabled: IntParam,

    /// Independent sample rack. It is OFF by default in new and legacy sessions.
    #[id = "padon"]
    pad_enabled: IntParam,

    #[id = "padkind"]
    pad_kind: IntParam,

    /// Distinguish the user's two Fantasia Bells banks without changing the
    /// older padkind host-normalized values (0=Warm, 1=Super, 2=Bells).
    #[id = "bellmode"]
    bell_mode: IntParam,

    /// External SF2 sound banks (Ambiance, Nord Black Upright, Hammond).
    /// Kept independent so padkind's old host-normalized range never changes.
    #[id = "sf2extra"]
    sf2_extra: IntParam,

    #[id = "padvol"]
    pad_level: IntParam,

    #[id = "padattack"]
    pad_attack: FloatParam,

    #[id = "padrelease"]
    pad_release: FloatParam,

    /// PAD-only keyboard split. Neither piano rack is filtered.
    #[id = "padlow"]
    pad_low_note: IntParam,

    #[id = "padhigh"]
    pad_high_note: IntParam,

    #[id = "outgain"]
    output_gain: FloatParam,

    /// Apply the global gain stored inside each piano library NPNO.
    #[id = "ngain"]
    library_gain: IntParam,

    #[id = "velmin"]
    velocity_input_min: IntParam,

    #[id = "velmax"]
    velocity_input_max: IntParam,

    // A new, stable host parameter. The former `touch` parameter stays absent.
    #[id = "timbre"]
    timbre: IntParam,

    /// Select acoustic Soft generation; preserve legacy projects' shelf EQ.
    /// 0 = legacy filtered Soft, 1 = softer recorded strike at same velocity.
    #[id = "softalgo"]
    soft_algorithm: IntParam,

    // Nord-inspired per-note loudness support, independent of MIDI Touch.
    // A new ID keeps the original preset/automation parameters intact.
    #[id = "dyncomp"]
    dynamic_compression: IntParam,

    /// New optional non-destructive PCM tail reconstruction. Historical
    /// projects restore OFF; fresh sessions select ON by default.
    #[id = "longsus"]
    long_sustain: IntParam,

    /// Optional physically inspired DSP, independent of the NPNO pedal bank.
    #[id = "symres"]
    sympathetic_resonance: FloatParam,
}

impl Default for NordParams {
    fn default() -> Self {
        Self {
            // The editor opens as a full stage-piano control surface. Restored
            // hosts may still supply an older size; the UI remains responsive.
            editor_state: EguiState::from_size(1120, 780),
            piano: IntParam::new(
                "Piano",
                match selection::initial_kind() {
                    PianoKind::Ep8Nefertiti | PianoKind::Dx7FullTines => PianoKind::Felt as i32,
                    acoustic => acoustic as i32,
                },
                IntRange::Linear { min: 0, max: 5 },
            ),
            electric: IntParam::new(
                "Electric Piano",
                electric_from_kind(selection::initial_kind()),
                IntRange::Linear { min: 0, max: 2 },
            ),
            piano_b: IntParam::new(
                "Rack B Piano",
                PianoKind::Royal as i32,
                IntRange::Linear { min: 0, max: 7 },
            ),
            rack_a_level: IntParam::new(
                "Rack A Volume",
                100,
                IntRange::Linear { min: 0, max: 100 },
            ),
            rack_b_level: IntParam::new("Rack B Volume", 75, IntRange::Linear { min: 0, max: 100 }),
            rack_b_enabled: IntParam::new("Rack B Enabled", 0, IntRange::Linear { min: 0, max: 1 }),
            pad_enabled: IntParam::new("PAD Rack Enabled", 0, IntRange::Linear { min: 0, max: 1 }),
            // Preserve the previous 0..2 host automation normalization.
            pad_kind: IntParam::new("PAD Sound", 0, IntRange::Linear { min: 0, max: 2 }),
            bell_mode: IntParam::new(
                "Fantasia Bells Library",
                0,
                IntRange::Linear { min: 0, max: 1 },
            ),
            sf2_extra: IntParam::new(
                "Additional SF2 Library",
                0,
                IntRange::Linear { min: 0, max: 3 },
            ),
            pad_level: IntParam::new("PAD Volume", 38, IntRange::Linear { min: 0, max: 100 }),
            pad_attack: FloatParam::new(
                "PAD Attack",
                0.4,
                FloatRange::Linear { min: 0.0, max: 4.0 },
            )
            .with_unit(" s")
            .with_step_size(0.01),
            pad_release: FloatParam::new(
                "PAD Release",
                2.0,
                FloatRange::Linear {
                    min: 0.05,
                    max: 8.0,
                },
            )
            .with_unit(" s")
            .with_step_size(0.01),
            pad_low_note: IntParam::new(
                "PAD Lowest Note",
                0,
                IntRange::Linear { min: 0, max: 127 },
            ),
            pad_high_note: IntParam::new(
                "PAD Highest Note",
                127,
                IntRange::Linear { min: 0, max: 127 },
            ),
            output_gain: FloatParam::new(
                "Master Gain",
                0.0,
                FloatRange::Linear {
                    min: -30.0,
                    max: 6.0,
                },
            )
            .with_unit(" dB")
            .with_step_size(0.1)
            .with_smoother(SmoothingStyle::Linear(15.0)),
            library_gain: IntParam::new(
                "NPNO Library Gain",
                1,
                IntRange::Linear { min: 0, max: 1 },
            ),
            velocity_input_min: IntParam::new(
                "Velocity Input Min",
                1,
                IntRange::Linear { min: 1, max: 126 },
            ),
            velocity_input_max: IntParam::new(
                "Velocity Input Max",
                127,
                IntRange::Linear { min: 2, max: 127 },
            ),
            timbre: IntParam::new("Piano Timbre", 0, IntRange::Linear { min: 0, max: 3 }),
            soft_algorithm: IntParam::new(
                "Acoustic Soft Engine",
                1,
                IntRange::Linear { min: 0, max: 1 },
            ),
            dynamic_compression: IntParam::new(
                "Dynamic Compression",
                0,
                IntRange::Linear { min: 0, max: 3 },
            ),
            long_sustain: IntParam::new(
                "Extended Natural Sustain",
                1,
                IntRange::Linear { min: 0, max: 1 },
            ),
            sympathetic_resonance: FloatParam::new(
                "Sympathetic Resonance",
                0.0,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_unit("%")
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
        }
    }
}

/// This mapping never changes stored host parameter IDs or piano IDs 0..5.
/// OFF intentionally selects the core's dry, uncolored sample path.
fn timbre_from_parameter(value: i32) -> PianoTimbre {
    match value {
        1 => PianoTimbre::Soft,
        2 => PianoTimbre::Mid,
        3 => PianoTimbre::Bright,
        _ => PianoTimbre::Off,
    }
}

fn electric_from_kind(kind: PianoKind) -> i32 {
    match kind {
        PianoKind::Ep8Nefertiti => 1,
        PianoKind::Dx7FullTines => 2,
        _ => 0,
    }
}

fn selected_piano(params: &NordParams) -> PianoKind {
    match params.electric.value() {
        1 => PianoKind::Ep8Nefertiti,
        2 => PianoKind::Dx7FullTines,
        _ => PianoKind::from_index(params.piano.value()),
    }
}

fn selected_piano_b(params: &NordParams) -> PianoKind {
    PianoKind::from_index(params.piano_b.value())
}

/// The additional Fantasia bank uses a separate host parameter so we never
/// remap old 0..2 PAD Sound automation values on existing REAPER projects.
fn selected_pad(params: &NordParams) -> PadKind {
    match params.sf2_extra.value() {
        1 => return PadKind::Ambiance1,
        2 => return PadKind::BlackUpright,
        3 => return PadKind::HammondOrgan,
        _ => {}
    }
    match (params.pad_kind.value(), params.bell_mode.value()) {
        (2, 1) => PadKind::BellsClassic,
        (kind, _) => PadKind::from_index(kind),
    }
}

#[inline]
fn rack_level(level: i32) -> f32 {
    level.clamp(0, 100) as f32 * 0.01
}

/// Owner-provided NSMP4 libraries have very different recording levels.
/// Calibrated against C4 RMS and broad-chord peaks at MIDI velocity 110:
/// Warm +8 dB, Super M +20 dB. Fantasia SF2 banks keep native gain until
/// individually measured; their multiple recorded layers can sum.
/// The host's stable PAD Volume parameter stays 0..100, including exact mute.
#[inline]
fn pad_output_gain(level: i32, kind: PadKind) -> f32 {
    const WARM_GAIN_8_DB: f32 = 2.511_886_4;
    const SUPER_M_GAIN_20_DB: f32 = 10.0;
    let calibration = match kind {
        PadKind::Warm1 => WARM_GAIN_8_DB,
        PadKind::SuperM => SUPER_M_GAIN_20_DB,
        PadKind::Bells => 1.0,
        PadKind::BellsClassic => 1.0,
        PadKind::Ambiance1 => 1.0,
        PadKind::BlackUpright => 1.0,
        PadKind::HammondOrgan => 1.0,
    };
    rack_level(level) * calibration
}

/// Always evaluate the key range against the original MIDI note number, before
/// velocity processing. Reversed slider values are treated as the same span.
/// This restriction is applied only to PAD NoteOn; NoteOff, sustain and choke
/// must always reach active voices even when the range is changed mid-note.
#[inline]
fn pad_accepts_note(note: u8, low: i32, high: i32) -> bool {
    let (low, high) = (low.clamp(0, 127), high.clamp(0, 127));
    let (low, high) = if low <= high {
        (low, high)
    } else {
        (high, low)
    };
    (low..=high).contains(&i32::from(note))
}

#[inline]
fn mix_racks(a: [f32; 2], b: [f32; 2], level_a: f32, level_b: f32) -> [f32; 2] {
    [
        a[0] * level_a + b[0] * level_b,
        a[1] * level_a + b[1] * level_b,
    ]
}

const PAD_UNLOADED: u8 = 0;
const PAD_LOADING: u8 = 1;
const PAD_READY: u8 = 2;
const PAD_FAILED: u8 = 3;
const RACK_B_MUTE_FADE_SECONDS: f64 = 0.012;

#[derive(Clone, Copy)]
struct PadRequest {
    kind: PadKind,
    generation: u64,
    rate: f64,
}

struct PadLoaded {
    request: PadRequest,
    engine: PadEngine,
}

/// Resolve owner-provided NSMP4 samples next to the NPNO libraries, in the
/// project sample directory, or in an explicitly configured external folder.
fn pad_file(root: &std::path::Path, kind: PadKind) -> std::path::PathBuf {
    if let Some(folder) = std::env::var_os("NORD_PAD_DIR").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(folder).join(kind.filename());
    }
    let filename = kind.filename();
    for folder in [
        root.to_path_buf(),
        root.join("research/pad-samples/nord-user"),
        root.join("pad-samples/nord-user"),
        root.join("research/pad-samples"),
        root.join("pad-samples"),
    ] {
        let candidate = folder.join(filename);
        if candidate.is_file() {
            return candidate;
        }
    }
    root.join(filename)
}

/// An old REAPER project can restore its own tiny egui editor dimensions even
/// when the newly created editor starts at 1120x780. Only migrate that known
/// `size` array: retain all other saved egui fields and user-sized windows.
fn migrate_small_editor_size(saved: &mut String) -> bool {
    let Some(field_at) = saved.find("\"size\"") else {
        return false;
    };
    let after_field = field_at + "\"size\"".len();
    let tail = &saved[after_field..];
    let skip = tail.len() - tail.trim_start().len();
    let colon = after_field + skip;
    if saved.as_bytes().get(colon) != Some(&b':') {
        return false;
    }
    let tail = &saved[colon + 1..];
    let skip = tail.len() - tail.trim_start().len();
    let opening = colon + 1 + skip;
    if saved.as_bytes().get(opening) != Some(&b'[') {
        return false;
    }
    let Some(relative_end) = saved[opening + 1..].find(']') else {
        return false;
    };
    let closing = opening + 1 + relative_end;
    let mut numbers = saved[opening + 1..closing].split(',');
    let dimensions = (|| {
        let width = numbers.next()?.trim().parse::<u32>().ok()?;
        let height = numbers.next()?.trim().parse::<u32>().ok()?;
        numbers.next().is_none().then_some((width, height))
    })();
    let Some((width, height)) = dimensions else {
        return false;
    };
    if width >= 800 && height >= 500 {
        return false;
    }
    saved.replace_range(opening..=closing, "[1120,780]");
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MidiAction {
    NoteOn { note: u8, velocity: u8 },
    NoteOff(u8),
    Choke(u8),
    SustainPosition(u8),
    Sostenuto(bool),
    SoftPedal(bool),
    AllNotesOff,
}

fn to_velocity(normalized: f32) -> u8 {
    if normalized <= 0.0 || !normalized.is_finite() {
        0
    } else {
        ((normalized.min(1.0) * 127.0).round() as u8).max(1)
    }
}

fn midi_action(event: NoteEvent<()>) -> Option<MidiAction> {
    match event {
        // Bad host/plugin MIDI floats must never be interpreted as a real
        // release: a NaN note-on previously became a zero-velocity NoteOff,
        // and a NaN pedal value previously lifted sustain, both of which can
        // trigger a much louder NPNO release stroke and an audible click.
        NoteEvent::NoteOn { velocity, .. } if !velocity.is_finite() || velocity < 0.0 => None,
        NoteEvent::NoteOn { note, velocity, .. } => {
            let velocity = to_velocity(velocity);
            if velocity == 0 {
                Some(MidiAction::NoteOff(note))
            } else {
                Some(MidiAction::NoteOn { note, velocity })
            }
        }
        NoteEvent::NoteOff { note, .. } => Some(MidiAction::NoteOff(note)),
        // A host choke means silence the specific voice, NOT trigger the
        // NPNO key-release sample. That distinction is crucial for avoiding
        // extremely loud release transients on note steals and hard stops.
        NoteEvent::Choke { note, .. } => Some(MidiAction::Choke(note)),
        NoteEvent::MidiCC {
            cc: 64 | 66 | 67,
            value,
            ..
        } if !value.is_finite() || value < 0.0 => None,
        NoteEvent::MidiCC { cc: 64, value, .. } => Some(MidiAction::SustainPosition(
            (value.min(1.0) * 127.0).round() as u8,
        )),
        NoteEvent::MidiCC { cc: 66, value, .. } => {
            Some(MidiAction::Sostenuto(value >= 64.0 / 127.0))
        }
        NoteEvent::MidiCC { cc: 67, value, .. } => {
            Some(MidiAction::SoftPedal(value >= 64.0 / 127.0))
        }
        NoteEvent::MidiCC { cc: 120 | 123, .. } => Some(MidiAction::AllNotesOff),
        _ => None,
    }
}

/// No decoding, file I/O, or sinc-table construction occurs in `process()`.
pub struct NordPiano {
    params: Arc<NordParams>,
    engine: Option<Engine>,
    engine_b: Option<Engine>,
    pad_engine: Option<PadEngine>,
    pad_active_kind: PadKind,
    pad_was_enabled: bool,
    pad_smoothed: f32,
    pad_rate: f64,
    pad_phase: Arc<AtomicU8>,
    pad_error: Arc<Mutex<String>>,
    pad_requested: Arc<AtomicU8>,
    pad_generation: Arc<AtomicU64>,
    pad_requests_sender: mpsc::SyncSender<PadRequest>,
    pad_requests_receiver: Option<mpsc::Receiver<PadRequest>>,
    pad_loaded_sender: mpsc::SyncSender<PadLoaded>,
    pad_loaded_receiver: mpsc::Receiver<PadLoaded>,
    pad_retired_sender: mpsc::SyncSender<PadEngine>,
    pad_retired_receiver: Option<mpsc::Receiver<PadEngine>>,
    /// Tracks application to the *current* engine, so a parameter change only
    /// reaches the DSP once per block, rather than once per rendered sample.
    applied_timbre: Option<i32>,
    applied_soft_algorithm: Option<i32>,
    applied_resonance: Option<f32>,
    applied_dyncomp: Option<i32>,
    applied_library_gain: Option<i32>,
    applied_long_sustain: Option<i32>,
    sustain_down: bool,
    sustain_position: u8,
    sostenuto_down: bool,
    soft_pedal_down: bool,
    rack_b_was_enabled: bool,
    rack_b_gate: f32,
    rack_b_gate_step: f32,
    rack_b_pending_clear: bool,
    rack_a_smoothed: f32,
    rack_b_smoothed: f32,
    rack_smoothing_coefficient: f32,
    ui: Arc<UiBridge>,
    ui_b: Arc<UiBridge>,
    velocity_telemetry: Arc<VelocityTelemetry>,
    request_receiver: Option<mpsc::Receiver<Request>>,
    request_receiver_b: Option<mpsc::Receiver<Request>>,
    loaded_sender: mpsc::SyncSender<Loaded>,
    loaded_receiver: mpsc::Receiver<Loaded>,
    loaded_sender_b: mpsc::SyncSender<Loaded>,
    loaded_receiver_b: mpsc::Receiver<Loaded>,
    retired_sender: mpsc::SyncSender<Engine>,
    retired_receiver: Option<mpsc::Receiver<Engine>>,
}

impl Default for NordPiano {
    fn default() -> Self {
        let params = Arc::new(NordParams::default());
        let selected = selected_piano(&params);
        let selected_b = selected_piano_b(&params);
        let (request_sender, request_receiver) = mpsc::sync_channel(16);
        let (loaded_sender, loaded_receiver) = mpsc::sync_channel(16);
        let (request_sender_b, request_receiver_b) = mpsc::sync_channel(16);
        let (loaded_sender_b, loaded_receiver_b) = mpsc::sync_channel(16);
        let (retired_sender, retired_receiver) = mpsc::sync_channel(64);
        let (pad_requests_sender, pad_requests_receiver) = mpsc::sync_channel(8);
        let (pad_loaded_sender, pad_loaded_receiver) = mpsc::sync_channel(8);
        let (pad_retired_sender, pad_retired_receiver) = mpsc::sync_channel(16);
        Self {
            params,
            engine: None,
            engine_b: None,
            pad_engine: None,
            pad_active_kind: PadKind::Warm1,
            pad_was_enabled: false,
            pad_smoothed: 0.0,
            pad_rate: 48_000.0,
            pad_phase: Arc::new(AtomicU8::new(PAD_UNLOADED)),
            pad_error: Arc::new(Mutex::new(String::new())),
            pad_requested: Arc::new(AtomicU8::new(0)),
            pad_generation: Arc::new(AtomicU64::new(0)),
            pad_requests_sender,
            pad_requests_receiver: Some(pad_requests_receiver),
            pad_loaded_sender,
            pad_loaded_receiver,
            pad_retired_sender,
            pad_retired_receiver: Some(pad_retired_receiver),
            applied_timbre: None,
            applied_soft_algorithm: None,
            applied_resonance: None,
            applied_dyncomp: None,
            applied_library_gain: None,
            applied_long_sustain: None,
            sustain_down: false,
            sustain_position: 0,
            sostenuto_down: false,
            soft_pedal_down: false,
            rack_b_was_enabled: false,
            rack_b_gate: 0.0,
            rack_b_gate_step: 1.0,
            rack_b_pending_clear: false,
            rack_a_smoothed: 1.0,
            rack_b_smoothed: 0.75,
            rack_smoothing_coefficient: 1.0,
            ui: Arc::new(UiBridge {
                status: Arc::new(Status::new(selected)),
                sender: request_sender,
                sample_rate_bits: Default::default(),
            }),
            ui_b: Arc::new(UiBridge {
                status: Arc::new(Status::new(selected_b)),
                sender: request_sender_b,
                sample_rate_bits: Default::default(),
            }),
            velocity_telemetry: Arc::new(VelocityTelemetry::default()),
            request_receiver: Some(request_receiver),
            request_receiver_b: Some(request_receiver_b),
            loaded_sender,
            loaded_receiver,
            loaded_sender_b,
            loaded_receiver_b,
            retired_sender,
            retired_receiver: Some(retired_receiver),
        }
    }
}

/// Restore the host sound controls for a newly loaded second rack.
/// The setters are bounded and allocation-free; instrument loading happens
/// exclusively during initialization or on the background loader.
fn configure_engine(engine: &mut Engine, params: &NordParams) {
    engine.set_acoustic_sample_soft(params.soft_algorithm.value() == 1);
    engine.set_timbre(timbre_from_parameter(params.timbre.value()));
    engine.set_sympathetic_resonance(params.sympathetic_resonance.value().clamp(0.0, 1.0));
    engine.set_dynamic_compression(params.dynamic_compression.value().clamp(0, 3) as u8);
    engine.set_library_gain_enabled(params.library_gain.value() != 0);
    engine.set_long_sustain(params.long_sustain.value() != 0);
}

impl NordPiano {
    /// Low-resource startup: return control to the host before touching the
    /// large NPNO or SFZ sample buffers. Every disk read and decoder stays on
    /// a background worker. This deliberately trades instant offline bounce
    /// readiness for REAPER survival on older 2-3 GiB laptops.
    fn start_safe_mode_workers(&mut self, root: std::path::PathBuf) {
        let second_root = root.clone();
        let pad_root = root.clone();
        if let Some(receiver) = self.request_receiver.take() {
            let sender = self.loaded_sender.clone();
            let status = Arc::clone(&self.ui.status);
            if let Err(error) = std::thread::Builder::new()
                .name("nord-piano-loader".into())
                .spawn(move || selection::loader_loop(receiver, sender, root, status))
            {
                eprintln!("Nord SAFE: piano loader spawn failed: {error}");
                self.ui.status.phase.store(FAILED, Ordering::Release);
            }
        }
        if let Some(receiver) = self.request_receiver_b.take() {
            let sender = self.loaded_sender_b.clone();
            let status = Arc::clone(&self.ui_b.status);
            if let Err(error) = std::thread::Builder::new()
                .name("nord-piano-b-loader".into())
                .spawn(move || selection::loader_loop(receiver, sender, second_root, status))
            {
                eprintln!("Nord SAFE: rack B loader spawn failed: {error}");
                self.ui_b.status.phase.store(FAILED, Ordering::Release);
            }
        }
        if let Some(receiver) = self.retired_receiver.take()
            && let Err(error) = std::thread::Builder::new()
                .name("nord-engine-retire".into())
                .spawn(move || {
                    while let Ok(old) = receiver.recv() {
                        drop(old);
                    }
                })
        {
            eprintln!("Nord SAFE: piano retire spawn failed: {error}");
        }
        if let Some(receiver) = self.pad_requests_receiver.take() {
            let sender = self.pad_loaded_sender.clone();
            let phase = Arc::clone(&self.pad_phase);
            let error = Arc::clone(&self.pad_error);
            let generation = Arc::clone(&self.pad_generation);
            if let Err(spawn_error) = std::thread::Builder::new()
                .name("nord-pad-loader".into())
                .spawn(move || {
                    while let Ok(request) = receiver.recv() {
                        if generation.load(Ordering::Acquire) != request.generation {
                            continue;
                        }
                        let path = pad_file(&pad_root, request.kind);
                        match PadEngine::load(&path, request.rate) {
                            Ok(engine) => {
                                if generation.load(Ordering::Acquire) == request.generation
                                    && sender.send(PadLoaded { request, engine }).is_err()
                                {
                                    break;
                                }
                            }
                            Err(message) => {
                                if generation.load(Ordering::Acquire) == request.generation {
                                    if let Ok(mut guard) = error.lock() {
                                        *guard = message;
                                    }
                                    phase.store(PAD_FAILED, Ordering::Release);
                                }
                            }
                        }
                    }
                })
            {
                eprintln!("Nord SAFE: PAD loader spawn failed: {spawn_error}");
                self.pad_phase.store(PAD_FAILED, Ordering::Release);
            }
        }
        if let Some(receiver) = self.pad_retired_receiver.take()
            && let Err(error) = std::thread::Builder::new()
                .name("nord-pad-retire".into())
                .spawn(move || {
                    while let Ok(engine) = receiver.recv() {
                        drop(engine);
                    }
                })
        {
            eprintln!("Nord SAFE: PAD retire spawn failed: {error}");
        }
    }

    fn retire_pad(&self, old: PadEngine) {
        if let Err(error) = self.pad_retired_sender.try_send(old) {
            match error {
                mpsc::TrySendError::Full(engine) | mpsc::TrySendError::Disconnected(engine) => {
                    // Sample buffers cannot be freed on the audio thread.
                    std::mem::forget(engine);
                }
            }
        }
    }

    fn request_pad(&self, kind: PadKind) {
        let generation = self.pad_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.pad_requested.store(kind as u8, Ordering::Release);
        self.pad_phase.store(PAD_LOADING, Ordering::Release);
        if self
            .pad_requests_sender
            .try_send(PadRequest {
                kind,
                generation,
                rate: self.pad_rate,
            })
            .is_err()
        {
            self.pad_phase.store(PAD_FAILED, Ordering::Release);
        }
    }

    fn receive_ready_pad(&mut self) {
        while let Ok(loaded) = self.pad_loaded_receiver.try_recv() {
            if loaded.request.generation != self.pad_generation.load(Ordering::Acquire)
                || loaded.request.kind as u8 != self.pad_requested.load(Ordering::Acquire)
            {
                self.retire_pad(loaded.engine);
                continue;
            }
            if let Some(old) = self.pad_engine.replace(loaded.engine) {
                self.retire_pad(old);
            }
            self.pad_active_kind = loaded.request.kind;
            if let Some(engine) = &mut self.pad_engine {
                engine.set_attack_release(
                    self.params.pad_attack.value(),
                    self.params.pad_release.value(),
                );
                engine.set_sustain_position(self.sustain_position);
            }
            self.pad_phase.store(PAD_READY, Ordering::Release);
        }
    }

    fn sync_pad(&mut self) {
        let enabled = self.params.pad_enabled.value() != 0;
        let kind = selected_pad(&self.params);
        let phase = self.pad_phase.load(Ordering::Acquire);
        let selection_changed = kind as u8 != self.pad_requested.load(Ordering::Acquire);
        if enabled && (selection_changed || (self.pad_engine.is_none() && phase == PAD_UNLOADED)) {
            self.request_pad(kind);
        }
        if !enabled
            && self.pad_was_enabled
            && let Some(engine) = &mut self.pad_engine
        {
            engine.all_notes_off();
            engine.set_sustain_position(0);
        }
        self.pad_was_enabled = enabled;
        self.receive_ready_pad();
        if let Some(engine) = &mut self.pad_engine {
            engine.set_attack_release(
                self.params.pad_attack.value(),
                self.params.pad_release.value(),
            );
        }
    }

    fn sync_soft_algorithm(&mut self) {
        let choice = self.params.soft_algorithm.value();
        if self.applied_soft_algorithm != Some(choice) {
            if let Some(engine) = &mut self.engine {
                engine.set_acoustic_sample_soft(choice == 1);
            }
            if let Some(engine) = &mut self.engine_b {
                engine.set_acoustic_sample_soft(choice == 1);
            }
            if self.engine.is_some() || self.engine_b.is_some() {
                self.applied_soft_algorithm = Some(choice);
            }
        }
    }
    fn sync_long_sustain(&mut self) {
        let selected = self.params.long_sustain.value();
        if self.applied_long_sustain != Some(selected) {
            if let Some(engine) = &mut self.engine {
                engine.set_long_sustain(selected != 0);
            }
            if let Some(engine) = &mut self.engine_b {
                engine.set_long_sustain(selected != 0);
            }
            if self.engine.is_some() || self.engine_b.is_some() {
                self.applied_long_sustain = Some(selected);
            }
        }
    }
    fn sync_library_gain(&mut self) {
        let selected = self.params.library_gain.value();
        if self.applied_library_gain != Some(selected) {
            if let Some(engine) = &mut self.engine {
                engine.set_library_gain_enabled(selected != 0);
            }
            if let Some(engine) = &mut self.engine_b {
                engine.set_library_gain_enabled(selected != 0);
            }
            if self.engine.is_some() || self.engine_b.is_some() {
                self.applied_library_gain = Some(selected);
            }
        }
    }

    fn sync_dynamic_compression(&mut self) {
        let selected = self.params.dynamic_compression.value();
        if self.applied_dyncomp != Some(selected) {
            if let Some(engine) = &mut self.engine {
                engine.set_dynamic_compression(selected.clamp(0, 3) as u8);
            }
            if let Some(engine) = &mut self.engine_b {
                engine.set_dynamic_compression(selected.clamp(0, 3) as u8);
            }
            if self.engine.is_some() || self.engine_b.is_some() {
                self.applied_dyncomp = Some(selected);
            }
        }
    }

    /// A cheap parameter assignment: Engine::set_timbre() must be lock-free,
    /// allocation-free and RT-safe. Any coefficient design belongs in the core.
    fn sync_timbre(&mut self) {
        let selected = self.params.timbre.value();
        if self.applied_timbre != Some(selected) {
            if let Some(engine) = &mut self.engine {
                engine.set_timbre(timbre_from_parameter(selected));
            }
            if let Some(engine) = &mut self.engine_b {
                engine.set_timbre(timbre_from_parameter(selected));
            }
            if self.engine.is_some() || self.engine_b.is_some() {
                self.applied_timbre = Some(selected);
            }
        }
    }

    /// Apply only when the host's saved/automated control changes. The core
    /// setter is allocation-free, lock-free, and takes a bounded 0..1 scalar.
    fn sync_resonance(&mut self) {
        let selected = self.params.sympathetic_resonance.value().clamp(0.0, 1.0);
        if self.applied_resonance != Some(selected) {
            if let Some(engine) = &mut self.engine {
                engine.set_sympathetic_resonance(selected);
            }
            if let Some(engine) = &mut self.engine_b {
                engine.set_sympathetic_resonance(selected);
            }
            if self.engine.is_some() || self.engine_b.is_some() {
                self.applied_resonance = Some(selected);
            }
        }
    }

    /// Route engine destructors to a worker so switching large sample libraries
    /// cannot deallocate hundreds of megabytes inside the audio callback.
    fn retire(&self, old: Engine) {
        if let Err(error) = self.retired_sender.try_send(old) {
            // A saturated retirement queue is exceptionally rare (64 engines).
            // Preserve the hard realtime guarantee; this fallback retains the
            // old Engine until process exit rather than freeing on audio.
            match error {
                mpsc::TrySendError::Full(engine) | mpsc::TrySendError::Disconnected(engine) => {
                    std::mem::forget(engine);
                }
            }
        }
    }

    #[inline]
    fn sync_pedals_to(
        engine: &mut Engine,
        sustain_position: u8,
        sostenuto_down: bool,
        soft_pedal_down: bool,
    ) {
        engine.set_sustain_position(sustain_position);
        engine.sostenuto(sostenuto_down);
        engine.soft_pedal(soft_pedal_down);
    }

    fn receive_ready_engine(&mut self) {
        while let Ok(loaded) = self.loaded_receiver.try_recv() {
            if loaded.request.generation != self.ui.status.generation.load(Ordering::Acquire)
                || loaded.request.kind as u8 != self.ui.status.requested.load(Ordering::Acquire)
            {
                self.retire(loaded.engine);
                continue;
            }
            if let Some(old) = self.engine.replace(loaded.engine) {
                self.retire(old);
            }
            // Loaded pianos start with their core's default. Restore the host
            // timbre even when another piano was already using that selection.
            self.applied_timbre = None;
            self.applied_soft_algorithm = None;
            self.sync_soft_algorithm();
            self.sync_timbre();
            self.applied_resonance = None;
            self.sync_resonance();
            self.applied_dyncomp = None;
            self.sync_dynamic_compression();
            self.applied_library_gain = None;
            self.sync_library_gain();
            self.applied_long_sustain = None;
            self.sync_long_sustain();
            // Old voices were already retired with the replaced engine. Sync
            // live MIDI pedal state to the new Rack A engine without leaving
            // `sustain_down` and `sustain_position` out of sync.
            self.sustain_down = self.sustain_position >= 64;
            if let Some(engine) = &mut self.engine {
                Self::sync_pedals_to(
                    engine,
                    self.sustain_position,
                    self.sostenuto_down,
                    self.soft_pedal_down,
                );
            }
            self.ui
                .status
                .active
                .store(loaded.request.kind as u8, Ordering::Release);
            self.ui.status.phase.store(READY, Ordering::Release);
        }
    }

    fn receive_ready_engine_b(&mut self) {
        while let Ok(loaded) = self.loaded_receiver_b.try_recv() {
            if loaded.request.generation != self.ui_b.status.generation.load(Ordering::Acquire)
                || loaded.request.kind as u8 != self.ui_b.status.requested.load(Ordering::Acquire)
            {
                self.retire(loaded.engine);
                continue;
            }
            if let Some(old) = self.engine_b.replace(loaded.engine) {
                self.retire(old);
            }
            if let Some(engine) = &mut self.engine_b {
                configure_engine(engine, &self.params);
                if self.params.rack_b_enabled.value() != 0 {
                    Self::sync_pedals_to(
                        engine,
                        self.sustain_position,
                        self.sostenuto_down,
                        self.soft_pedal_down,
                    );
                }
            }
            self.ui_b
                .status
                .active
                .store(loaded.request.kind as u8, Ordering::Release);
            self.ui_b.status.phase.store(READY, Ordering::Release);
        }
    }

    fn update_rack_b_enabled(&mut self) {
        let enabled = self.params.rack_b_enabled.value() != 0;
        if enabled != self.rack_b_was_enabled {
            if enabled {
                self.rack_b_pending_clear = false;
                if let Some(engine) = &mut self.engine_b {
                    Self::sync_pedals_to(
                        engine,
                        self.sustain_position,
                        self.sostenuto_down,
                        self.soft_pedal_down,
                    );
                }
            } else if self.rack_b_gate <= 0.0 {
                self.rack_b_pending_clear = false;
                if let Some(engine) = &mut self.engine_b {
                    engine.all_notes_off();
                }
            } else {
                // Defer clearing Rack B voices until the 12 ms mute ramp
                // finishes so disabling Rack B mid-note produces zero click.
                self.rack_b_pending_clear = true;
            }
            self.rack_b_was_enabled = enabled;
        }
    }

    /// Called per output frame: bounded CPU, no heap allocation or locks.
    /// The 12ms smoothing prevents clicks when adjusting rack faders or muting Rack B.
    fn render_mixed_frame(&mut self, master_gain: f32) -> [f32; 2] {
        let goal_a = rack_level(self.params.rack_a_level.value());
        let goal_b = rack_level(self.params.rack_b_level.value());
        let goal_pad = if self.pad_was_enabled {
            pad_output_gain(self.params.pad_level.value(), self.pad_active_kind)
        } else {
            0.0
        };
        self.rack_a_smoothed += (goal_a - self.rack_a_smoothed) * self.rack_smoothing_coefficient;
        self.rack_b_smoothed += (goal_b - self.rack_b_smoothed) * self.rack_smoothing_coefficient;
        self.pad_smoothed += (goal_pad - self.pad_smoothed) * self.rack_smoothing_coefficient;
        if self.rack_b_was_enabled {
            self.rack_b_gate = (self.rack_b_gate + self.rack_b_gate_step).min(1.0);
        } else if self.rack_b_gate > 0.0 {
            self.rack_b_gate = (self.rack_b_gate - self.rack_b_gate_step).max(0.0);
        }
        let a = if let Some(engine) = &mut self.engine {
            engine.output_gain = master_gain;
            engine.render_frame()
        } else {
            [0.0; 2]
        };
        let b = if self.rack_b_gate > 0.0 {
            if let Some(engine) = &mut self.engine_b {
                engine.output_gain = master_gain;
                engine.render_frame()
            } else {
                [0.0; 2]
            }
        } else {
            if !self.rack_b_was_enabled && self.rack_b_pending_clear {
                if let Some(engine) = &mut self.engine_b {
                    engine.all_notes_off();
                }
                self.rack_b_pending_clear = false;
            }
            [0.0; 2]
        };
        let piano_mix = mix_racks(
            a,
            b,
            self.rack_a_smoothed,
            self.rack_b_smoothed * self.rack_b_gate,
        );
        let pad = if self.pad_smoothed > 0.00001 {
            self.pad_engine
                .as_mut()
                .map_or([0.0; 2], PadEngine::render_frame)
        } else {
            [0.0; 2]
        };
        [
            piano_mix[0] + pad[0] * self.pad_smoothed * master_gain,
            piano_mix[1] + pad[1] * self.pad_smoothed * master_gain,
        ]
    }

    fn apply_action(&mut self, action: MidiAction) {
        match action {
            MidiAction::NoteOn { note, velocity } => {
                let mapped = remap_velocity(
                    velocity,
                    self.params.velocity_input_min.value(),
                    self.params.velocity_input_max.value(),
                );
                // Only NoteOn with nonzero raw velocity reaches this branch;
                // collect what the EX20A really sends and what the motor uses.
                self.velocity_telemetry.record_note_on(velocity, mapped);
                if let Some(engine) = &mut self.engine {
                    engine.note_on(note, mapped);
                }
                if self.params.rack_b_enabled.value() != 0
                    && let Some(engine) = &mut self.engine_b
                {
                    engine.note_on(note, mapped);
                }
                if self.pad_was_enabled
                    && pad_accepts_note(
                        note,
                        self.params.pad_low_note.value(),
                        self.params.pad_high_note.value(),
                    )
                    && let Some(engine) = &mut self.pad_engine
                {
                    engine.note_on(note, mapped);
                }
            }
            MidiAction::NoteOff(note) => {
                for engine in [&mut self.engine, &mut self.engine_b].into_iter().flatten() {
                    engine.note_off(note);
                }
                if let Some(engine) = &mut self.pad_engine {
                    engine.note_off(note);
                }
            }
            MidiAction::Choke(note) => {
                for engine in [&mut self.engine, &mut self.engine_b].into_iter().flatten() {
                    engine.choke_note(note);
                }
                if let Some(engine) = &mut self.pad_engine {
                    engine.choke_note(note);
                }
            }
            MidiAction::SustainPosition(value) => {
                let value = value.min(127);
                self.sustain_position = value;
                self.sustain_down = value >= 64;
                if let Some(engine) = &mut self.engine {
                    engine.set_sustain_position(value);
                }
                if self.params.rack_b_enabled.value() != 0
                    && let Some(engine) = &mut self.engine_b
                {
                    engine.set_sustain_position(value);
                }
                if let Some(engine) = &mut self.pad_engine {
                    engine.set_sustain_position(value);
                }
            }
            MidiAction::Sostenuto(down) => {
                self.sostenuto_down = down;
                if let Some(engine) = &mut self.engine {
                    engine.sostenuto(down);
                }
                if self.params.rack_b_enabled.value() != 0
                    && let Some(engine) = &mut self.engine_b
                {
                    engine.sostenuto(down);
                } else if !down
                    && let Some(engine) = &mut self.engine_b
                {
                    engine.sostenuto(false);
                }
            }
            MidiAction::SoftPedal(down) => {
                self.soft_pedal_down = down;
                if let Some(engine) = &mut self.engine {
                    engine.soft_pedal(down);
                }
                if self.params.rack_b_enabled.value() != 0
                    && let Some(engine) = &mut self.engine_b
                {
                    engine.soft_pedal(down);
                }
            }
            MidiAction::AllNotesOff => {
                self.sustain_down = false;
                self.sustain_position = 0;
                self.sostenuto_down = false;
                self.soft_pedal_down = false;
                for engine in [&mut self.engine, &mut self.engine_b].into_iter().flatten() {
                    engine.all_notes_off();
                }
                if let Some(engine) = &mut self.pad_engine {
                    engine.all_notes_off();
                }
            }
        }
    }

    /// Hosts may flush MIDI in a process call with zero audio frames. The
    /// regular per-sample event loop does not run in that case; discarding its
    /// NoteOff/CC64 events would leave keys/pedal held until a later event.
    /// The event source remains streaming: no temporary Vec or callback heap.
    fn process_event_flush(&mut self, events: impl Iterator<Item = NoteEvent<()>>) {
        for event in events {
            if let Some(action) = midi_action(event) {
                self.apply_action(action);
            }
        }
    }

    /// The host provides block-relative sample offsets sorted in ascending
    /// order. Consume every event due for the current audio sample *before*
    /// rendering it, without quantizing to the start of a process block.
    #[inline]
    fn process_events_at(
        &mut self,
        sample_index: u32,
        next_event: &mut Option<NoteEvent<()>>,
        mut pull_next: impl FnMut() -> Option<NoteEvent<()>>,
    ) {
        while let Some(event) = *next_event {
            if event.timing() > sample_index {
                break;
            }
            if let Some(action) = midi_action(event) {
                self.apply_action(action);
            }
            *next_event = pull_next();
        }
    }

    /// Per-block control synchronization executed at the top of `Plugin::process()`.
    /// Lock-free and zero-allocation; separated so integration tests can verify
    /// the exact same real-time path under a strict allocation counter.
    fn process_block_control(&mut self) {
        // Host automation or project restoration may change the persisted
        // piano parameter without opening our GUI. This sends a Copy message
        // through a bounded lock-free path; no file operations or decoding.
        let desired = selected_piano(&self.params);
        if desired as u8 != self.ui.status.requested.load(Ordering::Acquire) {
            self.ui.request(desired);
        }
        let desired_b = selected_piano_b(&self.params);
        let enabled_b = self.params.rack_b_enabled.value() != 0;
        let phase_b = self.ui_b.status.phase.load(Ordering::Acquire);
        if desired_b as u8 != self.ui_b.status.requested.load(Ordering::Acquire)
            || (enabled_b
                && self.engine_b.is_none()
                && (phase_b == UNLOADED || (phase_b == FAILED && !self.rack_b_was_enabled)))
        {
            self.ui_b.request(desired_b);
        }
        // Change engines at block boundary only, discarding previous voices.
        self.receive_ready_engine();
        self.receive_ready_engine_b();
        self.update_rack_b_enabled();
        self.sync_pad();
        // Host automation can change Timbre without reopening the GUI; this
        // calls only the RT-safe mode setter, never audio decoding or file I/O.
        self.sync_soft_algorithm();
        self.sync_timbre();
        self.sync_resonance();
        self.sync_dynamic_compression();
        self.sync_library_gain();
        self.sync_long_sustain();
    }
}

/// Real-time audio callback audit harness used by `tests/rt_no_alloc.rs` to
/// prove zero heap allocations / deallocations across Dual Rack A+B, MIDI
/// dispatch, parameter sync, and block-boundary hot-swap retirement.
#[doc(hidden)]
pub mod rt_audit {
    use super::*;
    pub use crate::pad_sampler::PadEngine;

    pub struct Harness {
        plugin: NordPiano,
        alt_params: Arc<NordParams>,
        retire_handle: Option<std::thread::JoinHandle<()>>,
        pad_retire_handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Harness {
        fn build_params(rack_b_enabled: i32, pad_enabled: i32) -> NordParams {
            NordParams {
                rack_b_enabled: IntParam::new(
                    "Rack B Enabled",
                    rack_b_enabled,
                    IntRange::Linear { min: 0, max: 1 },
                ),
                rack_a_level: IntParam::new(
                    "Rack A Volume",
                    100,
                    IntRange::Linear { min: 0, max: 100 },
                ),
                rack_b_level: IntParam::new(
                    "Rack B Volume",
                    70,
                    IntRange::Linear { min: 0, max: 100 },
                ),
                pad_enabled: IntParam::new(
                    "PAD Rack Enabled",
                    pad_enabled,
                    IntRange::Linear { min: 0, max: 1 },
                ),
                pad_level: IntParam::new("PAD Volume", 50, IntRange::Linear { min: 0, max: 100 }),
                pad_attack: FloatParam::new(
                    "PAD Attack",
                    0.005,
                    FloatRange::Linear { min: 0.0, max: 4.0 },
                ),
                pad_release: FloatParam::new(
                    "PAD Release",
                    1.5,
                    FloatRange::Linear {
                        min: 0.05,
                        max: 8.0,
                    },
                ),
                ..Default::default()
            }
        }

        pub fn new(rack_a: Engine, rack_b: Engine, sample_rate: f64) -> Self {
            let mut plugin = NordPiano {
                params: Arc::new(Self::build_params(1, 0)),
                engine: Some(rack_a),
                engine_b: Some(rack_b),
                pad_rate: sample_rate,
                rack_b_was_enabled: true,
                rack_b_gate: 1.0,
                rack_b_gate_step: (1.0 / (sample_rate * RACK_B_MUTE_FADE_SECONDS).max(1.0)) as f32,
                rack_smoothing_coefficient: 1.0 - (-1.0 / (sample_rate * 0.012)).exp() as f32,
                ..Default::default()
            };
            let alt_params = Arc::new(Self::build_params(0, 0));
            plugin
                .ui
                .sample_rate_bits
                .store(sample_rate.to_bits(), Ordering::Release);
            plugin
                .ui_b
                .sample_rate_bits
                .store(sample_rate.to_bits(), Ordering::Release);
            plugin.ui.status.phase.store(READY, Ordering::Release);
            plugin.ui_b.status.phase.store(READY, Ordering::Release);
            let retire_handle = plugin.retired_receiver.take().map(|rx| {
                std::thread::spawn(move || {
                    while let Ok(old) = rx.recv() {
                        drop(old);
                    }
                })
            });
            let pad_retire_handle = plugin.pad_retired_receiver.take().map(|rx| {
                std::thread::spawn(move || {
                    while let Ok(old) = rx.recv() {
                        drop(old);
                    }
                })
            });
            Self {
                plugin,
                alt_params,
                retire_handle,
                pad_retire_handle,
            }
        }

        /// Install a pre-decoded `PadEngine` before entering the real-time audit section.
        pub fn with_pad(mut self, mut pad: PadEngine) -> Self {
            let rack_b_on = i32::from(self.plugin.params.rack_b_enabled.value() != 0);
            self.plugin.params = Arc::new(Self::build_params(rack_b_on, 1));
            self.alt_params = Arc::new(Self::build_params(1 - rack_b_on, 1));
            let kind = selected_pad(&self.plugin.params);
            pad.set_attack_release(
                self.plugin.params.pad_attack.value(),
                self.plugin.params.pad_release.value(),
            );
            self.plugin.pad_active_kind = kind;
            self.plugin.pad_was_enabled = true;
            self.plugin.pad_smoothed =
                pad_output_gain(self.plugin.params.pad_level.value(), kind);
            self.plugin
                .pad_requested
                .store(kind as u8, Ordering::Release);
            self.plugin.pad_phase.store(PAD_READY, Ordering::Release);
            self.plugin.pad_engine = Some(pad);
            self
        }

        /// Toggle Rack B enable state with zero heap allocation or deallocation
        /// by swapping pre-allocated parameter snapshots.
        pub fn set_rack_b_enabled(&mut self, enabled: bool) {
            if (self.plugin.params.rack_b_enabled.value() != 0) != enabled {
                std::mem::swap(&mut self.plugin.params, &mut self.alt_params);
            }
        }

        pub fn rack_b_gate(&self) -> f32 {
            self.plugin.rack_b_gate
        }

        /// Enqueue an already-prepared replacement engine for Rack A (simulating
        /// the background loader thread completing before the next audio block).
        pub fn stage_rack_a_hot_swap(&self, replacement: Engine, sample_rate: f64) {
            let kind = selected_piano(&self.plugin.params);
            let generation = self
                .plugin
                .ui
                .status
                .generation
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            self.plugin
                .ui
                .status
                .requested
                .store(kind as u8, Ordering::Release);
            let _ = self.plugin.loaded_sender.try_send(Loaded {
                request: Request {
                    kind,
                    generation,
                    sample_rate,
                },
                engine: replacement,
            });
        }

        /// Enqueue an already-prepared replacement engine for Rack B.
        pub fn stage_rack_b_hot_swap(&self, replacement: Engine, sample_rate: f64) {
            let kind = selected_piano_b(&self.plugin.params);
            let generation = self
                .plugin
                .ui_b
                .status
                .generation
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            self.plugin
                .ui_b
                .status
                .requested
                .store(kind as u8, Ordering::Release);
            let _ = self.plugin.loaded_sender_b.try_send(Loaded {
                request: Request {
                    kind,
                    generation,
                    sample_rate,
                },
                engine: replacement,
            });
        }

        /// Execute the exact per-block real-time sequence run inside `Plugin::process()`.
        pub fn process_block(
            &mut self,
            left: &mut [f32],
            right: &mut [f32],
            events: &[NoteEvent<()>],
        ) {
            self.plugin.process_block_control();
            let frames = left.len().min(right.len());
            if frames == 0 {
                self.plugin.process_event_flush(events.iter().copied());
                return;
            }
            let mut cursor = 0usize;
            let mut next_event = events.first().copied();
            if next_event.is_some() {
                cursor = 1;
            }
            for sample_index in 0..frames {
                self.plugin
                    .process_events_at(sample_index as u32, &mut next_event, || {
                        let ev = events.get(cursor).copied();
                        if ev.is_some() {
                            cursor += 1;
                        }
                        ev
                    });
                let gain = util::db_to_gain(self.plugin.params.output_gain.smoothed.next());
                let stereo = self.plugin.render_mixed_frame(gain);
                left[sample_index] = stereo[0];
                right[sample_index] = stereo[1];
            }
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            // Drop plugin first so retired_sender closes and retire thread exits cleanly.
            let dummy = NordPiano::default();
            let old = std::mem::replace(&mut self.plugin, dummy);
            drop(old);
            if let Some(handle) = self.retire_handle.take() {
                let _ = handle.join();
            }
            if let Some(handle) = self.pad_retire_handle.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Plugin for NordPiano {
    const NAME: &'static str = "Nord";
    const VENDOR: &'static str = "Independent PCM Research";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: None,
        main_output_channels: NonZeroU32::new(2),
        ..AudioIOLayout::const_default()
    }];

    // MidiConfig::Basic omits CC64 in VST3; MidiCCs exposes VST3's CC parameters.
    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn filter_state(state: &mut PluginState) {
        if let Some(editor_state) = state.fields.get_mut("editor-state") {
            migrate_small_editor_size(editor_state);
        }
        // A host may initialize this instance while NORD_NPNO_PATH selects
        // EP8/DX7, and then restore a *legacy* saved session containing only
        // the original `piano` parameter. Force `electric=0` for these older
        // sessions so their acoustic selection wins over the launcher default.
        // New sessions with a saved `electric` value are left untouched.
        if state.params.contains_key("piano") {
            state
                .params
                .entry("electric".to_owned())
                .or_insert(nih_plug::wrapper::state::ParamValue::I32(0));
            // Legacy projects predate NPNO header-gain playback. Preserve their
            // saved loudness/mix on restore; the UI offers an explicit ON
            // button for the newly verified library gain. Fresh plugin
            // instances default ON, and sessions that saved ON remain ON.
            state
                .params
                .entry("ngain".to_owned())
                .or_insert(nih_plug::wrapper::state::ParamValue::I32(0));
            // An older project must not silently extend the life of held
            // voices. Restore its original finite tail until opted in.
            state
                .params
                .entry("longsus".to_owned())
                .or_insert(nih_plug::wrapper::state::ParamValue::I32(0));
            // The old "timbre=Soft" was a shelf EQ. It must NOT silently
            // become a sample-layer switch when recalling legacy sessions.
            state
                .params
                .entry("softalgo".to_owned())
                .or_insert(nih_plug::wrapper::state::ParamValue::I32(0));
        }
    }

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        // Eg ui/OpenGL may not start on the original Intel GMA 4500 graphics
        // of the STI IS1412. The host's native generic parameter controls
        // remain available; audio, automation, and rack selection still work.
        if safe_mode_requested() {
            return None;
        }
        let params = Arc::clone(&self.params);
        let bridge = Arc::clone(&self.ui);
        let bridge_b = Arc::clone(&self.ui_b);
        let velocity_telemetry = Arc::clone(&self.velocity_telemetry);
        let pad_phase = Arc::clone(&self.pad_phase);
        let pad_error = Arc::clone(&self.pad_error);
        create_egui_editor(
            Arc::clone(&params.editor_state),
            (),
            |context, _| ui_panel::install_theme(context),
            move |context, setter, _| {
                ui_panel::draw(
                    context,
                    setter,
                    &ui_panel::UiView {
                        params: &params,
                        bridge: &bridge,
                        bridge_b: &bridge_b,
                        telemetry: &velocity_telemetry,
                        pad_phase: &pad_phase,
                        pad_error: &pad_error,
                    },
                );
                // Needed because decoding takes seconds and no UI event fires
                // automatically when the background loader completes.
                context.request_repaint_after(Duration::from_millis(150));
            },
        )
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        // Initialize must finish all loading before returning true. Offline
        // REAPER render starts processing immediately and may run faster than
        // wall clock, so a detached loader caused entire silent WAV exports.
        // Decode and build the sinc table here, outside process().
        self.engine = None;
        self.engine_b = None;
        if let Some(old) = self.pad_engine.take() {
            self.retire_pad(old);
        }
        self.pad_rate = f64::from(buffer_config.sample_rate);
        let selected_pad = selected_pad(&self.params);
        self.pad_active_kind = selected_pad;
        self.pad_was_enabled = self.params.pad_enabled.value() != 0;
        self.pad_smoothed = if self.pad_was_enabled {
            pad_output_gain(self.params.pad_level.value(), selected_pad)
        } else {
            0.0
        };
        self.pad_generation.fetch_add(1, Ordering::AcqRel);
        self.pad_requested
            .store(selected_pad as u8, Ordering::Release);
        self.pad_phase.store(PAD_UNLOADED, Ordering::Release);
        self.applied_timbre = None;
        self.applied_soft_algorithm = None;
        self.applied_resonance = None;
        self.applied_dyncomp = None;
        self.applied_library_gain = None;
        self.applied_long_sustain = None;
        self.sustain_down = false;
        self.sustain_position = 0;
        self.sostenuto_down = false;
        self.soft_pedal_down = false;
        self.rack_b_was_enabled = self.params.rack_b_enabled.value() != 0;
        self.rack_b_gate = if self.rack_b_was_enabled { 1.0 } else { 0.0 };
        self.rack_b_gate_step =
            (1.0 / (f64::from(buffer_config.sample_rate) * RACK_B_MUTE_FADE_SECONDS).max(1.0))
                as f32;
        self.rack_b_pending_clear = false;
        self.rack_a_smoothed = rack_level(self.params.rack_a_level.value());
        self.rack_b_smoothed = rack_level(self.params.rack_b_level.value());
        self.rack_smoothing_coefficient =
            1.0 - (-1.0 / (f64::from(buffer_config.sample_rate) * 0.012)).exp() as f32;
        self.ui.status.generation.fetch_add(1, Ordering::AcqRel);
        self.ui_b.status.generation.fetch_add(1, Ordering::AcqRel);
        self.ui.sample_rate_bits.store(
            f64::from(buffer_config.sample_rate).to_bits(),
            Ordering::Release,
        );
        self.ui_b.sample_rate_bits.store(
            f64::from(buffer_config.sample_rate).to_bits(),
            Ordering::Release,
        );
        let selected = selected_piano(&self.params);
        let selected_b = selected_piano_b(&self.params);
        self.ui
            .status
            .requested
            .store(selected as u8, Ordering::Release);
        self.ui.status.phase.store(LOADING, Ordering::Release);
        self.ui_b
            .status
            .requested
            .store(selected_b as u8, Ordering::Release);
        self.ui_b.status.phase.store(UNLOADED, Ordering::Release);
        let root = match selection::sample_directory() {
            Ok(root) => root,
            Err(error) => {
                eprintln!("Nord PCM Research: {error}");
                if let Ok(mut message) = self.ui.status.error.lock() {
                    *message = error;
                }
                self.ui.status.phase.store(FAILED, Ordering::Release);
                self.ui_b.status.phase.store(FAILED, Ordering::Release);
                // Keep the plugin alive without an NPNO library instead of
                // rejecting activation of the entire REAPER track. The user
                // can configure NORD_NPNO_DIR and reopen the plugin. This is
                // particularly valuable for USB-based first-time Windows
                // testing when the sample drive has a new drive letter.
                return true;
            }
        };
        let configured = selection::configured_file().ok();
        let catalog = selection::SlotCatalog::discover(
            &root,
            configured.as_deref(),
            selection::has_explicit_directory(),
        );
        self.ui.status.set_catalog(catalog.clone());
        self.ui_b.status.set_catalog(catalog.clone());
        if safe_mode_requested() {
            eprintln!("Nord SAFE MODE: generic host UI and background bank/PAD loading enabled");
            self.ui.status.phase.store(UNLOADED, Ordering::Release);
            self.ui_b.status.phase.store(UNLOADED, Ordering::Release);
            self.start_safe_mode_workers(root);
            self.ui.request(selected);
            if self.rack_b_was_enabled {
                self.ui_b.request(selected_b);
            }
            if self.pad_was_enabled {
                self.request_pad(selected_pad);
            }
            return true;
        }
        let prepared = match catalog.target_for(selected) {
            Some(target) => {
                selection::prepare_engine_target(target, f64::from(buffer_config.sample_rate))
            }
            None => selection::prepare_engine(
                &root.join(selected.filename()),
                f64::from(buffer_config.sample_rate),
            ),
        };
        match prepared {
            Ok(engine) => {
                self.ui.status.set_active_label(&engine);
                self.engine = Some(engine);
                self.sync_soft_algorithm();
                self.sync_timbre();
                self.sync_resonance();
                self.sync_dynamic_compression();
                self.sync_library_gain();
                self.sync_long_sustain();
                self.ui
                    .status
                    .active
                    .store(selected as u8, Ordering::Release);
                self.ui.status.phase.store(READY, Ordering::Release);
                // Sessions saved with an active layer must render both racks
                // immediately, including faster-than-real-time offline bounces.
                if self.rack_b_was_enabled {
                    let prepared_b = match catalog.target_for(selected_b) {
                        Some(target) => selection::prepare_engine_target(
                            target,
                            f64::from(buffer_config.sample_rate),
                        ),
                        None => selection::prepare_engine(
                            &root.join(selected_b.filename()),
                            f64::from(buffer_config.sample_rate),
                        ),
                    };
                    match prepared_b {
                        Ok(mut second) => {
                            configure_engine(&mut second, &self.params);
                            self.ui_b.status.set_active_label(&second);
                            self.engine_b = Some(second);
                            self.ui_b
                                .status
                                .active
                                .store(selected_b as u8, Ordering::Release);
                            self.ui_b.status.phase.store(READY, Ordering::Release);
                        }
                        Err(error) => {
                            eprintln!("Nord PCM Rack B: {error}");
                            if let Ok(mut message) = self.ui_b.status.error.lock() {
                                *message = error;
                            }
                            self.ui_b.status.phase.store(FAILED, Ordering::Release);
                        }
                    }
                }
                // Offline DAW rendering may begin immediately. Saved projects
                // with PAD ON must have their sample voices ready in block zero.
                if self.pad_was_enabled {
                    match PadEngine::load(
                        &pad_file(&root, selected_pad),
                        f64::from(buffer_config.sample_rate),
                    ) {
                        Ok(mut pad) => {
                            pad.set_attack_release(
                                self.params.pad_attack.value(),
                                self.params.pad_release.value(),
                            );
                            self.pad_engine = Some(pad);
                            self.pad_phase.store(PAD_READY, Ordering::Release);
                        }
                        Err(error) => {
                            eprintln!("Nord PAD Rack: {error}");
                            if let Ok(mut message) = self.pad_error.lock() {
                                *message = error;
                            }
                            self.pad_phase.store(PAD_FAILED, Ordering::Release);
                        }
                    }
                }
                // Start workers only once. initialize() may be called again when
                // host rate changes; the switch worker uses per-request rate.
                self.start_safe_mode_workers(root);
                true
            }
            Err(error) => {
                eprintln!("Nord PCM Research: {error}");
                if let Ok(mut message) = self.ui.status.error.lock() {
                    *message = error;
                }
                self.ui.status.phase.store(FAILED, Ordering::Release);
                self.start_safe_mode_workers(root);
                true
            }
        }
    }

    fn reset(&mut self) {
        self.sustain_down = false;
        self.sustain_position = 0;
        self.sostenuto_down = false;
        self.soft_pedal_down = false;
        self.rack_b_gate = if self.rack_b_was_enabled { 1.0 } else { 0.0 };
        self.rack_b_pending_clear = false;
        for engine in [&mut self.engine, &mut self.engine_b].into_iter().flatten() {
            engine.all_notes_off();
        }
        if let Some(engine) = &mut self.pad_engine {
            engine.all_notes_off();
        }
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        self.process_block_control();
        if buffer.is_empty() {
            self.process_event_flush(std::iter::from_fn(|| context.next_event()));
            return ProcessStatus::KeepAlive;
        }
        let mut next_event = context.next_event();
        for (sample_index, channel_samples) in buffer.iter_samples().enumerate() {
            self.process_events_at(sample_index as u32, &mut next_event, || {
                context.next_event()
            });

            // Sum independent stereo engines after their individual rack faders.
            // Keep master gain as the core's output scalar exactly once per rack.
            let gain = util::db_to_gain(self.params.output_gain.smoothed.next());
            let stereo = self.render_mixed_frame(gain);
            for (channel, sample) in channel_samples.into_iter().enumerate() {
                *sample = stereo[channel.min(1)];
            }
        }

        // Keeping the instrument alive is useful for long natural decay and
        // new MIDI notes in hosts that suspend silent processors.
        ProcessStatus::KeepAlive
    }
}

impl ClapPlugin for NordPiano {
    const CLAP_ID: &'static str = "org.independent-pcm-research.nord-pcm";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("Open-source Rust DSP piano engine (SF2 / SFZ / NPNO)");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::Instrument,
        ClapFeature::Synthesizer,
        ClapFeature::Stereo,
    ];
}

impl Vst3Plugin for NordPiano {
    const VST3_CLASS_ID: [u8; 16] = *b"NordPCMResearch1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Instrument, Vst3SubCategory::Synth];
}

nih_export_clap!(NordPiano);

mod vst3_export {
    #![allow(semicolon_in_expressions_from_non_local_macros)]
    use super::NordPiano;
    use nih_plug::nih_export_vst3;
    nih_export_vst3!(NordPiano);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_saved_reaper_editor_is_upgraded_without_losing_other_state() {
        let mut state = PluginState {
            version: "0.1.0".to_owned(),
            params: Default::default(),
            fields: [(
                "editor-state".to_owned(),
                "{\"size\":[505,330],\"user_custom\":\"kept\"}".to_owned(),
            )]
            .into(),
        };
        NordPiano::filter_state(&mut state);
        assert_eq!(
            state.fields.get("editor-state").unwrap(),
            "{\"size\":[1120,780],\"user_custom\":\"kept\"}"
        );
        assert!(
            state.params.is_empty(),
            "restoring editor size must not touch audio params"
        );
        let mut tall_old = "{\"size\":[505,825]}".to_owned();
        assert!(migrate_small_editor_size(&mut tall_old));
        assert_eq!(tall_old, "{\"size\":[1120,780]}");
    }

    #[test]
    fn existing_large_or_unknown_editor_state_is_preserved() {
        for old in [
            "{\"size\":[1094,730],\"aux\":1}",
            "{\"size\":[1200,680]}",
            "{\"size\":[\"not numeric\",330]}",
            "{\"other_field\":[505,330]}",
        ] {
            let mut saved = old.to_string();
            assert!(!migrate_small_editor_size(&mut saved));
            assert_eq!(saved, old);
        }
    }

    fn note_on(velocity: f32) -> NoteEvent<()> {
        NoteEvent::NoteOn {
            timing: 0,
            channel: 0,
            voice_id: None,
            note: 60,
            velocity,
        }
    }

    fn cc(cc: u8, value: f32) -> NoteEvent<()> {
        NoteEvent::MidiCC {
            timing: 0,
            channel: 0,
            cc,
            value,
        }
    }

    fn choke(note: u8) -> NoteEvent<()> {
        NoteEvent::Choke {
            timing: 0,
            channel: 0,
            voice_id: None,
            note,
        }
    }

    #[test]
    fn normalized_velocities_and_zero_velocity_note_off() {
        assert_eq!(midi_action(note_on(0.0)), Some(MidiAction::NoteOff(60)));
        assert_eq!(
            midi_action(note_on(1.0)),
            Some(MidiAction::NoteOn {
                note: 60,
                velocity: 127
            })
        );
        assert_eq!(
            midi_action(note_on(64.0 / 127.0)),
            Some(MidiAction::NoteOn {
                note: 60,
                velocity: 64
            })
        );
        assert_eq!(
            midi_action(note_on(0.001)),
            Some(MidiAction::NoteOn {
                note: 60,
                velocity: 1
            })
        );
    }

    #[test]
    fn invalid_midi_floats_do_not_create_phantom_note_off_or_lift_pedal() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.001] {
            assert_eq!(midi_action(note_on(value)), None);
            assert_eq!(midi_action(cc(64, value)), None);
        }
        // Legitimate velocity zero is still NoteOff, not a suppressed event.
        assert_eq!(midi_action(note_on(0.0)), Some(MidiAction::NoteOff(60)));
        assert_eq!(
            midi_action(cc(64, 0.0)),
            Some(MidiAction::SustainPosition(0))
        );
    }

    #[test]
    fn hard_choke_is_distinct_from_note_off_and_never_counts_as_note_on() {
        assert_eq!(midi_action(choke(60)), Some(MidiAction::Choke(60)));
        assert_eq!(midi_action(note_on(0.0)), Some(MidiAction::NoteOff(60)));
        let mut plugin = NordPiano::default();
        plugin.process_event_flush([note_on(81.0 / 127.0), choke(60)].into_iter());
        assert_eq!(plugin.velocity_telemetry.snapshot().raw_last, 81);
        assert!(!plugin.sustain_down);
    }

    #[test]
    fn optional_real_choke_damps_one_note_without_spawning_release_or_killing_chord() {
        let Some(file) = std::env::var_os("NORD_TEST_NPNO") else {
            return;
        };
        let path = std::fs::canonicalize(file).expect("NORD_TEST_NPNO must exist");
        let mut plugin = NordPiano {
            engine: Some(selection::prepare_engine(&path, 48_000.0).unwrap()),
            ..Default::default()
        };
        plugin.apply_action(MidiAction::NoteOn {
            note: 60,
            velocity: 100,
        });
        plugin.apply_action(MidiAction::NoteOn {
            note: 64,
            velocity: 100,
        });
        assert_eq!(plugin.engine.as_ref().unwrap().active_voices(), 2);
        plugin.apply_action(MidiAction::Choke(60));
        let engine = plugin.engine.as_mut().unwrap();
        // The engine's per-key 6ms choke retires only key 60. If this were
        // mapped to NoteOff, an NPNO release stroke would stay alive instead.
        for _ in 0..1_024 {
            let audio = engine.render_frame();
            assert!(audio.into_iter().all(f32::is_finite));
        }
        assert_eq!(engine.active_voices(), 1, "other chord key must continue");
        engine.choke_note(64);
        for _ in 0..1_024 {
            engine.render_frame();
        }
        assert_eq!(
            engine.active_voices(),
            0,
            "choke must not spawn release PCM"
        );
    }

    #[test]
    fn zero_frame_host_flush_processes_midi_without_dropping_pedal_or_notes() {
        let mut plugin = NordPiano::default();
        assert!(!plugin.sustain_down);
        plugin.process_event_flush(
            [note_on(77.0 / 127.0), cc(64, 1.0), note_on(f32::NAN)].into_iter(),
        );
        let observed = plugin.velocity_telemetry.snapshot();
        assert_eq!(observed.raw_last, 77);
        assert_eq!(observed.effective, 77);
        assert!(plugin.sustain_down);
        // The engine may be missing during asynchronous preparation. We still
        // consume CC/note events safely with no PCM samples or allocations.
        plugin.process_event_flush([note_on(0.0), cc(64, 0.0)].into_iter());
        assert!(!plugin.sustain_down);
        assert_eq!(plugin.velocity_telemetry.snapshot(), observed);
    }

    #[test]
    fn midi_host_sample_offsets_are_applied_before_exact_frame_not_block_start() {
        let note_at = |timing: u32, velocity: f32| NoteEvent::NoteOn {
            timing,
            channel: 0,
            voice_id: None,
            note: 60,
            velocity,
        };
        let cc_at = |timing: u32, value: f32| NoteEvent::MidiCC {
            timing,
            channel: 0,
            cc: 64,
            value,
        };
        // Out-of-order host event streams are forbidden by the NIH-plug
        // contract. Test sorted, same-offset, and buffer-boundary events.
        let events = [
            note_at(4, 65.0 / 127.0),
            note_at(4, 0.0), // valid NoteOff at same sample, order preserved
            cc_at(9, 1.0),
            cc_at(9, 0.0),
            note_at(11, 117.0 / 127.0),
        ];
        let mut incoming = events.into_iter();
        let mut next = incoming.next();
        let mut plugin = NordPiano::default();
        for frame in 0..11 {
            plugin.process_events_at(frame, &mut next, || incoming.next());
            let stats = plugin.velocity_telemetry.snapshot();
            if frame < 4 {
                assert_eq!(stats.raw_last, 0, "early MIDI at sample {frame}");
            } else {
                assert_eq!(stats.raw_last, 65);
            }
            // NoteOff and sustain up/down in the same frame preserve ordering;
            // neither modifies velocity statistics.
            assert!(!plugin.sustain_down);
        }
        assert_eq!(next.unwrap().timing(), 11);
        plugin.process_events_at(11, &mut next, || incoming.next());
        assert_eq!(plugin.velocity_telemetry.snapshot().raw_last, 117);
        assert!(next.is_none());
    }

    #[test]
    fn sustain_cc64_obeys_seven_bit_threshold() {
        assert_eq!(
            midi_action(cc(64, 63.0 / 127.0)),
            Some(MidiAction::SustainPosition(63))
        );
        assert_eq!(
            midi_action(cc(64, 64.0 / 127.0)),
            Some(MidiAction::SustainPosition(64))
        );
        assert_eq!(
            midi_action(cc(64, 1.0)),
            Some(MidiAction::SustainPosition(127))
        );
        assert_eq!(midi_action(cc(1, 1.0)), None);
        assert_eq!(midi_action(cc(123, 0.0)), Some(MidiAction::AllNotesOff));
    }

    #[test]
    fn expressive_pedals_keep_continuous_cc64_and_distinct_cc66_cc67() {
        assert_eq!(
            midi_action(cc(64, 1.0 / 127.0)),
            Some(MidiAction::SustainPosition(1))
        );
        assert_eq!(
            midi_action(cc(64, 48.0 / 127.0)),
            Some(MidiAction::SustainPosition(48))
        );
        assert_eq!(midi_action(cc(66, 1.0)), Some(MidiAction::Sostenuto(true)));
        assert_eq!(midi_action(cc(66, 0.0)), Some(MidiAction::Sostenuto(false)));
        assert_eq!(midi_action(cc(67, 1.0)), Some(MidiAction::SoftPedal(true)));
        assert_eq!(midi_action(cc(67, 0.0)), Some(MidiAction::SoftPedal(false)));
        assert_eq!(midi_action(cc(65, 1.0)), None);
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.01] {
            for controller in [64, 66, 67] {
                assert_eq!(midi_action(cc(controller, value)), None);
            }
        }
        let mut plugin = NordPiano::default();
        plugin.process_event_flush([cc(64, 48.0 / 127.0), cc(66, 1.0), cc(67, 1.0)].into_iter());
        assert!(!plugin.sustain_down);
        plugin.process_event_flush([cc(64, 96.0 / 127.0)].into_iter());
        assert!(plugin.sustain_down);
    }

    #[test]
    fn master_gain_defaults_to_unity_without_extra_attenuation() {
        let gain = NordParams::default().output_gain.value();
        assert_eq!(gain, 0.0);
        assert_eq!(util::db_to_gain(gain), 1.0);
    }

    #[test]
    fn layered_rack_levels_are_linear_stereo_and_old_sessions_start_with_b_off() {
        let params = NordParams::default();
        assert_eq!(params.rack_a_level.value(), 100);
        assert_eq!(params.rack_b_level.value(), 75);
        assert_eq!(params.rack_b_enabled.value(), 0);
        assert_eq!(rack_level(0), 0.0);
        assert_eq!(rack_level(100), 1.0);
        assert_eq!(rack_level(-1), 0.0);
        assert_eq!(rack_level(101), 1.0);
        let a = [0.2, -0.4];
        let b = [0.6, 0.8];
        assert_eq!(mix_racks(a, b, 1.0, 0.0), a);
        assert_eq!(mix_racks(a, b, 0.0, 1.0), b);
        assert_eq!(mix_racks(a, b, 0.0, 0.0), [0.0, 0.0]);
        let mixed = mix_racks(a, b, 0.5, 0.5);
        assert!((mixed[0] - 0.4).abs() < 1e-6);
        assert!((mixed[1] - 0.2).abs() < 1e-6);
    }

    #[test]
    fn pad_rack_calibrates_the_two_recording_levels_without_changing_saved_fader_range() {
        let warm = pad_output_gain(100, PadKind::Warm1);
        let super_m = pad_output_gain(100, PadKind::SuperM);
        assert!((warm - 2.5118864).abs() < 1e-5);
        assert!((super_m - 10.0).abs() < 1e-5);
        assert!((pad_output_gain(38, PadKind::Warm1) - warm * 0.38).abs() < 1e-6);
        assert!((pad_output_gain(38, PadKind::SuperM) - super_m * 0.38).abs() < 1e-6);
        for kind in [PadKind::Warm1, PadKind::SuperM] {
            assert_eq!(pad_output_gain(0, kind), 0.0);
            assert_eq!(pad_output_gain(-5, kind), 0.0);
            assert_eq!(pad_output_gain(200, kind), pad_output_gain(100, kind));
            for level in 1..=100 {
                assert!(pad_output_gain(level, kind) > pad_output_gain(level - 1, kind));
            }
        }
        // Saved host automation still maps 0..100 to the exact same integer.
        let range = IntRange::Linear { min: 0, max: 100 };
        for level in [0, 10, 38, 75, 100] {
            assert_eq!(range.unnormalize(level as f32 / 100.0), level);
        }
    }

    #[test]
    fn pad_key_limit_is_inclusive_and_supports_reversed_notes() {
        assert!(pad_accepts_note(0, 0, 127));
        assert!(pad_accepts_note(127, 0, 127));
        assert!(pad_accepts_note(60, 60, 72));
        assert!(pad_accepts_note(72, 60, 72));
        assert!(!pad_accepts_note(59, 60, 72));
        assert!(!pad_accepts_note(73, 60, 72));
        assert_eq!(pad_accepts_note(65, 72, 60), pad_accepts_note(65, 60, 72));
        assert_eq!(pad_accepts_note(59, 72, 60), pad_accepts_note(59, 60, 72));
        assert!(!pad_accepts_note(62, 64, 64));
        assert!(pad_accepts_note(64, 64, 64));
        assert!(pad_accepts_note(0, -20, 4));
        assert!(pad_accepts_note(127, 126, 200));
    }

    #[test]
    fn pad_key_limits_default_to_full_keyboard_only_on_pad() {
        let params = NordParams::default();
        assert_eq!(params.pad_low_note.value(), 0);
        assert_eq!(params.pad_high_note.value(), 127);
        for note in 0..=127 {
            assert!(pad_accepts_note(
                note,
                params.pad_low_note.value(),
                params.pad_high_note.value()
            ));
        }
    }

    #[test]
    fn fantasia_bank_switch_keeps_existing_pad_automation_mapping() {
        let mut params = NordParams::default();
        assert_eq!(selected_pad(&params), PadKind::Warm1);
        let original_host_range = IntRange::Linear { min: 0, max: 2 };
        assert_eq!(original_host_range.unnormalize(0.5), 1); // Super M
        assert_eq!(original_host_range.unnormalize(1.0), 2); // Bells
        params.pad_kind = IntParam::new("PAD Sound", 2, original_host_range);
        assert_eq!(selected_pad(&params), PadKind::Bells);
        params.bell_mode = IntParam::new(
            "Fantasia Bells Library",
            1,
            IntRange::Linear { min: 0, max: 1 },
        );
        assert_eq!(selected_pad(&params), PadKind::BellsClassic);
        // The bell mode does not change either NMSP pad's selection.
        params.pad_kind = IntParam::new("PAD Sound", 1, IntRange::Linear { min: 0, max: 2 });
        assert_eq!(selected_pad(&params), PadKind::SuperM);
        for (mode, expected) in [
            (1, PadKind::Ambiance1),
            (2, PadKind::BlackUpright),
            (3, PadKind::HammondOrgan),
        ] {
            params.sf2_extra = IntParam::new(
                "Additional SF2 Library",
                mode,
                IntRange::Linear { min: 0, max: 3 },
            );
            assert_eq!(selected_pad(&params), expected);
        }
        params.sf2_extra = IntParam::new(
            "Additional SF2 Library",
            0,
            IntRange::Linear { min: 0, max: 3 },
        );
        assert_eq!(selected_pad(&params), PadKind::SuperM);
    }

    #[test]
    fn optional_real_layer_uses_two_independent_piano_engines_and_mixes_samples() {
        let Some(root) = std::env::var_os("NORD_TEST_LAYER_DIR") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let a_path = root.join(PianoKind::Ep8Nefertiti.filename());
        let b_path = root.join(PianoKind::Dx7FullTines.filename());
        let mut plugin = NordPiano::default();
        let params = NordParams {
            rack_b_enabled: IntParam::new("Rack B Enabled", 1, IntRange::Linear { min: 0, max: 1 }),
            rack_a_level: IntParam::new("Rack A Volume", 80, IntRange::Linear { min: 0, max: 100 }),
            rack_b_level: IntParam::new("Rack B Volume", 65, IntRange::Linear { min: 0, max: 100 }),
            ..Default::default()
        };
        plugin.params = Arc::new(params);
        let mut a = selection::prepare_engine(&a_path, 48_000.0).unwrap();
        let mut b = selection::prepare_engine(&b_path, 48_000.0).unwrap();
        let mut expected_a = selection::prepare_engine(&a_path, 48_000.0).unwrap();
        let mut expected_b = selection::prepare_engine(&b_path, 48_000.0).unwrap();
        for engine in [&mut a, &mut b, &mut expected_a, &mut expected_b] {
            configure_engine(engine, &plugin.params);
        }
        plugin.engine = Some(a);
        plugin.engine_b = Some(b);
        plugin.update_rack_b_enabled();
        plugin.rack_smoothing_coefficient = 1.0;
        plugin.apply_action(MidiAction::NoteOn {
            note: 60,
            velocity: 110,
        });
        expected_a.note_on(60, 110);
        expected_b.note_on(60, 110);
        assert_eq!(plugin.engine.as_ref().unwrap().active_voices(), 1);
        assert_eq!(plugin.engine_b.as_ref().unwrap().active_voices(), 1);

        let mut difference_from_a = 0.0_f64;
        let mut energy_b = 0.0_f64;
        for _ in 0..2_048 {
            let a = expected_a.render_frame();
            let b = expected_b.render_frame();
            let expected = mix_racks(a, b, 0.8, 0.65);
            let actual = plugin.render_mixed_frame(1.0);
            for channel in 0..2 {
                assert!(
                    (expected[channel] - actual[channel]).abs() < 1e-6,
                    "layered sample must be exactly both independently rendered engines"
                );
                assert!(actual[channel].is_finite());
                difference_from_a += f64::from((actual[channel] - 0.8 * a[channel]).abs());
                energy_b += f64::from(b[channel].abs());
            }
        }
        assert!(energy_b > 0.01, "rack B must render actual PCM");
        assert!(
            difference_from_a > 0.01,
            "rack B must contribute to the mix"
        );
        plugin.apply_action(MidiAction::Choke(60));
        for _ in 0..1_024 {
            plugin.render_mixed_frame(1.0);
        }
        assert_eq!(plugin.engine.as_ref().unwrap().active_voices(), 0);
        assert_eq!(plugin.engine_b.as_ref().unwrap().active_voices(), 0);
    }

    #[test]
    fn optional_real_pad_rack_mixes_authentic_nsmp4_pcm_with_piano() {
        let Some(root) = std::env::var_os("NORD_TEST_LAYER_DIR") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let piano_path = root.join(PianoKind::Ep8Nefertiti.filename());
        let pad_path = pad_file(&root, PadKind::Warm1);
        let mut plugin = NordPiano::default();
        let params = NordParams {
            pad_enabled: IntParam::new("PAD Rack Enabled", 1, IntRange::Linear { min: 0, max: 1 }),
            rack_a_level: IntParam::new("Rack A Volume", 80, IntRange::Linear { min: 0, max: 100 }),
            pad_low_note: IntParam::new("PAD Lowest Note", 60, IntRange::Linear { min: 0, max: 127 }),
            pad_high_note: IntParam::new(
                "PAD Highest Note",
                72,
                IntRange::Linear { min: 0, max: 127 },
            ),
            ..Default::default()
        };
        plugin.params = Arc::new(params);
        let mut piano = selection::prepare_engine(&piano_path, 48_000.0).unwrap();
        let mut expected_piano = selection::prepare_engine(&piano_path, 48_000.0).unwrap();
        configure_engine(&mut piano, &plugin.params);
        configure_engine(&mut expected_piano, &plugin.params);
        let mut pad = PadEngine::load(&pad_path, 48_000.0).unwrap();
        let mut expected_pad = PadEngine::load(&pad_path, 48_000.0).unwrap();
        for engine in [&mut pad, &mut expected_pad] {
            engine.set_attack_release(0.4, 2.0);
        }
        plugin.engine = Some(piano);
        plugin.pad_engine = Some(pad);
        plugin.pad_was_enabled = true;
        plugin.pad_smoothed = pad_output_gain(38, PadKind::Warm1);
        plugin.rack_smoothing_coefficient = 1.0;
        plugin.apply_action(MidiAction::NoteOn {
            note: 60,
            velocity: 100,
        });
        expected_piano.note_on(60, 100);
        expected_pad.note_on(60, 100);
        let mut audible_pad = 0.0_f64;
        for _ in 0..12_000 {
            let pcm_piano = expected_piano.render_frame();
            let pcm_pad = expected_pad.render_frame();
            let actual = plugin.render_mixed_frame(1.0);
            for channel in 0..2 {
                let target = pcm_piano[channel] * 0.8
                    + pcm_pad[channel] * pad_output_gain(38, PadKind::Warm1);
                assert!((actual[channel] - target).abs() < 1e-5);
                audible_pad += f64::from(pcm_pad[channel].abs());
            }
        }
        assert!(
            audible_pad > 0.01,
            "Warm PAD must contribute audible sample audio"
        );

        // A note outside the PAD-only zone still reaches the piano untouched.
        // NoteOff and AllNotesOff reach both rack engines even after a split.
        plugin.apply_action(MidiAction::AllNotesOff);
        expected_piano.all_notes_off();
        expected_pad.all_notes_off();
        plugin.apply_action(MidiAction::NoteOn {
            note: 50,
            velocity: 100,
        });
        expected_piano.note_on(50, 100);
        let mut piano_energy = 0.0_f64;
        for _ in 0..3_000 {
            let piano_only = expected_piano.render_frame();
            let actual = plugin.render_mixed_frame(1.0);
            for channel in 0..2 {
                piano_energy += f64::from(piano_only[channel].abs());
                assert!(
                    (actual[channel] - piano_only[channel] * 0.8).abs() < 1e-5,
                    "outside-range MIDI note must not trigger PAD but must play piano"
                );
            }
        }
        assert!(piano_energy > 0.01);
    }

    #[test]
    fn old_host_piano_normalization_is_unchanged_when_adding_electric_pianos() {
        let range = IntRange::Linear { min: 0, max: 5 };
        for target in 0..=5 {
            assert_eq!(
                range.unnormalize(target as f32 / 5.0),
                target,
                "host normalized {target}/5"
            );
        }
        // Existing projects persist native i32 values, not GUI row positions.
        assert_eq!(PianoKind::from_index(0), PianoKind::Astoria);
        assert_eq!(PianoKind::from_index(1), PianoKind::Royal);
        assert_eq!(PianoKind::from_index(2), PianoKind::Soft);
        assert_eq!(PianoKind::from_index(3), PianoKind::Felt);
        assert_eq!(PianoKind::from_index(4), PianoKind::Black);
        assert_eq!(PianoKind::from_index(5), PianoKind::Italian);
        assert_eq!(range.unnormalize(4.0 / 5.0), 4); // Old Black
        assert_eq!(range.unnormalize(1.0), 5); // Old Italian
        let electric = IntRange::Linear { min: 0, max: 2 };
        assert_eq!(electric.unnormalize(0.5), 1);
        assert_eq!(electric.unnormalize(1.0), 2);
    }

    #[test]
    fn electric_override_is_persisted_separately_from_legacy_acoustic_choice() {
        assert_eq!(electric_from_kind(PianoKind::Ep8Nefertiti), 1);
        assert_eq!(electric_from_kind(PianoKind::Dx7FullTines), 2);
        for acoustic in PianoKind::ALL.into_iter().take(6) {
            assert_eq!(electric_from_kind(acoustic), 0);
            let mut params = NordParams {
                piano: IntParam::new(
                    "Piano",
                    acoustic as i32,
                    IntRange::Linear { min: 0, max: 5 },
                ),
                electric: IntParam::new("Electric Piano", 0, IntRange::Linear { min: 0, max: 2 }),
                ..Default::default()
            };
            assert_eq!(selected_piano(&params), acoustic);
            // Electric settings override, but do NOT overwrite the last saved
            // acoustic piano: selecting acoustic again preserves its ID.
            params.electric =
                IntParam::new("Electric Piano", 1, IntRange::Linear { min: 0, max: 2 });
            assert_eq!(selected_piano(&params), PianoKind::Ep8Nefertiti);
            assert_eq!(params.piano.value(), acoustic as i32);
            params.electric =
                IntParam::new("Electric Piano", 2, IntRange::Linear { min: 0, max: 2 });
            assert_eq!(selected_piano(&params), PianoKind::Dx7FullTines);
            params.electric =
                IntParam::new("Electric Piano", 0, IntRange::Linear { min: 0, max: 2 });
            assert_eq!(selected_piano(&params), acoustic);
        }
    }

    #[test]
    fn legacy_project_recall_forces_electric_off_without_erasing_new_saved_choice() {
        use nih_plug::wrapper::state::ParamValue;
        let mut old = PluginState {
            version: "0.1.0".to_owned(),
            params: [("piano".to_owned(), ParamValue::I32(5))].into(),
            fields: Default::default(),
        };
        NordPiano::filter_state(&mut old);
        assert!(matches!(old.params.get("piano"), Some(ParamValue::I32(5))));
        assert!(matches!(
            old.params.get("electric"),
            Some(ParamValue::I32(0))
        ));
        assert!(matches!(old.params.get("ngain"), Some(ParamValue::I32(0))));
        assert!(matches!(
            old.params.get("longsus"),
            Some(ParamValue::I32(0))
        ));
        assert!(matches!(
            old.params.get("softalgo"),
            Some(ParamValue::I32(0))
        ));
        // Restoring an actual electric session must not unexpectedly choose
        // the acoustic piano just because it also persists last-acoustic ID.
        old.params.insert("electric".to_owned(), ParamValue::I32(2));
        old.params.insert("ngain".to_owned(), ParamValue::I32(1));
        old.params.insert("longsus".to_owned(), ParamValue::I32(1));
        old.params.insert("softalgo".to_owned(), ParamValue::I32(1));
        NordPiano::filter_state(&mut old);
        assert!(matches!(
            old.params.get("electric"),
            Some(ParamValue::I32(2))
        ));
        assert!(matches!(old.params.get("ngain"), Some(ParamValue::I32(1))));
        assert!(matches!(
            old.params.get("longsus"),
            Some(ParamValue::I32(1))
        ));
        assert!(matches!(
            old.params.get("softalgo"),
            Some(ParamValue::I32(1))
        ));
    }

    #[test]
    fn velocity_defaults_preserve_full_midi_input_without_modes() {
        let params = NordParams::default();
        assert_eq!(params.velocity_input_min.value(), 1);
        assert_eq!(params.velocity_input_max.value(), 127);
    }

    #[test]
    fn exported_host_parameters_keep_saved_ids_and_add_stable_acoustics() {
        let params = NordParams::default();
        let mut ids: Vec<String> = params
            .param_map()
            .into_iter()
            .map(|(id, _parameter, _group)| id)
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            [
                "bellmode",
                "dyncomp",
                "electric",
                "longsus",
                "ngain",
                "outgain",
                "padattack",
                "padhigh",
                "padkind",
                "padlow",
                "padon",
                "padrelease",
                "padvol",
                "piano",
                "pianob",
                "rackavol",
                "rackbon",
                "rackbvol",
                "sf2extra",
                "softalgo",
                "symres",
                "timbre",
                "velmax",
                "velmin"
            ]
        );
        assert_eq!(params.rack_a_level.value(), 100);
        assert_eq!(params.rack_b_level.value(), 75);
        assert_eq!(params.rack_b_enabled.value(), 0);
        assert_eq!(params.pad_enabled.value(), 0);
        assert_eq!(params.pad_kind.value(), 0);
        assert_eq!(params.bell_mode.value(), 0);
        assert_eq!(params.pad_level.value(), 38);
        assert_eq!(selected_piano_b(&params), PianoKind::Royal);
        assert_eq!(
            params.electric.value(),
            electric_from_kind(selection::initial_kind())
        );
        assert_eq!(params.output_gain.value(), 0.0);
        assert_eq!(params.timbre.value(), 0);
        assert_eq!(params.dynamic_compression.value(), 0);
        assert_eq!(params.library_gain.value(), 1);
        assert_eq!(params.long_sustain.value(), 1);
        assert_eq!(params.soft_algorithm.value(), 1);
        assert_eq!(params.sympathetic_resonance.value(), 0.0);
        assert_eq!(NordPiano::NAME, "Nord");
        assert_eq!(NordPiano::CLAP_ID, "org.independent-pcm-research.nord-pcm");
        assert_eq!(NordPiano::VST3_CLASS_ID, *b"NordPCMResearch1");
    }

    #[test]
    fn dynamic_compression_is_new_optional_parameter_and_keeps_existing_host_ids() {
        let mut params = NordParams::default();
        assert_eq!(params.dynamic_compression.name(), "Dynamic Compression");
        assert_eq!(params.dynamic_compression.default_plain_value(), 0);
        let range = IntRange::Linear { min: 0, max: 3 };
        for mode in 0..=3 {
            assert_eq!(range.unnormalize(mode as f32 / 3.0), mode);
        }
        params.dynamic_compression = IntParam::new(
            "Dynamic Compression",
            2,
            IntRange::Linear { min: 0, max: 3 },
        );
        assert_eq!(params.dynamic_compression.value(), 2);
        assert_eq!(params.output_gain.value(), 0.0);
        assert_eq!(params.timbre.value(), 0);
        assert_eq!(params.velocity_input_min.value(), 1);
        assert_eq!(params.velocity_input_max.value(), 127);
    }

    #[test]
    fn sympathetic_resonance_is_dry_by_default_and_formats_percent_for_host() {
        let params = NordParams::default();
        let control = &params.sympathetic_resonance;
        assert_eq!(control.name(), "Sympathetic Resonance");
        assert_eq!(control.value(), 0.0);
        assert_eq!(control.default_plain_value(), 0.0);
        assert_eq!(control.normalized_value_to_string(0.0, true), "0%");
        assert_eq!(control.normalized_value_to_string(1.0, true), "100%");
        assert!((control.string_to_normalized_value("75%").unwrap() - 0.75).abs() < 1e-6);
        assert!((control.preview_plain(0.53) - 0.53).abs() < 1e-6);
        assert!((control.preview_normalized(0.37) - 0.37).abs() < 1e-6);
        // The new acoustic parameter must not replace or alter the old IDs.
        assert_eq!(params.velocity_input_min.value(), 1);
        assert_eq!(params.velocity_input_max.value(), 127);
        assert_eq!(params.output_gain.value(), 0.0);
        assert_eq!(params.timbre.value(), 0);
    }

    #[test]
    fn resonance_host_state_is_applied_again_to_new_engine_on_reload() {
        // The host persists the plain FloatParam value under the stable
        // `symres` ID. Recreate a wrapper with that host-restored value and
        // exercise initialization-time setting on a fresh real engine only
        // when a local sample has explicitly been provided for tests.
        let saved_amount = 0.62_f32;
        let params = NordParams::default();
        assert!(params.param_map().iter().any(|(id, _, _)| id == "symres"));
        assert!(
            (params.sympathetic_resonance.preview_plain(saved_amount) - saved_amount).abs() < 1e-6
        );
        let Some(file) = std::env::var_os("NORD_TEST_NPNO") else {
            return;
        };
        let path = std::fs::canonicalize(file).expect("NORD_TEST_NPNO must exist");
        let mut plugin = NordPiano::default();
        let restored = NordParams {
            sympathetic_resonance: FloatParam::new(
                "Sympathetic Resonance",
                saved_amount,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            ),
            ..Default::default()
        };
        plugin.params = Arc::new(restored);
        plugin.engine = Some(selection::prepare_engine(&path, 48_000.0).unwrap());
        plugin.sync_resonance();
        assert_eq!(plugin.applied_resonance, Some(saved_amount));
        assert_eq!(
            plugin.engine.as_ref().unwrap().sympathetic_resonance(),
            saved_amount
        );
    }

    #[test]
    fn timbre_off_is_the_default_and_host_roundtrips_four_modes() {
        assert_eq!(timbre_from_parameter(0), PianoTimbre::Off);
        assert_eq!(timbre_from_parameter(1), PianoTimbre::Soft);
        assert_eq!(timbre_from_parameter(2), PianoTimbre::Mid);
        assert_eq!(timbre_from_parameter(3), PianoTimbre::Bright);
        assert_eq!(timbre_from_parameter(-1), PianoTimbre::Off);
        assert_eq!(timbre_from_parameter(4), PianoTimbre::Off);
        let range = IntRange::Linear { min: 0, max: 3 };
        for i in 0..=3 {
            assert_eq!(range.unnormalize(i as f32 / 3.0), i);
        }
    }

    #[test]
    fn optional_hot_swap_restores_timbre_resonance_and_retains_engine_audio() {
        // Optional real NPNO smoke exercising loaded-engine reception at block
        // boundaries; the chosen Timbre must survive every library change.
        let Some(file) = std::env::var_os("NORD_TEST_NPNO") else {
            return;
        };
        let path = std::fs::canonicalize(file).expect("NORD_TEST_NPNO must exist");
        let loaded_engine = selection::prepare_engine(&path, 48_000.0)
            .expect("preparing a new engine should succeed");
        let mut piano = NordPiano::default();
        let params = NordParams {
            timbre: IntParam::new("Piano Timbre", 3, IntRange::Linear { min: 0, max: 3 }),
            sympathetic_resonance: FloatParam::new(
                "Sympathetic Resonance",
                0.45,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            ),
            ..Default::default()
        };
        piano.params = Arc::new(params);

        let generation = piano.ui.status.generation.fetch_add(1, Ordering::AcqRel) + 1;
        piano
            .ui
            .status
            .requested
            .store(PianoKind::Felt as u8, Ordering::Release);
        assert!(
            piano
                .loaded_sender
                .try_send(Loaded {
                    request: Request {
                        kind: PianoKind::Felt,
                        generation,
                        sample_rate: 48_000.0
                    },
                    engine: loaded_engine,
                })
                .is_ok(),
            "loaded queue must have room for one instrument"
        );
        piano.receive_ready_engine();
        assert_eq!(piano.ui.status.phase.load(Ordering::Acquire), READY);
        assert_eq!(
            piano.ui.status.active.load(Ordering::Acquire),
            PianoKind::Felt as u8
        );
        assert_eq!(piano.applied_timbre, Some(3));
        assert_eq!(piano.applied_resonance, Some(0.45));
        assert_eq!(piano.engine.as_ref().unwrap().sympathetic_resonance(), 0.45);
        // Compare with a separately configured reference engine. This checks
        // the actual output, not just a cached wrapper parameter value.
        let mut reference = selection::prepare_engine(&path, 48_000.0).unwrap();
        reference.set_timbre(PianoTimbre::Bright);
        reference.set_sympathetic_resonance(0.45);
        let mut off = selection::prepare_engine(&path, 48_000.0).unwrap();
        let engine = piano
            .engine
            .as_mut()
            .expect("hot swap must install new engine");
        engine.note_on(60, remap_velocity(100, 1, 127));
        reference.note_on(60, 100);
        off.note_on(60, 100);
        let mut peak = 0.0_f32;
        let mut difference_from_off = 0.0_f64;
        for _ in 0..4_096 {
            let actual = engine.render_frame();
            let expected = reference.render_frame();
            let raw = off.render_frame();
            assert_eq!(actual, expected, "hot-swap must restore chosen Timbre");
            for (value, off_value) in actual.into_iter().zip(raw) {
                peak = peak.max(value.abs());
                difference_from_off += f64::from((value - off_value).abs());
            }
        }
        assert!(peak > 0.01, "the new piano must output PCM audio");
        assert!(
            difference_from_off > 0.001,
            "Bright must be different from OFF"
        );
    }

    #[test]
    fn optional_real_zero_resonance_is_exact_pcm_dry_for_all_six_pianos() {
        let Some(root) = std::env::var_os("NORD_TEST_SWITCH_DIR") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        assert!(root.is_absolute());
        for piano in PianoKind::ALL {
            let path = root.join(piano.filename());
            let mut natural = selection::prepare_engine(&path, 48_000.0).unwrap();
            let mut zero = selection::prepare_engine(&path, 48_000.0).unwrap();
            assert_eq!(natural.sympathetic_resonance(), 0.0);
            zero.set_sympathetic_resonance(0.0);
            assert_eq!(zero.sympathetic_resonance(), 0.0);
            natural.sustain(true);
            zero.sustain(true);
            for note in [48, 60, 72] {
                natural.note_on(note, 104);
                zero.note_on(note, 104);
            }
            for frame in 0..2_048 {
                assert_eq!(
                    zero.render_frame(),
                    natural.render_frame(),
                    "{} must remain bit-exact dry at sample {}",
                    piano.label(),
                    frame
                );
            }
        }
    }

    #[test]
    fn optional_real_timbre_variants_work_for_all_six_pianos() {
        let Some(root) = std::env::var_os("NORD_TEST_SWITCH_DIR") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        assert!(root.is_absolute());
        // Reuse decoded owner-supplied NPNOs via the cache. Compare each
        // timbre's DSP to the OFF output from the same key and velocity.
        for kind in PianoKind::ALL {
            let path = root.join(kind.filename());
            let mut dry = selection::prepare_engine(&path, 48_000.0)
                .unwrap_or_else(|err| panic!("{}: {err}", kind.label()));
            for mode in [PianoTimbre::Soft, PianoTimbre::Mid, PianoTimbre::Bright] {
                let mut filtered = selection::prepare_engine(&path, 48_000.0)
                    .expect("same decoded NPNO must remain available");
                filtered.set_timbre(mode);
                assert_eq!(filtered.timbre(), mode);
                filtered.note_on(60, 100);
                dry.all_notes_off();
                dry.note_on(60, 100);
                let mut difference = 0.0_f64;
                let mut peak = 0.0_f32;
                for _ in 0..4_096 {
                    let a = filtered.render_frame();
                    let b = dry.render_frame();
                    for (wet, original) in a.into_iter().zip(b) {
                        peak = peak.max(wet.abs());
                        difference += f64::from((wet - original).abs());
                    }
                }
                assert!(peak > 0.005, "{} {mode:?} produced silence", kind.label());
                assert!(
                    difference > 0.001,
                    "{} {mode:?} indistinguishable from OFF",
                    kind.label()
                );
            }
        }
    }

    #[test]
    fn offline_smoke_prepares_audio_before_first_render() {
        // Opt-in smoke with real owner-supplied piano, no audio app or GUI.
        let Some(file) = std::env::var_os("NORD_TEST_NPNO") else {
            return;
        };
        let path = std::fs::canonicalize(file).expect("NORD_TEST_NPNO must exist");
        let mut engine = selection::prepare_engine(&path, 48_000.0)
            .expect("synchronous instrument initialization should succeed");
        engine.note_on(60, 100);
        let mut maximum = 0.0_f32;
        for _ in 0..48_000 {
            for sample in engine.render_frame() {
                maximum = maximum.max(sample.abs());
            }
        }
        assert!(maximum > 0.01, "first offline audio second was silent");
    }

    struct SyntheticTestBank {
        pcm: Vec<i16>,
    }

    impl SyntheticTestBank {
        fn new(freq_hz: f64) -> Self {
            let pcm = (0..48_000)
                .map(|i| {
                    let phase = std::f64::consts::TAU * freq_hz * i as f64 / 48_000.0;
                    (phase.sin() * 20_000.0) as i16
                })
                .collect();
            Self { pcm }
        }
    }

    impl nord_engine::SampleBank for SyntheticTestBank {
        fn name(&self) -> &str {
            "Synthetic Test"
        }
        fn variant(&self) -> &str {
            "Unit"
        }
        fn format(&self) -> nord_engine::BankFormat {
            nord_engine::BankFormat::Synthetic
        }
        fn sample_rate(&self) -> u32 {
            48_000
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
        fn sample_count(&self) -> usize {
            1
        }
        fn has_role(&self, key: u8, role: nord_engine::SampleRole) -> bool {
            key <= 127 && role == nord_engine::SampleRole::Attack
        }
        fn select_voices(
            &self,
            key: u8,
            velocity: u8,
            role: nord_engine::SampleRole,
            _mode: nord_engine::VelocityMode,
            _soft: bool,
            out: &mut [nord_engine::VoiceSelection],
        ) -> usize {
            if key <= 127
                && velocity > 0
                && role == nord_engine::SampleRole::Attack
                && !out.is_empty()
            {
                out[0] = nord_engine::VoiceSelection {
                    sample_index: 0,
                    soft_shelf_db: 0.0,
                };
                1
            } else {
                0
            }
        }
        fn sample_pcm(&self, idx: usize) -> Option<nord_engine::StereoPcm<'_>> {
            (idx == 0).then_some(nord_engine::StereoPcm {
                left: &self.pcm,
                right: &self.pcm,
            })
        }
        fn sample_metadata(&self, idx: usize, _key: u8) -> Option<nord_engine::SampleMetadata> {
            (idx == 0).then_some(nord_engine::SampleMetadata {
                root: 60,
                sample_rate: 48_000,
                tune_cents: 0.0,
                gain: 1.0,
                pan: [1.0, 1.0],
                onset_rms: 0.35,
                native_loop: None,
                decay_db_per_sec: 0.0,
                release_seconds: None,
            })
        }
        fn sustain_loop(&self, _idx: usize) -> Option<nord_engine::SustainLoop> {
            None
        }
    }

    #[test]
    fn rack_b_mute_and_reenable_ramp_smoothly_over_12ms_without_click() {
        let rate = 48_000.0;
        let bank_b: Arc<dyn nord_engine::SampleBank> = Arc::new(SyntheticTestBank::new(110.0));
        let mut plugin = NordPiano::default();
        let params = NordParams {
            rack_a_level: IntParam::new("Rack A Volume", 0, IntRange::Linear { min: 0, max: 100 }),
            rack_b_level: IntParam::new(
                "Rack B Volume",
                100,
                IntRange::Linear { min: 0, max: 100 },
            ),
            rack_b_enabled: IntParam::new("Rack B Enabled", 1, IntRange::Linear { min: 0, max: 1 }),
            ..Default::default()
        };
        plugin.params = Arc::new(params);
        plugin.engine_b = Some(Engine::from_bank(bank_b, rate));
        plugin.rack_b_was_enabled = true;
        plugin.rack_a_smoothed = 0.0;
        plugin.rack_b_smoothed = 1.0;
        plugin.rack_b_gate = 1.0;
        plugin.rack_b_gate_step = (1.0 / (rate * RACK_B_MUTE_FADE_SECONDS).max(1.0)) as f32;
        plugin.rack_smoothing_coefficient = 1.0 - (-1.0 / (rate * 0.012)).exp() as f32;

        plugin.apply_action(MidiAction::NoteOn {
            note: 60,
            velocity: 127,
        });

        // Advance past attack ramp to a high-amplitude sine peak so an abrupt mute would click.
        let mut prev = [0.0_f32; 2];
        for _ in 0..320 {
            prev = plugin.render_mixed_frame(1.0);
        }
        assert!(
            prev[0].abs() > 0.25,
            "expected audible Rack B signal before mute, got {}",
            prev[0]
        );

        // Disable Rack B mid-note and inspect continuity across the 12 ms fade-out.
        Arc::get_mut(&mut plugin.params).unwrap().rack_b_enabled =
            IntParam::new("Rack B Enabled", 0, IntRange::Linear { min: 0, max: 1 });
        plugin.update_rack_b_enabled();
        assert!(!plugin.rack_b_was_enabled);
        assert!(plugin.rack_b_pending_clear);

        let expected_fade_frames = (rate * RACK_B_MUTE_FADE_SECONDS).round() as usize; // 576
        let mut max_step = 0.0_f32;
        let mut mid_gate = 0.0_f32;
        let mut mid_peak = 0.0_f32;
        for frame in 0..(expected_fade_frames + 32) {
            let cur = plugin.render_mixed_frame(1.0);
            assert!(cur[0].is_finite() && cur[1].is_finite());
            max_step = max_step
                .max((cur[0] - prev[0]).abs())
                .max((cur[1] - prev[1]).abs());
            prev = cur;
            if frame == expected_fade_frames / 2 {
                mid_gate = plugin.rack_b_gate;
            }
            if (200..350).contains(&frame) {
                mid_peak = mid_peak.max(cur[0].abs());
            }
        }
        assert!(
            max_step < 0.025,
            "muting Rack B mid-note caused an audible discontinuity: max_step={max_step}"
        );
        assert!(
            (0.45..=0.55).contains(&mid_gate),
            "expected Rack B gate around 0.5 at 6ms, got {mid_gate}"
        );
        assert!(
            mid_peak > 0.05,
            "expected smooth audible decay midway through 12ms fade, got mid_peak={mid_peak}"
        );
        assert_eq!(plugin.rack_b_gate, 0.0);
        assert!(!plugin.rack_b_pending_clear);
        assert_eq!(
            plugin.engine_b.as_ref().unwrap().active_voices(),
            0,
            "deferred all_notes_off must clear Rack B voices once fade reaches 0"
        );
        assert_eq!(plugin.render_mixed_frame(1.0), [0.0, 0.0]);

        // Re-enable Rack B and verify smooth 12 ms fade-in back to unity gate.
        Arc::get_mut(&mut plugin.params).unwrap().rack_b_enabled =
            IntParam::new("Rack B Enabled", 1, IntRange::Linear { min: 0, max: 1 });
        plugin.update_rack_b_enabled();
        plugin.apply_action(MidiAction::NoteOn {
            note: 60,
            velocity: 127,
        });
        prev = [0.0; 2];
        let mut fade_in_max_step = 0.0_f32;
        let mut mid_in_gate = 0.0_f32;
        for frame in 0..(expected_fade_frames + 16) {
            let cur = plugin.render_mixed_frame(1.0);
            fade_in_max_step = fade_in_max_step
                .max((cur[0] - prev[0]).abs())
                .max((cur[1] - prev[1]).abs());
            prev = cur;
            if frame == expected_fade_frames / 2 {
                mid_in_gate = plugin.rack_b_gate;
            }
        }
        assert!(
            fade_in_max_step < 0.025,
            "re-enabling Rack B caused a discontinuity: max_step={fade_in_max_step}"
        );
        assert!(
            (0.45..=0.55).contains(&mid_in_gate),
            "expected fade-in gate around 0.5 at 6ms, got {mid_in_gate}"
        );
        assert_eq!(plugin.rack_b_gate, 1.0);

        // Toggle OFF briefly (mid-fade) then back ON before reaching 0: must cancel pending
        // clear without killing active voices or clicking.
        Arc::get_mut(&mut plugin.params).unwrap().rack_b_enabled =
            IntParam::new("Rack B Enabled", 0, IntRange::Linear { min: 0, max: 1 });
        plugin.update_rack_b_enabled();
        let mut mid_toggle_max_step = 0.0_f32;
        for _ in 0..200 {
            let cur = plugin.render_mixed_frame(1.0);
            mid_toggle_max_step = mid_toggle_max_step
                .max((cur[0] - prev[0]).abs())
                .max((cur[1] - prev[1]).abs());
            prev = cur;
        }
        assert!(plugin.rack_b_gate > 0.5 && plugin.rack_b_gate < 0.75);
        Arc::get_mut(&mut plugin.params).unwrap().rack_b_enabled =
            IntParam::new("Rack B Enabled", 1, IntRange::Linear { min: 0, max: 1 });
        plugin.update_rack_b_enabled();
        assert!(!plugin.rack_b_pending_clear);
        assert_eq!(plugin.engine_b.as_ref().unwrap().active_voices(), 1);
        for _ in 0..256 {
            let cur = plugin.render_mixed_frame(1.0);
            mid_toggle_max_step = mid_toggle_max_step
                .max((cur[0] - prev[0]).abs())
                .max((cur[1] - prev[1]).abs());
            prev = cur;
        }
        assert!(
            mid_toggle_max_step < 0.025,
            "mid-fade re-enable caused a discontinuity: max_step={mid_toggle_max_step}"
        );
        assert_eq!(plugin.rack_b_gate, 1.0);
    }

    #[test]
    fn pedal_state_synchronizes_across_rack_a_and_rack_b_hot_swaps_and_reenable() {
        let rate = 48_000.0;
        let bank: Arc<dyn nord_engine::SampleBank> = Arc::new(SyntheticTestBank::new(261.625565));
        let mut plugin = NordPiano::default();
        let params = NordParams {
            rack_b_enabled: IntParam::new("Rack B Enabled", 1, IntRange::Linear { min: 0, max: 1 }),
            ..Default::default()
        };
        plugin.params = Arc::new(params);
        plugin.engine = Some(Engine::from_bank(Arc::clone(&bank), rate));
        plugin.engine_b = Some(Engine::from_bank(Arc::clone(&bank), rate));
        plugin.rack_b_was_enabled = true;
        plugin.rack_b_gate = 1.0;
        plugin.rack_b_gate_step = 1.0;

        // 1. Half-pedal (CC64=48) + sostenuto + soft pedal: verify Rack A hot-swap preserves exact state.
        plugin.apply_action(MidiAction::SustainPosition(48));
        plugin.apply_action(MidiAction::Sostenuto(true));
        plugin.apply_action(MidiAction::SoftPedal(true));
        assert!(!plugin.sustain_down);
        assert_eq!(plugin.sustain_position, 48);

        let kind_a = selected_piano(&plugin.params);
        let gen_a1 = plugin.ui.status.generation.fetch_add(1, Ordering::AcqRel) + 1;
        plugin
            .ui
            .status
            .requested
            .store(kind_a as u8, Ordering::Release);
        plugin
            .loaded_sender
            .try_send(Loaded {
                request: Request {
                    kind: kind_a,
                    generation: gen_a1,
                    sample_rate: rate,
                },
                engine: Engine::from_bank(Arc::clone(&bank), rate),
            })
            .unwrap();
        plugin.receive_ready_engine();
        assert!(!plugin.sustain_down);
        assert_eq!(plugin.sustain_position, 48);
        let eng_a = plugin.engine.as_ref().unwrap();
        assert_eq!(eng_a.sustain_position(), 48);
        assert!(eng_a.sostenuto_down());
        assert!(eng_a.soft_pedal_down());

        // 2. Full sustain (CC64=96) + sostenuto + soft pedal across BOTH Rack A and Rack B hot-swaps.
        plugin.apply_action(MidiAction::SustainPosition(96));
        assert!(plugin.sustain_down);
        assert_eq!(plugin.sustain_position, 96);

        let gen_a2 = plugin.ui.status.generation.fetch_add(1, Ordering::AcqRel) + 1;
        plugin
            .loaded_sender
            .try_send(Loaded {
                request: Request {
                    kind: kind_a,
                    generation: gen_a2,
                    sample_rate: rate,
                },
                engine: Engine::from_bank(Arc::clone(&bank), rate),
            })
            .unwrap();
        plugin.receive_ready_engine();
        assert!(plugin.sustain_down);
        assert_eq!(plugin.sustain_position, 96);
        let eng_a = plugin.engine.as_ref().unwrap();
        assert_eq!(eng_a.sustain_position(), 96);
        assert!(eng_a.sostenuto_down());
        assert!(eng_a.soft_pedal_down());

        let kind_b = selected_piano_b(&plugin.params);
        let gen_b = plugin.ui_b.status.generation.fetch_add(1, Ordering::AcqRel) + 1;
        plugin
            .ui_b
            .status
            .requested
            .store(kind_b as u8, Ordering::Release);
        plugin
            .loaded_sender_b
            .try_send(Loaded {
                request: Request {
                    kind: kind_b,
                    generation: gen_b,
                    sample_rate: rate,
                },
                engine: Engine::from_bank(Arc::clone(&bank), rate),
            })
            .unwrap();
        plugin.receive_ready_engine_b();
        let eng_b = plugin.engine_b.as_ref().unwrap();
        assert_eq!(eng_b.sustain_position(), 96);
        assert!(eng_b.sostenuto_down());
        assert!(eng_b.soft_pedal_down());

        // Behavioral check: NoteOn + NoteOff while CC64=96 remains held on both swapped engines.
        plugin.apply_action(MidiAction::NoteOn {
            note: 60,
            velocity: 100,
        });
        plugin.apply_action(MidiAction::NoteOff(60));
        for _ in 0..2_048 {
            plugin.render_mixed_frame(1.0);
        }
        assert_eq!(plugin.engine.as_ref().unwrap().active_voices(), 1);
        assert_eq!(plugin.engine_b.as_ref().unwrap().active_voices(), 1);

        // 3. Disable Rack B (completes fade & clears Rack B), then re-enable: must re-sync all 3 pedals.
        Arc::get_mut(&mut plugin.params).unwrap().rack_b_enabled =
            IntParam::new("Rack B Enabled", 0, IntRange::Linear { min: 0, max: 1 });
        plugin.update_rack_b_enabled();
        plugin.render_mixed_frame(1.0);
        plugin.render_mixed_frame(1.0);
        assert_eq!(plugin.engine_b.as_ref().unwrap().sustain_position(), 0);
        assert!(!plugin.engine_b.as_ref().unwrap().sostenuto_down());
        assert!(!plugin.engine_b.as_ref().unwrap().soft_pedal_down());

        Arc::get_mut(&mut plugin.params).unwrap().rack_b_enabled =
            IntParam::new("Rack B Enabled", 1, IntRange::Linear { min: 0, max: 1 });
        plugin.update_rack_b_enabled();
        let eng_b = plugin.engine_b.as_ref().unwrap();
        assert_eq!(eng_b.sustain_position(), 96);
        assert!(eng_b.sostenuto_down());
        assert!(eng_b.soft_pedal_down());
    }
}

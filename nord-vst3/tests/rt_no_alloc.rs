//! Real-time zero-allocation proof for the `nord-vst3` plugin callback path.
//!
//! Verifies that processing Dual Rack A + Rack B audio blocks, sample-accurate
//! MIDI events (NoteOn, NoteOff, Choke, CC64/66/67, AllNotesOff), parameter
//! smoothing, AND block-boundary hot-swapping (including retiring the replaced
//! `Engine` off the audio thread) perform **zero** heap allocations,
//! deallocations, or reallocations on the audio thread.

use nih_plug::prelude::NoteEvent;
use nord_engine::{
    BankFormat, Engine, SampleBank, SampleMetadata, SampleRole, StereoPcm, SustainLoop,
    VelocityMode, VoiceSelection,
};
use nord_vst3::rt_audit::{Harness, PadEngine};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;

struct RtCountingAllocator;

thread_local! {
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
    static DEALLOCS: Cell<usize> = const { Cell::new(0) };
    static REALLOCS: Cell<usize> = const { Cell::new(0) };
}

#[global_allocator]
static ALLOCATOR: RtCountingAllocator = RtCountingAllocator;

unsafe impl GlobalAlloc for RtCountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = TRACKING.try_with(|active| {
            if active.get() {
                ALLOCS.with(|c| c.set(c.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = TRACKING.try_with(|active| {
            if active.get() {
                DEALLOCS.with(|c| c.set(c.get() + 1));
            }
        });
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = TRACKING.try_with(|active| {
            if active.get() {
                REALLOCS.with(|c| c.set(c.get() + 1));
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

struct ToneBank {
    pcm: Vec<i16>,
}

impl ToneBank {
    fn new(freq_hz: f64) -> Self {
        let pcm = (0..16_000)
            .map(|i| {
                let phase = std::f64::consts::TAU * freq_hz * i as f64 / 48_000.0;
                (phase.sin() * 14_000.0) as i16
            })
            .collect();
        Self { pcm }
    }
}

impl SampleBank for ToneBank {
    fn name(&self) -> &str {
        "RT Audit Piano"
    }
    fn variant(&self) -> &str {
        "Synthetic"
    }
    fn format(&self) -> BankFormat {
        BankFormat::Synthetic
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
    fn has_role(&self, key: u8, role: SampleRole) -> bool {
        key <= 127 && role == SampleRole::Attack
    }
    fn select_voices(
        &self,
        key: u8,
        velocity: u8,
        role: SampleRole,
        _mode: VelocityMode,
        _soft: bool,
        out: &mut [VoiceSelection],
    ) -> usize {
        if key <= 127 && velocity > 0 && role == SampleRole::Attack && !out.is_empty() {
            out[0] = VoiceSelection {
                sample_index: 0,
                soft_shelf_db: 0.0,
            };
            1
        } else {
            0
        }
    }
    fn sample_pcm(&self, idx: usize) -> Option<StereoPcm<'_>> {
        (idx == 0).then_some(StereoPcm {
            left: &self.pcm,
            right: &self.pcm,
        })
    }
    fn sample_metadata(&self, idx: usize, _key: u8) -> Option<SampleMetadata> {
        (idx == 0).then_some(SampleMetadata {
            root: 60,
            sample_rate: 48_000,
            tune_cents: 0.0,
            gain: 1.0,
            pan: [1.0, 1.0],
            onset_rms: 0.3,
            native_loop: None,
            decay_db_per_sec: 0.0,
            release_seconds: None,
        })
    }
    fn sustain_loop(&self, _idx: usize) -> Option<SustainLoop> {
        None
    }
}

fn write_synthetic_pad_wav(path: &Path, rate: u32, freq_hz: f64, frames: usize) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let data_bytes = (frames * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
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
fn plugin_process_block_and_engine_hot_swap_perform_zero_rt_allocations() {
    let bank_a: Arc<dyn SampleBank> = Arc::new(ToneBank::new(261.625565));
    let bank_b: Arc<dyn SampleBank> = Arc::new(ToneBank::new(523.25113));
    let bank_swap_a: Arc<dyn SampleBank> = Arc::new(ToneBank::new(329.627557));
    let bank_swap_b: Arc<dyn SampleBank> = Arc::new(ToneBank::new(391.995436));

    // Pre-build a synthetic SFZ PadEngine OFF the RT thread before tracking begins.
    let pad_dir = std::env::temp_dir().join(format!(
        "nord-rt-pad-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    write_synthetic_pad_wav(&pad_dir.join("pad.wav"), 48_000, 220.0, 8_000);
    let pad_sfz = pad_dir.join("RtAuditPad.sfz");
    std::fs::write(
        &pad_sfz,
        "<region> sample=pad.wav lokey=0 hikey=127 pitch_keycenter=60 loop_mode=loop_continuous loop_start=500 loop_end=7000 ampeg_release=1.5\n",
    )
    .unwrap();
    let pad_engine = PadEngine::load(&pad_sfz, 48_000.0).unwrap();

    let mut harness = Harness::new(
        Engine::from_bank(bank_a, 48_000.0),
        Engine::from_bank(bank_b, 48_000.0),
        48_000.0,
    )
    .with_pad(pad_engine);
    let replacement_a = Engine::from_bank(bank_swap_a, 48_000.0);
    let replacement_b = Engine::from_bank(bank_swap_b, 48_000.0);

    // Pre-allocate audio buffers and MIDI events BEFORE entering the RT section.
    let mut left = vec![0.0_f32; 1_024];
    let mut right = vec![0.0_f32; 1_024];
    let block1_events = [
        NoteEvent::NoteOn {
            timing: 0,
            channel: 0,
            voice_id: None,
            note: 60,
            velocity: 0.85,
        },
        NoteEvent::NoteOn {
            timing: 16,
            channel: 0,
            voice_id: None,
            note: 64,
            velocity: 0.72,
        },
        NoteEvent::MidiCC {
            timing: 32,
            channel: 0,
            cc: 64,
            value: 0.75,
        },
        NoteEvent::MidiCC {
            timing: 64,
            channel: 0,
            cc: 66,
            value: 1.0,
        },
        NoteEvent::MidiCC {
            timing: 96,
            channel: 0,
            cc: 67,
            value: 1.0,
        },
        NoteEvent::NoteOff {
            timing: 128,
            channel: 0,
            voice_id: None,
            note: 60,
            velocity: 0.0,
        },
    ];
    let block2_events = [
        NoteEvent::Choke {
            timing: 8,
            channel: 0,
            voice_id: None,
            note: 64,
        },
        NoteEvent::MidiCC {
            timing: 32,
            channel: 0,
            cc: 64,
            value: 0.0,
        },
        NoteEvent::MidiCC {
            timing: 64,
            channel: 0,
            cc: 66,
            value: 0.0,
        },
        NoteEvent::NoteOn {
            timing: 96,
            channel: 0,
            voice_id: None,
            note: 67,
            velocity: 0.95,
        },
    ];
    let block4_events = [NoteEvent::NoteOn {
        timing: 16,
        channel: 0,
        voice_id: None,
        note: 72,
        velocity: 0.9,
    }];

    // Stage background-loaded engines for Rack A and Rack B prior to RT tracking.
    harness.stage_rack_a_hot_swap(replacement_a, 48_000.0);
    harness.stage_rack_b_hot_swap(replacement_b, 48_000.0);

    ALLOCS.with(|c| c.set(0));
    DEALLOCS.with(|c| c.set(0));
    REALLOCS.with(|c| c.set(0));
    TRACKING.with(|active| active.set(true));

    // Block 1: receives hot-swapped Rack A & B, retires old Engines off-thread,
    // plays Dual Rack + active PadEngine + MIDI CC64/66/67.
    harness.process_block(&mut left[..256], &mut right[..256], &block1_events);
    // Block 2: triggers 12 ms PadEngine::choke_note fade alongside piano choke & new strike.
    harness.process_block(&mut left[..256], &mut right[..256], &block2_events);
    // Block 3: disables Rack B mid-note and renders full 12 ms Rack B fade-out ramp
    // (>576 frames at 48 kHz) plus active PadEngine choke completion & deferred all_notes_off.
    harness.set_rack_b_enabled(false);
    harness.process_block(&mut left, &mut right, &[]);
    // Block 4: re-enables Rack B and renders full 12 ms Rack B fade-in ramp + active PadEngine.
    harness.set_rack_b_enabled(true);
    harness.process_block(&mut left, &mut right, &block4_events);
    // Block 5: zero-frame host MIDI flush.
    harness.process_block(&mut [], &mut [], &[NoteEvent::MidiCC {
        timing: 0,
        channel: 0,
        cc: 123,
        value: 0.0,
    }]);

    TRACKING.with(|active| active.set(false));

    let allocs = ALLOCS.with(Cell::get);
    let deallocs = DEALLOCS.with(Cell::get);
    let reallocs = REALLOCS.with(Cell::get);
    let _ = std::fs::remove_dir_all(&pad_dir);

    assert_eq!(
        (allocs, deallocs, reallocs),
        (0, 0, 0),
        "RT plugin process() violated zero-alloc guarantee: allocs={allocs}, deallocs={deallocs}, reallocs={reallocs}"
    );
    assert_eq!(
        harness.rack_b_gate(),
        1.0,
        "Rack B fade-in ramp must reach unity within block 4"
    );
    let peak = left
        .iter()
        .chain(right.iter())
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    assert!(peak > 0.05, "Dual rack + PAD audio output was silent: peak={peak}");
}

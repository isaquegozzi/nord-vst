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
use nord_vst3::rt_audit::Harness;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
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

#[test]
fn plugin_process_block_and_engine_hot_swap_perform_zero_rt_allocations() {
    let bank_a: Arc<dyn SampleBank> = Arc::new(ToneBank::new(261.625565));
    let bank_b: Arc<dyn SampleBank> = Arc::new(ToneBank::new(523.25113));
    let bank_swap: Arc<dyn SampleBank> = Arc::new(ToneBank::new(329.627557));

    let mut harness = Harness::new(
        Engine::from_bank(bank_a, 48_000.0),
        Engine::from_bank(bank_b, 48_000.0),
        48_000.0,
    );
    let replacement = Engine::from_bank(bank_swap, 48_000.0);

    // Pre-allocate audio buffers and MIDI events BEFORE entering the RT section.
    let mut left = vec![0.0_f32; 256];
    let mut right = vec![0.0_f32; 256];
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

    // Stage a background-loaded engine for Rack A prior to block 2.
    harness.stage_rack_a_hot_swap(replacement, 48_000.0);

    ALLOCS.with(|c| c.set(0));
    DEALLOCS.with(|c| c.set(0));
    REALLOCS.with(|c| c.set(0));
    TRACKING.with(|active| active.set(true));

    // Block 1: receives hot-swapped Rack A, retires old Engine off-thread, processes Dual Rack + MIDI.
    harness.process_block(&mut left, &mut right, &block1_events);
    // Block 2: continues playing with choke, pedal release, new strike.
    harness.process_block(&mut left, &mut right, &block2_events);
    // Block 3: zero-frame host MIDI flush.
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
    assert_eq!(
        (allocs, deallocs, reallocs),
        (0, 0, 0),
        "RT plugin process() violated zero-alloc guarantee: allocs={allocs}, deallocs={deallocs}, reallocs={reallocs}"
    );
    let peak = left
        .iter()
        .chain(right.iter())
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    assert!(peak > 0.05, "Dual rack audio output was silent: peak={peak}");
}

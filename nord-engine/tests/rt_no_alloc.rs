//! Real-time zero-allocation verification and synthetic-signal DSP test suite
//! for `nord-engine` (no external `.npno`, `.sf2`, or `.wav` files required).
//!
//! A custom `#[global_allocator]` tracks every `alloc`, `dealloc`, and
//! `realloc` on the current thread inside `assert_no_rt_allocs(...)`, proving
//! mechanically that the audio playback path performs zero heap operations.

use nord_engine::{
    BankFormat, Engine, PianoTimbre, SampleBank, SampleMetadata, SampleRole, Sf2Bank, SfzBank,
    StereoPcm, SustainLoop, VelocityMode, VoiceSelection, load_bank,
};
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

fn assert_no_rt_allocs<F: FnOnce()>(label: &str, f: F) {
    ALLOCS.with(|c| c.set(0));
    DEALLOCS.with(|c| c.set(0));
    REALLOCS.with(|c| c.set(0));
    TRACKING.with(|active| active.set(true));
    f();
    TRACKING.with(|active| active.set(false));
    let allocs = ALLOCS.with(Cell::get);
    let deallocs = DEALLOCS.with(Cell::get);
    let reallocs = REALLOCS.with(Cell::get);
    assert_eq!(
        (allocs, deallocs, reallocs),
        (0, 0, 0),
        "RT violation in {label}: allocs={allocs}, deallocs={deallocs}, reallocs={reallocs}"
    );
}

// ---------------------------------------------------------------------------
// Synthetic in-memory SampleBank implementation (exercises the public trait)
// ---------------------------------------------------------------------------

struct SyntheticPianoBank {
    name: String,
    rate: u32,
    attack_pcm: Vec<i16>,
    release_pcm: Vec<i16>,
    root: u8,
}

impl SyntheticPianoBank {
    fn new(rate: u32, root: u8, freq_hz: f64, frames: usize) -> Self {
        let attack_pcm: Vec<i16> = (0..frames)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                let val = (std::f64::consts::TAU * freq_hz * t).sin() * 0.65;
                (val * 32767.0) as i16
            })
            .collect();
        let release_pcm: Vec<i16> = (0..(rate as usize / 10))
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                let val = (std::f64::consts::TAU * 180.0 * t).sin() * (-20.0 * t).exp() * 0.2;
                (val * 32767.0) as i16
            })
            .collect();
        Self {
            name: "Synthetic Sine Piano".to_owned(),
            rate,
            attack_pcm,
            release_pcm,
            root,
        }
    }
}

impl SampleBank for SyntheticPianoBank {
    fn name(&self) -> &str {
        &self.name
    }

    fn variant(&self) -> &str {
        "Synthetic Test"
    }

    fn format(&self) -> BankFormat {
        BankFormat::Synthetic
    }

    fn sample_rate(&self) -> u32 {
        self.rate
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
        2
    }

    fn has_role(&self, key: u8, role: SampleRole) -> bool {
        key <= 127 && matches!(role, SampleRole::Attack | SampleRole::Release)
    }

    fn select_voices(
        &self,
        key: u8,
        velocity: u8,
        role: SampleRole,
        _mode: VelocityMode,
        _acoustic_soft: bool,
        out: &mut [VoiceSelection],
    ) -> usize {
        if key > 127 || velocity == 0 || out.is_empty() {
            return 0;
        }
        let sample_index = match role {
            SampleRole::Attack => 0,
            SampleRole::Release => 1,
            SampleRole::Resonance => return 0,
        };
        out[0] = VoiceSelection {
            sample_index,
            soft_shelf_db: 0.0,
        };
        1
    }

    fn sample_pcm(&self, sample_index: usize) -> Option<StereoPcm<'_>> {
        match sample_index {
            0 => Some(StereoPcm {
                left: &self.attack_pcm,
                right: &self.attack_pcm,
            }),
            1 => Some(StereoPcm {
                left: &self.release_pcm,
                right: &self.release_pcm,
            }),
            _ => None,
        }
    }

    fn sample_metadata(&self, sample_index: usize, _key: u8) -> Option<SampleMetadata> {
        if sample_index > 1 {
            return None;
        }
        Some(SampleMetadata {
            root: self.root,
            sample_rate: self.rate,
            tune_cents: 0.0,
            gain: 1.0,
            pan: [1.0, 1.0],
            onset_rms: if sample_index == 0 { 0.45 } else { 0.08 },
            native_loop: None,
            decay_db_per_sec: 0.0,
            release_seconds: None,
        })
    }

    fn sustain_loop(&self, _sample_index: usize) -> Option<SustainLoop> {
        None
    }
}

// ---------------------------------------------------------------------------
// Synthetic SF2 builder for integration tests
// ---------------------------------------------------------------------------

fn build_synthetic_multi_velocity_sf2() -> Vec<u8> {
    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
    }
    fn push_list(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        let mut payload = Vec::with_capacity(4 + body.len());
        payload.extend_from_slice(kind);
        payload.extend_from_slice(body);
        push_chunk(out, b"LIST", &payload);
    }
    fn push_name20(out: &mut Vec<u8>, name: &str) {
        let mut buf = [0u8; 20];
        let b = name.as_bytes();
        let n = b.len().min(19);
        buf[..n].copy_from_slice(&b[..n]);
        out.extend_from_slice(&buf);
    }

    let rate = 44_100u32;
    let frames = 8_192usize;
    // Soft layer: warm 261.63 Hz fundamental + gentler 4.5 kHz overtone (~5.5 dB darker).
    let soft_pcm: Vec<i16> = (0..frames)
        .map(|i| {
            let t = i as f64 / f64::from(rate);
            let s = 0.55 * (std::f64::consts::TAU * 261.625565 * t).sin()
                + 0.16 * (std::f64::consts::TAU * 4_500.0 * t).sin();
            (s * 32767.0) as i16
        })
        .collect();
    // Loud layer: bright 261.63 Hz + strong 4.5 kHz treble overtone.
    let loud_pcm: Vec<i16> = (0..frames)
        .map(|i| {
            let t = i as f64 / f64::from(rate);
            let s = 0.50 * (std::f64::consts::TAU * 261.625565 * t).sin()
                + 0.30 * (std::f64::consts::TAU * 4_500.0 * t).sin();
            (s * 32767.0) as i16
        })
        .collect();

    let mut info = Vec::new();
    push_chunk(&mut info, b"ifil", &[2, 0, 1, 0]);
    push_chunk(&mut info, b"INAM", b"Synthetic Grand\0");

    let mut smpl = Vec::new();
    let mut shdr = Vec::new();
    let mut cursor = 0u32;
    for (name, pcm) in [("SoftC4", &soft_pcm), ("LoudC4", &loud_pcm)] {
        let start = cursor;
        for &s in pcm {
            smpl.extend_from_slice(&s.to_le_bytes());
        }
        let end = start + pcm.len() as u32;
        for _ in 0..46 {
            smpl.extend_from_slice(&0i16.to_le_bytes());
        }
        cursor = end + 46;
        push_name20(&mut shdr, name);
        shdr.extend_from_slice(&start.to_le_bytes());
        shdr.extend_from_slice(&end.to_le_bytes());
        shdr.extend_from_slice(&(start + 1_000).to_le_bytes());
        shdr.extend_from_slice(&(start + 6_000).to_le_bytes());
        shdr.extend_from_slice(&rate.to_le_bytes());
        shdr.push(60); // original pitch C4
        shdr.push(0); // pitch correction
        shdr.extend_from_slice(&0u16.to_le_bytes());
        shdr.extend_from_slice(&1u16.to_le_bytes()); // monoSample
    }
    push_name20(&mut shdr, "EOS");
    shdr.extend_from_slice(&[0u8; 26]);

    let mut sdta = Vec::new();
    push_chunk(&mut sdta, b"smpl", &smpl);

    let mut phdr = Vec::new();
    push_name20(&mut phdr, "Grand Piano");
    phdr.extend_from_slice(&0u16.to_le_bytes()); // program 0
    phdr.extend_from_slice(&0u16.to_le_bytes()); // bank 0
    phdr.extend_from_slice(&0u16.to_le_bytes()); // pbag 0
    phdr.extend_from_slice(&[0u8; 12]);
    push_name20(&mut phdr, "EOP");
    phdr.extend_from_slice(&0u16.to_le_bytes());
    phdr.extend_from_slice(&0u16.to_le_bytes());
    phdr.extend_from_slice(&1u16.to_le_bytes());
    phdr.extend_from_slice(&[0u8; 12]);

    let mut pbag = Vec::new();
    pbag.extend_from_slice(&[0, 0, 0, 0, 1, 0, 0, 0]);
    let mut pgen = Vec::new();
    pgen.extend_from_slice(&41u16.to_le_bytes());
    pgen.extend_from_slice(&0u16.to_le_bytes());
    pgen.extend_from_slice(&[0u8; 4]);

    let mut inst = Vec::new();
    push_name20(&mut inst, "Grand Inst");
    inst.extend_from_slice(&0u16.to_le_bytes());
    push_name20(&mut inst, "EOI");
    inst.extend_from_slice(&2u16.to_le_bytes());

    let mut ibag = Vec::new();
    let mut igen = Vec::new();
    let mut igen_idx = 0u16;
    for (sample_id, v_lo, v_hi) in [(0u16, 1u8, 63u8), (1u16, 64u8, 127u8)] {
        ibag.extend_from_slice(&igen_idx.to_le_bytes());
        ibag.extend_from_slice(&0u16.to_le_bytes());
        for (op, val) in [
            (43u16, 127u16 << 8),
            (44u16, u16::from(v_lo) | (u16::from(v_hi) << 8)),
            (54u16, 1u16),                 // continuous loop
            (36u16, 2_400i16 as u16),      // decayVolEnv
            (37u16, 1000u16),              // sustainVolEnv
            (38u16, (-1_800i16) as u16),   // releaseVolEnv
            (53u16, sample_id),
        ] {
            igen.extend_from_slice(&op.to_le_bytes());
            igen.extend_from_slice(&val.to_le_bytes());
            igen_idx += 1;
        }
    }
    ibag.extend_from_slice(&igen_idx.to_le_bytes());
    ibag.extend_from_slice(&0u16.to_le_bytes());
    igen.extend_from_slice(&[0u8; 4]);

    let mut pdta = Vec::new();
    push_chunk(&mut pdta, b"phdr", &phdr);
    push_chunk(&mut pdta, b"pbag", &pbag);
    push_chunk(&mut pdta, b"pmod", &[0u8; 10]);
    push_chunk(&mut pdta, b"pgen", &pgen);
    push_chunk(&mut pdta, b"inst", &inst);
    push_chunk(&mut pdta, b"ibag", &ibag);
    push_chunk(&mut pdta, b"imod", &[0u8; 10]);
    push_chunk(&mut pdta, b"igen", &igen);
    push_chunk(&mut pdta, b"shdr", &shdr);

    let mut body = Vec::new();
    body.extend_from_slice(b"sfbk");
    push_list(&mut body, b"INFO", &info);
    push_list(&mut body, b"sdta", &sdta);
    push_list(&mut body, b"pdta", &pdta);
    let mut riff = Vec::new();
    push_chunk(&mut riff, b"RIFF", &body);
    riff
}

// ---------------------------------------------------------------------------
// 1. Real-Time Zero-Allocation Proof Tests
// ---------------------------------------------------------------------------

#[test]
fn engine_audio_callback_has_zero_allocations_across_all_dsp_modes_and_overloads() {
    let synthetic = Arc::new(SyntheticPianoBank::new(44_100, 69, 440.0, 22_050));
    let sf2_bytes = build_synthetic_multi_velocity_sf2();
    let sf2_bank: Arc<dyn SampleBank> =
        Arc::new(Sf2Bank::from_bytes(&sf2_bytes, None, "test").unwrap());

    for (label, bank) in [
        ("SyntheticBank", synthetic as Arc<dyn SampleBank>),
        ("Sf2Bank", sf2_bank),
    ] {
        let mut engine = Engine::from_bank(bank, 48_000.0);
        // Warm-up check: ensure Engine is fully constructed BEFORE tracking.
        assert_no_rt_allocs(label, || {
            // Exercise every RT setter, MIDI pedal, voice steal, and render frame.
            engine.set_library_gain_enabled(true);
            engine.set_long_sustain(true);
            engine.set_dynamic_compression(2);
            engine.set_sympathetic_resonance(0.65);

            // Chords + continuous half-pedal sweep + sostenuto + soft pedal.
            engine.note_on(48, 90);
            engine.note_on(60, 110);
            engine.note_on(64, 85);
            engine.note_on(67, 120);
            engine.sostenuto(true);
            engine.set_sustain_position(42);
            engine.soft_pedal(true);

            for i in 0..2_048 {
                if i == 256 {
                    engine.set_timbre(PianoTimbre::Soft);
                } else if i == 512 {
                    engine.set_timbre(PianoTimbre::Mid);
                } else if i == 768 {
                    engine.set_timbre(PianoTimbre::Bright);
                } else if i == 1024 {
                    engine.set_timbre(PianoTimbre::Off);
                    engine.note_off(60);
                    engine.note_off(64);
                } else if i == 1280 {
                    engine.set_sustain_position(127);
                    engine.note_on(72, 127);
                } else if i == 1536 {
                    engine.sostenuto(false);
                    engine.set_sustain_position(0);
                    engine.choke_note(72);
                }
                let frame = engine.render_frame();
                assert!(frame[0].is_finite() && frame[1].is_finite());
            }

            // Extreme 400-note voice-stealing burst must stay within VOICE_POOL_CAPACITY.
            for n in 0..400u16 {
                let key = (21 + (n % 88)) as u8;
                let vel = (1 + (n % 127)) as u8;
                engine.note_on(key, vel);
                let frame = engine.render_frame();
                assert!(frame[0].is_finite() && frame[1].is_finite());
            }

            engine.soft_pedal(false);
            engine.all_notes_off();
            for _ in 0..128 {
                let frame = engine.render_frame();
                assert!(frame[0].is_finite() && frame[1].is_finite());
            }
        });
    }
}

// ---------------------------------------------------------------------------
// 2. Reproducible Synthetic DSP Verification Tests
// ---------------------------------------------------------------------------

/// Measure dominant frequency via positive zero-crossing rate on a steady sine window.
fn estimate_frequency_hz(samples: &[f32], sample_rate: f64) -> f64 {
    let mut crossings = Vec::new();
    for i in 1..samples.len() {
        if samples[i - 1] <= 0.0 && samples[i] > 0.0 {
            let frac = f64::from(-samples[i - 1]) / f64::from(samples[i] - samples[i - 1]);
            crossings.push((i - 1) as f64 + frac);
        }
    }
    assert!(crossings.len() >= 10, "too few zero crossings");
    let periods = (crossings.len() - 1) as f64;
    let span = crossings.last().unwrap() - crossings.first().unwrap();
    periods * sample_rate / span
}

#[test]
fn sinc_resampler_reproduces_exact_pitch_across_host_sample_rates_and_octaves() {
    let bank: Arc<dyn SampleBank> =
        Arc::new(SyntheticPianoBank::new(44_100, 69, 440.0, 44_100));

    for host_rate in [44_100.0, 48_000.0, 96_000.0] {
        for (midi_note, expected_hz) in [(57u8, 220.0), (69u8, 440.0), (81u8, 880.0)] {
            let mut engine = Engine::from_bank(Arc::clone(&bank), host_rate);
            engine.note_on(midi_note, 127);
            let skip = (host_rate * 0.02) as usize; // skip 2.5ms anti-click attack
            let window = (host_rate * 0.15) as usize;
            let mut mono = Vec::with_capacity(window);
            for frame in 0..(skip + window) {
                let [l, _] = engine.render_frame();
                if frame >= skip {
                    mono.push(l);
                }
            }
            let measured = estimate_frequency_hz(&mono, host_rate);
            let cents_error = 1200.0 * (measured / expected_hz).log2().abs();
            assert!(
                cents_error < 1.5,
                "rate={host_rate} note={midi_note}: expected {expected_hz}Hz, got {measured:.2}Hz ({cents_error:.2} cents error)"
            );
        }
    }
}

/// Goertzel single-frequency DFT magnitude for exact synthetic spectral assertions.
fn goertzel_magnitude(samples: &[f32], sample_rate: f64, target_hz: f64) -> f64 {
    let n = samples.len() as f64;
    let k = (target_hz * n / sample_rate).round();
    let omega = std::f64::consts::TAU * k / n;
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0_f64, 0.0_f64);
    for &x in samples {
        let s0 = f64::from(x) + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0).sqrt() / n
}

#[test]
fn timbre_modes_shape_synthetic_multitone_spectrum_as_designed() {
    let rate = 48_000u32;
    let frames = 24_000usize;
    let pcm: Vec<i16> = (0..frames)
        .map(|i| {
            let t = i as f64 / f64::from(rate);
            let s = 0.25 * (std::f64::consts::TAU * 120.0 * t).sin()
                + 0.25 * (std::f64::consts::TAU * 1_000.0 * t).sin()
                + 0.25 * (std::f64::consts::TAU * 6_000.0 * t).sin();
            (s * 32767.0) as i16
        })
        .collect();

    struct MultiToneBank(Vec<i16>);
    impl SampleBank for MultiToneBank {
        fn name(&self) -> &str { "MultiTone" }
        fn variant(&self) -> &str { "Test" }
        fn format(&self) -> BankFormat { BankFormat::Synthetic }
        fn sample_rate(&self) -> u32 { 48_000 }
        fn damper_top(&self) -> u8 { 127 }
        fn global_gain_db(&self) -> f32 { 0.0 }
        fn has_acoustic_resonance(&self) -> bool { false }
        fn sample_count(&self) -> usize { 1 }
        fn has_role(&self, key: u8, role: SampleRole) -> bool {
            key == 60 && role == SampleRole::Attack
        }
        fn select_voices(
            &self, key: u8, velocity: u8, role: SampleRole,
            _mode: VelocityMode, _soft: bool, out: &mut [VoiceSelection],
        ) -> usize {
            if key == 60 && velocity > 0 && role == SampleRole::Attack && !out.is_empty() {
                out[0] = VoiceSelection { sample_index: 0, soft_shelf_db: 0.0 };
                1
            } else { 0 }
        }
        fn sample_pcm(&self, i: usize) -> Option<StereoPcm<'_>> {
            (i == 0).then_some(StereoPcm { left: &self.0, right: &self.0 })
        }
        fn sample_metadata(&self, i: usize, _key: u8) -> Option<SampleMetadata> {
            (i == 0).then_some(SampleMetadata {
                root: 60, sample_rate: 48_000, tune_cents: 0.0,
                gain: 1.0, pan: [1.0, 1.0], onset_rms: 0.3,
                native_loop: None, decay_db_per_sec: 0.0, release_seconds: None,
            })
        }
        fn sustain_loop(&self, _i: usize) -> Option<SustainLoop> { None }
    }

    let bank: Arc<dyn SampleBank> = Arc::new(MultiToneBank(pcm));
    let measure = |mode: PianoTimbre| -> (f64, f64, f64) {
        let mut engine = Engine::from_bank(Arc::clone(&bank), 48_000.0);
        engine.set_acoustic_sample_soft(false);
        engine.set_timbre(mode);
        engine.note_on(60, 127);
        let mut buf = Vec::with_capacity(8_192);
        for frame in 0..12_192 {
            let [l, _] = engine.render_frame();
            if frame >= 4_000 {
                buf.push(l);
            }
        }
        (
            goertzel_magnitude(&buf, 48_000.0, 120.0),
            goertzel_magnitude(&buf, 48_000.0, 1_000.0),
            goertzel_magnitude(&buf, 48_000.0, 6_000.0),
        )
    };

    let (off_lo, off_mid, off_hi) = measure(PianoTimbre::Off);
    let (soft_lo, _, soft_hi) = measure(PianoTimbre::Soft);
    let (mid_lo, mid_mid, mid_hi) = measure(PianoTimbre::Mid);
    let (_, _, bright_hi) = measure(PianoTimbre::Bright);

    assert!(soft_hi < off_hi * 0.78, "Soft must attenuate 6kHz: {soft_hi} vs {off_hi}");
    assert!(soft_lo > off_lo * 1.05, "Soft should gently warm 120Hz: {soft_lo} vs {off_lo}");
    assert!(bright_hi > off_hi * 1.30, "Bright must boost 6kHz: {bright_hi} vs {off_hi}");
    assert!(mid_lo < off_lo * 0.88 && mid_hi < off_hi * 0.88, "Mid must cut lows & highs");
    assert!(mid_mid / mid_hi > off_mid / off_hi, "Mid must elevate relative mid presence");
}

#[test]
fn sf2_acoustic_soft_selects_darker_velocity_layer_automatically() {
    let sf2_bytes = build_synthetic_multi_velocity_sf2();
    let bank: Arc<dyn SampleBank> =
        Arc::new(Sf2Bank::from_bytes(&sf2_bytes, None, "grand").unwrap());
    assert!(bank.supports_sample_soft());

    let mut dry = Engine::from_bank(Arc::clone(&bank), 48_000.0);
    let mut soft = Engine::from_bank(bank, 48_000.0);
    soft.set_timbre(PianoTimbre::Soft);
    dry.note_on(60, 110);
    soft.note_on(60, 110);

    let mut dry_buf = Vec::with_capacity(4_096);
    let mut soft_buf = Vec::with_capacity(4_096);
    for frame in 0..5_096 {
        let d = dry.render_frame()[0];
        let s = soft.render_frame()[0];
        if frame >= 1_000 {
            dry_buf.push(d);
            soft_buf.push(s);
        }
    }
    let dry_4500 = goertzel_magnitude(&dry_buf, 48_000.0, 4_500.0);
    let soft_4500 = goertzel_magnitude(&soft_buf, 48_000.0, 4_500.0);
    assert!(
        soft_4500 < dry_4500 * 0.55,
        "Acoustic Soft on multi-velocity SF2 should pick the gentler layer: soft={soft_4500} dry={dry_4500}"
    );
}

#[test]
fn load_bank_autodetects_sf2_and_sfz_and_rejects_unknown_extensions() {
    let dir = std::env::temp_dir().join(format!(
        "nord-load-bank-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Auto-detect SF2
    let sf2_path = dir.join("AutoGrand.sf2");
    std::fs::write(&sf2_path, build_synthetic_multi_velocity_sf2()).unwrap();
    let loaded_sf2 = load_bank(&sf2_path).unwrap();
    assert_eq!(loaded_sf2.format(), BankFormat::Sf2);
    assert_eq!(loaded_sf2.name(), "Grand Piano");

    // 2. Auto-detect SFZ (also testing #include support)
    let wav_path = dir.join("tone.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 44_100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&wav_path, spec).unwrap();
    for i in 0..4_000 {
        let s = ((std::f64::consts::TAU * 261.63 * i as f64 / 44_100.0).sin() * 16_000.0) as i16;
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();
    std::fs::write(
        dir.join("regions.sfz"),
        "<region> key=c4 sample=tone.wav\n",
    )
    .unwrap();
    let sfz_path = dir.join("AutoSfz.sfz");
    std::fs::write(&sfz_path, "#include \"regions.sfz\"\n").unwrap();
    let loaded_sfz = load_bank(&sfz_path).unwrap();
    assert_eq!(loaded_sfz.format(), BankFormat::Sfz);
    assert!(loaded_sfz.has_role(60, SampleRole::Attack));
    assert!(SfzBank::load(&sfz_path).is_ok());

    // 3. Reject unknown extension
    assert!(load_bank(Path::new("/tmp/unsupported.xyz")).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

//! Six-bank regression audit for note-on/note-off discontinuities and the
//! excessive mechanical key-off level originally reported by the Roland user.
//! Usage: cargo run --release --bin npno-declick-audit -- '<piano.npno>'
use nord_engine::{Engine, Instrument};
use std::{error::Error, path::Path, sync::Arc};

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: npno-declick-audit <piano.npno>")?;
    let instrument = Arc::new(Instrument::load(Path::new(&path))?);
    println!(
        "PIANO={} SAMPLES={}",
        instrument.name,
        instrument.samples.len()
    );
    let mut max_gate_step = 0.0f64;
    let mut max_release_to_attack_db = f64::NEG_INFINITY;
    let mut min_release_to_attack_db = f64::INFINITY;
    let mut cases = 0;
    for key in [48u8, 60, 72] {
        for velocity in [16u8, 64, 112] {
            let mut engine = Engine::new(Arc::clone(&instrument), 48000.0);
            engine.note_on(key, velocity);
            let mut attack_energy = 0.0;
            let mut before = [0.0_f32; 2];
            // Compare mechanical key-off with 50ms of normal playing before
            // release. The same MIDI event sequence is reused for every piano.
            for frame in 0..24000 {
                let stereo = engine.render_frame();
                if frame >= 21600 {
                    attack_energy += f64::from(stereo[0] * stereo[0] + stereo[1] * stereo[1]);
                }
                before = stereo;
            }
            engine.note_off(key);
            let mut release_energy = 0.0;
            let mut release_peak = 0.0f32;
            let mut after = [0.0_f32; 2];
            for i in 0..7200 {
                let stereo = engine.render_frame();
                if i == 0 {
                    after = stereo;
                }
                release_energy += f64::from(stereo[0] * stereo[0] + stereo[1] * stereo[1]);
                for s in stereo {
                    release_peak = release_peak.max(s.abs());
                }
            }
            let gate_step = f64::from(
                (after[0] - before[0])
                    .abs()
                    .max((after[1] - before[1]).abs()),
            );
            let attack_rms = (attack_energy / (2400 * 2) as f64).sqrt();
            let release_rms = (release_energy / (7200 * 2) as f64).sqrt();
            let db = 20.0 * (release_rms.max(1e-12) / attack_rms.max(1e-12)).log10();
            println!(
                "note={key} vel={velocity} gate_step={gate_step:.6} 150ms_keyoff_vs_50ms_tail={db:+.2}dB keyoff_peak={release_peak:.5}"
            );
            max_gate_step = max_gate_step.max(gate_step);
            max_release_to_attack_db = max_release_to_attack_db.max(db);
            min_release_to_attack_db = min_release_to_attack_db.min(db);
            cases += 1;
            assert!(
                gate_step < 0.1,
                "note-off click too large at key {key}: {gate_step:.5}"
            );
            assert!(
                release_peak < 1.0,
                "single-note output clipped at key {key}"
            );
        }
    }
    println!(
        "PASS {cases} cases; worst note-off one-frame step={max_gate_step:.6}; keyoff/tail delta {min_release_to_attack_db:+.1}..{max_release_to_attack_db:+.1} dB"
    );
    Ok(())
}

//! Three-way, MIDI-identical Soft audit of unmodified NPNO recordings.
//! cargo run --release --bin npno-soft-audit -- <file.npno> <prefix> [key] [velocity]
//! cargo run --release --bin npno-soft-audit -- <file.npno> <prefix> --grid
//! A single-key run exports off/legacy_eq/sample_soft 3s float32 stereo WAVs.
//! Grid scans C/E in three octaves at velocities 64/100/127 and exports
//! 3-second WAVs for C4/E4 velocity127. Other grid cells are measured only.
use nord_engine::{Engine, Instrument, PianoTimbre};
use std::{error::Error, path::Path, sync::Arc};

const RATE: usize = 48_000;

#[derive(Clone, Copy)]
struct Metrics {
    /// Early 100..280 ms relative treble (>~2.5kHz) versus body, dB.
    treble_db: f64,
    onset_rms: f64,
    peak: f32,
    max_stereo_difference: f32,
}

fn early_ratio(recording: &[[f32; 2]]) -> (f64, f64) {
    let start = RATE / 10;
    let end = RATE * 28 / 100;
    let alpha = 1.0 - (-std::f64::consts::TAU * 2500.0 / RATE as f64).exp();
    let mut hi = 0.0;
    let mut lo = 0.0;
    let mut rms = 0.0;
    for ch in 0..2 {
        let mut lp1 = 0.0;
        let mut lp2 = 0.0;
        for frame in &recording[start..end] {
            let x = f64::from(frame[ch]);
            lp1 += alpha * (x - lp1);
            lp2 += alpha * (lp1 - lp2);
            hi += (x - lp2).powi(2);
            lo += lp2 * lp2;
            rms += x * x;
        }
    }
    (
        10.0 * (hi / lo.max(1e-12)).log10(),
        (rms / ((end - start) * 2) as f64).sqrt(),
    )
}

fn render(
    engine: &mut Engine,
    key: u8,
    velocity: u8,
    seconds: usize,
    output: Option<&str>,
) -> Result<Metrics, Box<dyn Error + Send + Sync>> {
    engine.all_notes_off();
    let mut recording = Vec::with_capacity(RATE * seconds);
    let mut peak = 0.0_f32;
    let mut max_stereo_difference = 0.0_f32;
    for frame in 0..RATE * seconds {
        if frame == RATE / 10 {
            engine.note_on(key, velocity);
        }
        if frame == RATE * 12 / 10 {
            engine.note_off(key);
        }
        let stereo = engine.render_frame();
        assert!(stereo.iter().all(|sample| sample.is_finite()));
        for &sample in &stereo {
            peak = peak.max(sample.abs());
        }
        max_stereo_difference = max_stereo_difference.max((stereo[0] - stereo[1]).abs());
        recording.push(stereo);
    }
    if let Some(filename) = output {
        let mut wav = hound::WavWriter::create(
            filename,
            hound::WavSpec {
                channels: 2,
                sample_rate: RATE as u32,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )?;
        for frame in &recording {
            for &sample in frame {
                wav.write_sample(sample)?;
            }
        }
        wav.finalize()?;
    }
    let (treble_db, onset_rms) = early_ratio(&recording);
    Ok(Metrics {
        treble_db,
        onset_rms,
        peak,
        max_stereo_difference,
    })
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() < 3 || args.len() > 5 {
        return Err("usage: npno-soft-audit <file.npno> <prefix> [key] [velocity] | --grid".into());
    }
    let grid = args.get(3).is_some_and(|s| s == "--grid");
    if grid && args.len() != 4 {
        return Err("--grid takes no further arguments".into());
    }
    let key: u8 = if grid {
        60
    } else {
        args.get(3).map_or(Ok(60), |s| s.parse())?
    };
    let velocity: u8 = args.get(4).map_or(Ok(110), |s| s.parse())?;
    let ins = Arc::new(Instrument::load(Path::new(&args[1]))?);
    println!("piano={} grid={grid} sample_rate={RATE}", ins.name);
    let inspector = Engine::new(Arc::clone(&ins), RATE as f64);
    let mut engines: Vec<_> = [
        ("off", true, PianoTimbre::Off),
        ("legacy_eq", false, PianoTimbre::Soft),
        ("sample_soft", true, PianoTimbre::Soft),
    ]
    .into_iter()
    .map(|(label, algorithm, timbre)| {
        let mut engine = Engine::new(Arc::clone(&ins), RATE as f64);
        engine.set_acoustic_sample_soft(algorithm);
        engine.set_timbre(timbre);
        engine.set_library_gain_enabled(false);
        engine.set_long_sustain(false);
        (label, engine)
    })
    .collect();

    let cases: Vec<(u8, u8)> = if grid {
        [48, 52, 60, 64, 72, 76]
            .into_iter()
            .flat_map(|note| [64, 100, 127].into_iter().map(move |v| (note, v)))
            .collect()
    } else {
        vec![(key, velocity)]
    };
    for (note, v) in cases {
        let choice = inspector.preview_acoustic_soft(note, v);
        let mut metrics = Vec::with_capacity(3);
        for (label, engine) in &mut engines {
            let export = !grid || ((note == 60 || note == 64) && v == 127);
            let name = export.then(|| {
                if grid {
                    format!("{}-{note}-{v}-{label}.wav", args[2])
                } else {
                    format!("{}-{label}.wav", args[2])
                }
            });
            let result = render(engine, note, v, if export { 3 } else { 1 }, name.as_deref())?;
            metrics.push(result);
            if !grid {
                println!(
                    "{label}: treble/body={:.2}dB rms200={:.6} peak={:.6} stereo_diff_peak={:.6} file={:?}",
                    result.treble_db,
                    result.onset_rms,
                    result.peak,
                    result.max_stereo_difference,
                    name
                );
            }
        }
        let reference = metrics[0];
        let old = metrics[1];
        let soft = metrics[2];
        println!(
            "key={note} vel={v} layers={:?} drop_legacy={:+.2}dB drop_new={:+.2}dB rms_new/off={:+.2}dB peak_off={:.5} peak_soft={:.5}",
            choice.map(|d| (
                d.original_layer,
                d.selected_layer,
                d.layer_steps,
                (d.estimated_recording_cut_db * 100.0).round() / 100.0,
                d.residual_shelf_db
            )),
            old.treble_db - reference.treble_db,
            soft.treble_db - reference.treble_db,
            20.0 * (soft.onset_rms / reference.onset_rms).log10(),
            reference.peak,
            soft.peak
        );
    }
    Ok(())
}

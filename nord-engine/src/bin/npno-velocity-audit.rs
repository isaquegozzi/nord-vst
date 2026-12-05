//! Measure dynamic range of actual sample playback rather than only the gain function.
//! cargo run --release --bin npno-velocity-audit -- '../../Royal Grand 3D XL 6.1.npno'
use nord_engine::{Engine, Instrument};
use std::{error::Error, path::Path, sync::Arc};

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<_> = std::env::args().collect();
    let path = args
        .get(1)
        .ok_or("usage: npno-velocity-audit <file.npno> [dyn-comp-level: 0..3]")?;
    let dyncomp: u8 = args.get(2).map_or(Ok(0), |value| value.parse())?;
    if dyncomp > 3 {
        return Err("dyn-comp-level must be 0..3".into());
    }
    let piano = Arc::new(Instrument::load(Path::new(&path))?);
    println!(
        "SAMPLE={} FILE={} NPNO_PCM_STROKES={}",
        piano.name,
        path,
        piano.samples.len()
    );
    let keys = [48u8, 60, 72];
    let velocities = [1u8, 10, 22, 35, 50, 64, 80, 96, 110, 127];
    for key in keys {
        let mut engine = Engine::new(Arc::clone(&piano), 48_000.0);
        engine.set_dynamic_compression(dyncomp);
        engine.output_gain = 1.0;
        print!(
            "KEY={} TOUCH=NONE DYNCOMP={} NPNO_GAIN={:.1}dB",
            key,
            dyncomp,
            engine.library_gain_db()
        );
        let mut levels = Vec::new();
        for velocity in velocities {
            engine.all_notes_off();
            engine.note_on(key, velocity);
            let mut energy = 0.0f64;
            for _ in 0..(48_000 / 5) {
                let [left, right] = engine.render_frame();
                energy += (left * left + right * right) as f64 / 2.0;
            }
            let rms = (energy / (48_000 / 5) as f64).sqrt();
            let db = 20.0 * rms.max(1e-12).log10();
            levels.push(db);
            print!(" vel{velocity}={db:.2}dBFS");
        }
        println!(" RANGE={:.2}dB", levels[velocities.len() - 1] - levels[0]);
        assert!(
            levels[0] < levels[velocities.len() - 1] - 35.0,
            "Neutral velocity range needs truly quiet output"
        );
        assert!(
            levels[1] < levels[6] - 12.0,
            "Soft stroke and medium-hard stroke insufficiently separated"
        );
    }
    Ok(())
}

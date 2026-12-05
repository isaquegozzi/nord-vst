//! Audit original versus phase-matched extended sustain using the actual NPNO.
//! cargo run --release --bin npno-sustain-audit -- file.npno [note=60] [seconds=11] [prefix]
use nord_engine::{Engine, Instrument};
use std::{
    error::Error,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::Arc,
};

fn write_wav(path: &Path, frames: &[[f32; 2]], sample_rate: u32) -> std::io::Result<()> {
    let mut f = BufWriter::new(File::create(path)?);
    let data_len = (frames.len() * 8) as u32;
    f.write_all(b"RIFF")?;
    f.write_all(&(data_len + 36).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&16_u32.to_le_bytes())?;
    f.write_all(&3_u16.to_le_bytes())?; // IEEE floating-point WAV
    f.write_all(&2_u16.to_le_bytes())?;
    f.write_all(&sample_rate.to_le_bytes())?;
    f.write_all(&(sample_rate * 8).to_le_bytes())?;
    f.write_all(&8_u16.to_le_bytes())?;
    f.write_all(&32_u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for pair in frames {
        for value in pair {
            f.write_all(&value.to_le_bytes())?;
        }
    }
    f.flush()
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<String> = std::env::args().collect();
    let path = args
        .get(1)
        .ok_or("usage: npno-sustain-audit file.npno [note] [seconds] [prefix]")?;
    let key: u8 = args.get(2).map_or(Ok(60), |x| x.parse())?;
    let seconds: usize = args.get(3).map_or(Ok(11), |x| x.parse())?;
    let prefix = args.get(4);
    let instrument = Arc::new(Instrument::load(Path::new(path))?);
    let mut orig = Engine::new(Arc::clone(&instrument), 48_000.0);
    let mut extended = Engine::new(Arc::clone(&instrument), 48_000.0);
    orig.set_library_gain_enabled(false);
    extended.set_library_gain_enabled(false);
    extended.set_long_sustain(true);
    println!(
        "library={} samples={} analyzed-loops={} key={key} total={seconds}s",
        instrument.name,
        instrument.samples.len(),
        extended.analyzed_sustain_loops()
    );
    for velocity in [1_u8, 25, 50, 64, 80, 96, 100, 110, 127] {
        println!(
            "key={key} velocity={velocity} loop-quality={:?}",
            extended.sustain_loop_quality(key, velocity)
        );
    }
    orig.note_on(key, 100);
    extended.note_on(key, 100);
    for (mode, engine) in [("original", &mut orig), ("extended", &mut extended)] {
        let mut exported = Vec::with_capacity(48_000 * seconds);
        let mut highest_step = 0.0_f32;
        let mut prev = [0.0_f32; 2];
        for second in 0..seconds {
            let mut energy = 0.0_f64;
            let mut peak = 0.0_f32;
            for _ in 0..48_000 {
                let pair = engine.render_frame();
                for ch in 0..2 {
                    assert!(pair[ch].is_finite());
                    highest_step = highest_step.max((pair[ch] - prev[ch]).abs());
                    energy += f64::from(pair[ch] * pair[ch]);
                    peak = peak.max(pair[ch].abs());
                }
                prev = pair;
                exported.push(pair);
            }
            println!(
                "{mode} sec={second:02} rms={:.7} peak={peak:.7} active={}",
                (energy / 96_000.0).sqrt(),
                engine.active_voices()
            );
        }
        println!("{mode} largest-sample-step={highest_step:.7}");
        if let Some(prefix) = prefix {
            let filename = format!("{prefix}-{mode}.wav");
            write_wav(Path::new(&filename), &exported, 48_000)?;
            println!("wrote={filename}");
        }
    }
    Ok(())
}

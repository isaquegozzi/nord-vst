//! Deterministic dry-vs-timbre-vs-sympathetic comparison using original NPNO.
//! cargo run --release --bin npno-acoustics-audit -- '../../Royal Grand 3D XL 6.1.npno' royal-audit
use nord_engine::{Engine, Instrument, PianoTimbre};
use std::{error::Error, path::Path, sync::Arc, time::Instant};

fn render(
    instrument: Arc<Instrument>,
    mode: PianoTimbre,
    sympathetic: f32,
    name: &str,
) -> Result<(f64, f32, f64), Box<dyn Error + Send + Sync>> {
    let sample_rate = 48000usize;
    let mut engine = Engine::new(instrument, sample_rate as f64);
    engine.set_timbre(mode);
    engine.set_sympathetic_resonance(sympathetic);
    let mut writer = hound::WavWriter::create(
        format!("{name}.wav"),
        hound::WavSpec {
            channels: 2,
            sample_rate: sample_rate as u32,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    let events: &[(usize, u8, u8, u8)] = &[
        (0, 2, 64, 127),
        (4800, 1, 48, 85),
        (5500, 1, 60, 100),
        (7500, 1, 64, 85),
        (9600, 1, 67, 92),
        (14400, 1, 72, 80),
        (48000, 0, 48, 0),
        (48000, 0, 60, 0),
        (48000, 0, 64, 0),
        (48000, 0, 67, 0),
        (48000, 0, 72, 0),
        (144000, 2, 64, 0),
    ];
    let mut next = 0;
    let mut peak = 0.0f32;
    let mut sum = 0.0f64;
    let start = Instant::now();
    for frame in 0..192000 {
        while next < events.len() && events[next].0 <= frame {
            let (_, type_, note, vel) = events[next];
            match type_ {
                1 => engine.note_on(note, vel),
                0 => engine.note_off(note),
                2 => engine.sustain(vel >= 64),
                _ => unreachable!(),
            }
            next += 1;
        }
        let sample = engine.render_frame();
        for x in sample {
            assert!(x.is_finite());
            peak = peak.max(x.abs());
            sum += f64::from(x * x);
            writer.write_sample(x)?;
        }
    }
    writer.finalize()?;
    Ok(((sum / 384000.0).sqrt(), peak, start.elapsed().as_secs_f64()))
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: npno-acoustics-audit <piano.npno> <output-prefix>".into());
    }
    let instrument = Arc::new(Instrument::load(Path::new(&args[1]))?);
    let options = [
        (PianoTimbre::Off, 0.0, "off"),
        (PianoTimbre::Soft, 0.0, "soft"),
        (PianoTimbre::Mid, 0.0, "mid"),
        (PianoTimbre::Bright, 0.0, "bright"),
        (PianoTimbre::Off, 1.0, "sympathetic"),
    ];
    for (mode, resonance, label) in options {
        let name = format!("{}-{label}", args[2]);
        let (rms, peak, secs) = render(Arc::clone(&instrument), mode, resonance, &name)?;
        println!("{name}: rms={rms:.8} peak={peak:.6} offline_seconds={secs:.3}");
    }
    Ok(())
}

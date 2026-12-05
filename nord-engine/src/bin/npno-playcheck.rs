//! Repeatable audio regression cases for the user's Roland keyboard feedback.
//! Usage: npno-playcheck piano.npno output-prefix
use nord_engine::{Engine, Instrument};
use std::{error::Error, path::Path, sync::Arc};

fn render_case(
    piano: Arc<Instrument>,
    name: &str,
    output_prefix: &str,
    duration: f64,
    events: &[(f64, u8, u8, u8)],
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let rate = 48_000usize;
    let mut synth = Engine::new(piano, rate as f64);
    let path = format!("{output_prefix}-{name}.wav");
    let mut wav = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 2,
            sample_rate: rate as u32,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    let mut next = 0;
    let mut peak = 0.0f32;
    let mut sec_rms = 0.0f64;
    let mut sec_count = 0usize;
    for frame in 0..(duration * rate as f64).ceil() as usize {
        while next < events.len() && frame as f64 / rate as f64 >= events[next].0 {
            let (_, kind, key, vel) = events[next];
            match kind {
                0 => synth.note_off(key),
                1 => synth.note_on(key, vel),
                2 => synth.sustain(vel >= 64),
                _ => unreachable!(),
            }
            next += 1;
        }
        let stereo = synth.render_frame();
        for sample in stereo {
            peak = peak.max(sample.abs());
            sec_rms += f64::from(sample * sample);
            sec_count += 1;
            wav.write_sample(sample)?;
        }
        if (frame + 1) % rate == 0 {
            println!(
                "{name} sec={} rms={:.8} voices={}",
                (frame + 1) / rate,
                (sec_rms / sec_count as f64).sqrt(),
                synth.active_voices()
            );
            sec_rms = 0.0;
            sec_count = 0;
        }
    }
    wav.finalize()?;
    println!("{name} file={path} peak={peak:.6}");
    Ok(())
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: npno-playcheck <piano.npno> <output-prefix>".into());
    }
    let piano = Arc::new(Instrument::load(Path::new(&args[1]))?);
    println!("LOADED {}: {} samples", piano.name, piano.samples.len());
    render_case(
        Arc::clone(&piano),
        "hold",
        &args[2],
        14.0,
        &[(0.02, 1, 60, 105), (12.0, 0, 60, 0)],
    )?;
    render_case(
        Arc::clone(&piano),
        "velocity",
        &args[2],
        7.0,
        &[
            (0.10, 1, 60, 22),
            (0.6, 0, 60, 0),
            (1.65, 1, 60, 64),
            (2.15, 0, 60, 0),
            (3.25, 1, 60, 100),
            (3.75, 0, 60, 0),
            (4.9, 1, 60, 127),
            (5.4, 0, 60, 0),
        ],
    )?;
    let mut events = Vec::with_capacity(40);
    events.push((0.0, 2, 64, 127));
    // Twenty notes played in four overlapping clusters with pedal down,
    // followed by simultaneous key-up: exactly the reported muddy scenario.
    let notes = [
        48u8, 52, 55, 60, 64, 67, 71, 74, 76, 79, 83, 86, 60, 64, 67, 72, 76, 79, 83, 88,
    ];
    for (i, &note) in notes.iter().enumerate() {
        events.push((0.1 + i as f64 * 0.095, 1, note, 75 + (i % 5) as u8 * 6));
    }
    for &note in &notes {
        events.push((2.5, 0, note, 0));
    }
    events.push((10.0, 2, 64, 0));
    events.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    render_case(piano, "pedal", &args[2], 13.0, &events)?;
    Ok(())
}

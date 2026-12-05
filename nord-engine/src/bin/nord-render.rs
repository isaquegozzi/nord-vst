//! Deterministic stereo MIDI-event rendering for offline evaluation in REAPER.
//! Accepts any supported sample bank format: `.sf2`, `.sfz`, or `.npno`.
use nord_engine::{Engine, VelocityMode, load_bank};
use std::error::Error;
use std::path::Path;
use std::time::Instant;

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 || args.len() > 4 {
        return Err(
            "Usage: nord-render <source.sf2|source.sfz|source.npno> <output.wav> [sample-rate=48000]"
                .into(),
        );
    }
    let rate: u32 = args.get(3).map_or(Ok(48_000), |s| s.parse())?;
    if !(32_000..=192_000).contains(&rate) {
        return Err("Invalid sample rate".into());
    }
    let time = Instant::now();
    let bank = load_bank(Path::new(&args[1]))?;
    eprintln!(
        "Loaded {} [{} / {}]: {} samples in {:.2}s",
        bank.name(),
        bank.format(),
        bank.variant(),
        bank.sample_count(),
        time.elapsed().as_secs_f64()
    );
    let mut engine = Engine::from_bank(bank, rate as f64);
    engine.velocity_mode = VelocityMode::Distributed;
    if std::env::var_os("NORD_AUDITION_RAW_PCM").is_some() {
        if rate != 35_002 {
            return Err("NORD_AUDITION_RAW_PCM requires output rate 35002 Hz".into());
        }
        engine.audition_raw_pcm = true;
        engine.velocity_mode = VelocityMode::FixedLayer(0);
        engine.output_gain = 1.0;
    }
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut out = hound::WavWriter::create(&args[2], spec)?;
    let events = [
        (0.20f64, 1u8, 60u8, 90u8),
        (0.58, 1, 64, 108),
        (0.96, 1, 67, 78),
        (1.12, 0, 60, 0),
        (1.50, 0, 64, 0),
        (1.88, 0, 67, 0),
        (2.25, 2, 64, 127), // CC64 sustain pedal down
        (2.45, 1, 48, 114),
        (2.66, 1, 55, 91),
        (2.86, 1, 60, 50),
        (3.46, 0, 48, 0),
        (3.56, 0, 55, 0),
        (3.66, 0, 60, 0),
        (4.10, 2, 64, 0), // lift pedal, sound release samples
        (4.50, 1, 72, 127),
        (5.05, 0, 72, 0),
    ];
    let frames = rate as usize * 7;
    let mut next = 0;
    let mut peak = 0.0f32;
    for frame in 0..frames {
        let timestamp = frame as f64 / rate as f64;
        while next < events.len() && timestamp >= events[next].0 {
            let (_, event, key, value) = events[next];
            match event {
                0 => engine.note_off(key),
                1 => engine.note_on(key, value),
                2 => engine.sustain(value >= 64),
                _ => unreachable!(),
            }
            next += 1;
        }
        let stereo = engine.render_frame();
        for v in stereo {
            peak = peak.max(v.abs());
            out.write_sample(v)?;
        }
    }
    out.finalize()?;
    eprintln!(
        "RENDER={} RATE={} DURATION=7s PEAK={peak:.5} ELAPSED_SECONDS={:.2} (layers routed experimentally, no verified Nord engine envelope)",
        args[2],
        rate,
        time.elapsed().as_secs_f64()
    );
    Ok(())
}

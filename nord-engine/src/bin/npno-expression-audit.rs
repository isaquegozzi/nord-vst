//! Compare MIDI pedal articulation using one original NPNO library.
//! cargo run --release --bin npno-expression-audit -- '../../Royal Grand 3D XL 6.1.npno' royal-expression
//!
//! Every WAV is 3 seconds at 48kHz, with Timbre Off / Sympathetic 0,
//! so the differences come from MIDI articulation and recorded layers.
use nord_engine::{Engine, Instrument};
use std::{error::Error, path::Path, sync::Arc};

#[derive(Clone, Copy)]
enum Scenario {
    Dry,
    Half,
    Full,
    Sostenuto,
    Soft,
}

impl Scenario {
    fn label(self) -> &'static str {
        match self {
            Self::Dry => "dry",
            Self::Half => "half",
            Self::Full => "full",
            Self::Sostenuto => "sostenuto",
            Self::Soft => "soft",
        }
    }
}

fn render(
    instrument: Arc<Instrument>,
    prefix: &str,
    scenario: Scenario,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    const RATE: usize = 48_000;
    let mut engine = Engine::new(instrument, RATE as f64);
    let filename = format!("{prefix}-{}.wav", scenario.label());
    let mut wav = hound::WavWriter::create(
        &filename,
        hound::WavSpec {
            channels: 2,
            sample_rate: RATE as u32,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    let mut energy = 0.0_f64;
    let mut peak = 0.0_f32;
    for frame in 0..RATE * 3 {
        if frame == 0 {
            match scenario {
                Scenario::Half => engine.set_sustain_position(48),
                Scenario::Full => engine.set_sustain_position(127),
                Scenario::Soft => engine.soft_pedal(true),
                _ => {}
            }
        }
        if frame == RATE / 10 {
            engine.note_on(60, 100);
        }
        if frame == RATE * 3 / 10 && matches!(scenario, Scenario::Sostenuto) {
            engine.sostenuto(true);
        }
        if frame == RATE * 55 / 100 {
            engine.note_off(60);
        }
        if frame == RATE * 9 / 10 && matches!(scenario, Scenario::Sostenuto) {
            engine.note_on(64, 100);
        }
        if frame == RATE * 125 / 100 && matches!(scenario, Scenario::Sostenuto) {
            engine.note_off(64);
        }
        if frame == RATE * 23 / 10 {
            match scenario {
                Scenario::Full => engine.set_sustain_position(0),
                Scenario::Sostenuto => engine.sostenuto(false),
                _ => {}
            }
        }
        for x in engine.render_frame() {
            assert!(x.is_finite(), "non-finite PCM in {}", scenario.label());
            energy += f64::from(x * x);
            peak = peak.max(x.abs());
            wav.write_sample(x)?;
        }
    }
    wav.finalize()?;
    let rms = (energy / (RATE * 3 * 2) as f64).sqrt();
    println!("{filename}: rms={rms:.8} peak={peak:.6}");
    Ok(())
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: npno-expression-audit <piano.npno> <output-prefix>".into());
    }
    let instrument = Arc::new(Instrument::load(Path::new(&args[1]))?);
    for scenario in [
        Scenario::Dry,
        Scenario::Half,
        Scenario::Full,
        Scenario::Sostenuto,
        Scenario::Soft,
    ] {
        render(Arc::clone(&instrument), &args[2], scenario)?;
    }
    Ok(())
}

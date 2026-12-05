use nord_engine::Instrument;
use std::{error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let file = std::env::args()
        .nth(1)
        .ok_or("usage: npno-dynamics <file.npno>")?;
    let ins = Instrument::load(Path::new(&file))?;
    println!(
        "{} gain_db={} damper_top={}",
        ins.name,
        ins.global_gain_raw as f64 / 10.0,
        ins.damper_top
    );
    for key in [48, 60, 72] {
        let root = ins.key_map[key];
        println!("key={key} root={root}");
        for s in ins
            .samples
            .iter()
            .filter(|s| s.root == root && s.bank == nord_format::formats::npno::Bank::Attack)
        {
            let win = ((0.20 * ins.sample_rate as f64) as usize).min(s.frames());
            let (mut peak, mut energy) = (0.0_f64, 0.0_f64);
            for frame in 0..win {
                let amp = (s.pcm[0][frame] as f64 + s.pcm[1][frame] as f64) / 2.0 / 32768.0;
                peak = peak.max(amp.abs());
                energy += amp * amp;
            }
            let rms = (energy / win.max(1) as f64).sqrt();
            let frames = s.frames();
            let end = (0.2 * ins.sample_rate as f64) as usize;
            let tail_start = frames.saturating_sub(end);
            let tail = (tail_start..frames)
                .map(|f| {
                    let amp = (s.pcm[0][f] as f64 + s.pcm[1][f] as f64) / 2.0 / 32768.0;
                    amp * amp
                })
                .sum::<f64>()
                / (frames - tail_start).max(1) as f64;
            println!(
                "  layer={:3} sec={:5.2} rms200={:.6} peak200={:.5} tail_rms={:.6} trim={} decay={}",
                s.layer,
                s.frames() as f64 / ins.sample_rate as f64,
                rms,
                peak,
                tail.sqrt(),
                s.trim_raw,
                s.decay_raw
            );
        }
    }
    Ok(())
}

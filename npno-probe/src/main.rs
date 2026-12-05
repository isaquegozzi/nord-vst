//! Offline examination of user-supplied .npno files. Never mutates the original.
//! The `preview` action creates a WAV of one note, without emulating a Nord engine.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use nord_format::formats::npno::{self, Bank, Piano};

type DynError = Box<dyn std::error::Error>;

fn usage() -> DynError {
    "Usage: npno-probe inspect <file.npno> | preview <file.npno> <midi-note> <exact-stored-layer> <attack|resonance|release> <output.wav>".into()
}

fn read_piano(path: &str) -> Result<Piano, DynError> {
    let mut file = File::open(path)?;
    // This checks the container checksum, unlike Library::borrow.
    Ok(Piano::read_from(&mut file)?)
}

fn print_peak_memory() {
    // A Linux-only diagnostic, harmlessly omitted on Windows.
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        if let Some(line) = status.lines().find(|line| line.starts_with("VmHWM:")) {
            println!("PEAK_RESIDENT_MEMORY={}", line.trim());
        }
    }
}

fn inspect(path: &str) -> Result<(), DynError> {
    let piano = read_piano(path)?;
    let library = piano.library()?;
    let mut banks = BTreeMap::<String, usize>::new();
    let mut root_layers = BTreeMap::<u8, BTreeMap<String, BTreeSet<u8>>>::new();
    for stroke in library.strokes() {
        let bank = stroke
            .bank()
            .map(Bank::name)
            .unwrap_or("unknown")
            .to_string();
        *banks.entry(bank.clone()).or_default() += 1;
        root_layers
            .entry(stroke.root)
            .or_default()
            .entry(bank)
            .or_default()
            .insert(stroke.layer());
    }
    let covered = library
        .key_map()
        .iter()
        .filter(|&&v| v != npno::UNCOVERED)
        .count();
    let (name, variant) = library.name();
    println!("FILE={path}");
    println!("NAME={name} VARIANT={variant}");
    println!(
        "STREAM_VERSION=0x{:x} CHANNELS={} SAMPLE_RATE={}Hz",
        library.stream_version(),
        library.channels(),
        npno::codec::RATE
    );
    println!(
        "STROKES={} ROOTS={} COVERED_KEYS={} BANKS={banks:?}",
        library.strokes().len(),
        library.roots().len(),
        covered
    );
    println!(
        "GAIN_TENTHS_DB={} DAMPER_TOP={} BLOCK_BYTES={}",
        library.gain(),
        library.damper_top(),
        library.block_bytes()
    );
    for note in [21u8, 48, 60, 69, 72, 84, 108] {
        let root = library.key_root(note)?;
        println!(
            "KEY={note} ROOT={root:?} LAYERS={:?} FINE_TUNE={}",
            root.and_then(|r| root_layers.get(&r)),
            library.fine_tune(note)?
        );
    }
    // Decode representative C4 attack stroke to validate actual encoded audio.
    let root = library.key_root(60)?.ok_or("MIDI 60 is not covered")?;
    let stroke = library
        .strokes()
        .iter()
        .filter(|s| s.root == root && s.bank() == Some(Bank::Attack))
        .min_by_key(|s| s.layer())
        .ok_or("No attack stroke at middle C")?;
    let start = std::time::Instant::now();
    let pcm = npno::codec::decode(stroke, library.channels())?;
    let peak = pcm
        .lanes
        .iter()
        .flatten()
        .map(|&s| i32::from(s).abs())
        .max()
        .unwrap_or(0);
    println!(
        "DECODE_C4_ROOT={} ATTACK_LAYER={} FRAMES={} SECONDS={:.3} PEAK={} CLIPPED={} OVERLAP_CHECKED={} DECODE_MS={:.2}",
        root,
        stroke.layer(),
        pcm.frames(),
        pcm.seconds(),
        peak,
        pcm.clipped,
        pcm.overlap_checked,
        start.elapsed().as_secs_f64() * 1000.0
    );
    if pcm.clipped != 0 {
        return Err("The decoder clipped output: fidelity unverified".into());
    }
    print_peak_memory();
    Ok(())
}

fn select_stroke<'a>(
    library: &'a npno::Library<'a>,
    key: u8,
    layer: u8,
    bank: Bank,
) -> Result<&'a npno::Stroke<'a>, DynError> {
    let root = library.key_root(key)?.ok_or("MIDI key is not covered")?;
    let candidates: Vec<_> = library
        .strokes()
        .iter()
        .filter(|s| s.root == root && s.bank() == Some(bank))
        .collect();
    if candidates.is_empty() {
        return Err(format!("No {bank} stroke at root {root}").into());
    }
    // Explicit selection avoids inventing a Nord velocity curve. These 6.1/6.2
    // specimens have stored layers greater than 127; older format notes describe
    // a much smaller range, so an exact hardware curve must be verified first.
    candidates
        .into_iter()
        .find(|s| s.layer() == layer)
        .ok_or_else(|| format!("No stored {bank} layer {layer} at root {root}").into())
}

fn wav(path: &Path, lanes: &[Vec<i16>], limit_frames: usize) -> Result<(), DynError> {
    let channels = u16::try_from(lanes.len())?;
    let frames = limit_frames.min(lanes.first().map_or(0, Vec::len));
    let count = u32::try_from(frames * channels as usize * 2)?;
    let mut out = BufWriter::new(File::create(path)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + count).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16u32.to_le_bytes())?;
    out.write_all(&1u16.to_le_bytes())?; // PCM
    out.write_all(&channels.to_le_bytes())?;
    out.write_all(&npno::codec::RATE.to_le_bytes())?;
    out.write_all(&(npno::codec::RATE * u32::from(channels) * 2).to_le_bytes())?;
    out.write_all(&(channels * 2).to_le_bytes())?;
    out.write_all(&16u16.to_le_bytes())?;
    out.write_all(b"data")?;
    out.write_all(&count.to_le_bytes())?;
    for frame in 0..frames {
        for channel in lanes {
            out.write_all(&channel[frame].to_le_bytes())?;
        }
    }
    out.flush()?;
    Ok(())
}

fn preview(path: &str, key: u8, layer: u8, bank: Bank, target: &str) -> Result<(), DynError> {
    let source = File::open(path)?;
    // File-backed memory mapping: the compressed 200 MB library is NOT copied into
    // a Vec at start-up. Production code must guard against file replacement and
    // perform an integrity check at import time; Library::borrow does not check CRC.
    let mapped = unsafe { memmap2::MmapOptions::new().map(&source)? };
    let library = npno::Library::borrow(&mapped)?;
    let stroke = select_stroke(&library, key, layer, bank)?;
    let audio = npno::codec::decode(stroke, library.channels())?;
    if audio.clipped != 0 {
        return Err("Decoder output clipped: no preview written".into());
    }
    // At a non-root key this is still the original recorded root pitch. Resampling
    // and the Nord MIDI tuning/velocity/envelopes are future engine work.
    wav(
        Path::new(target),
        &audio.lanes,
        (npno::codec::RATE * 3) as usize,
    )?;
    println!(
        "PREVIEW={target} ROOT={} KEY={} LAYER={} BANK={} CHANNELS={} RATE={} SAMPLES={} CLIPPED={} OVERLAP_CHECKED={} CHECKSUM=unchecked_mmap WARNING=raw_stroke_not_full_Nord_playback",
        stroke.root,
        key,
        stroke.layer(),
        bank,
        library.channels(),
        npno::codec::RATE,
        audio.frames(),
        audio.clipped,
        audio.overlap_checked
    );
    print_peak_memory();
    Ok(())
}

fn run() -> Result<(), DynError> {
    let args: Vec<_> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("inspect") if args.len() == 3 => inspect(&args[2]),
        Some("preview") if args.len() == 7 => {
            let key = args[3].parse::<u8>()?;
            let layer = args[4].parse::<u8>()?;
            let bank = match args[5].as_str() {
                "attack" => Bank::Attack,
                "resonance" => Bank::Resonance,
                "release" => Bank::Release,
                _ => return Err(usage()),
            };
            preview(&args[2], key, layer, bank, &args[6])
        }
        _ => Err(usage()),
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

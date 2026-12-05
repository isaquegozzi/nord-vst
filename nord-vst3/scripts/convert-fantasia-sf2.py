#!/usr/bin/env python3
"""Convert user-provided Fantasia Bells SoundFonts into the plugin's SFZ/WAV subset.

Uses only the Python standard library. SoundFont instrument regions, key/velocity
ranges, root pitch, attenuation and stereo panning are retained. No third-party
audio renderer or external SoundFont runtime is required.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import mmap
import struct
import wave
from pathlib import Path


def riff_chunks(data: mmap.mmap, first: int, end: int):
    at = first
    while at + 8 <= end:
        tag, size = struct.unpack_from("<4sI", data, at)
        start = at + 8
        stop = start + size
        if stop > end:
            raise ValueError(f"Truncated {tag!r} chunk at offset {at}")
        yield tag, start, stop
        at = stop + (size & 1)
    if at != end:
        raise ValueError(f"Misaligned SoundFont chunk at offset {at}")


def records(data: mmap.mmap, span: tuple[int, int], fmt: str):
    start, end = span
    size = struct.calcsize(fmt)
    if (end - start) % size:
        raise ValueError(f"Invalid SoundFont record size for {fmt}")
    return list(struct.iter_unpack(fmt, memoryview(data)[start:end]))


def name(raw: bytes):
    return raw.split(b"\x00", 1)[0].decode("latin-1").strip()


def get_chunk_map(mm: mmap.mmap):
    if mm[:4] != b"RIFF" or mm[8:12] != b"sfbk":
        raise ValueError("Input is not a SoundFont 2 RIFF/sfbk file")
    size = struct.unpack_from("<I", mm, 4)[0]
    if size + 8 != len(mm):
        raise ValueError("SoundFont RIFF length mismatch")
    result = {}
    for tag, start, stop in riff_chunks(mm, 12, len(mm)):
        if tag != b"LIST":
            continue
        result[mm[start : start + 4]] = {
            key: (first, last)
            for key, first, last in riff_chunks(mm, start + 4, stop)
        }
    if not all(section in result for section in (b"INFO", b"sdta", b"pdta")):
        raise ValueError("Missing SoundFont 2 sections")
    return result


def generators(raw, bags, first_bag, last_bag):
    result = []
    for bag_idx in range(first_bag, last_bag):
        first, _ = bags[bag_idx]
        last, _ = bags[bag_idx + 1]
        result.append(dict(raw[first:last]))
    return result


def intersect_range(*bounds):
    low = max(pair[0] for pair in bounds)
    high = min(pair[1] for pair in bounds)
    return low, high


def unpack_range(value: int | None):
    return (0, 127) if value is None else (value & 255, value >> 8)


def signed(value: int | None, default: int = 0):
    if value is None:
        return default
    return value - 65536 if value >= 32768 else value


def synth_regions(mm: mmap.mmap, chunks):
    pd = chunks[b"pdta"]
    phdr = records(mm, pd[b"phdr"], "<20sHHHIII")
    pbag = records(mm, pd[b"pbag"], "<HH")
    pgen = records(mm, pd[b"pgen"], "<HH")
    inst = records(mm, pd[b"inst"], "<20sH")
    ibag = records(mm, pd[b"ibag"], "<HH")
    igen = records(mm, pd[b"igen"], "<HH")
    shdr = records(mm, pd[b"shdr"], "<20sIIIIIBbHH")
    if len(phdr) < 2 or len(inst) < 2 or len(shdr) < 2:
        raise ValueError("SoundFont has no instruments")

    # These two supplied files contain one playable preset each. Preserve every
    # instrument referenced by it; SF2 instruments can form layered sounds.
    preset = phdr[0]
    preset_zones = generators(pgen, pbag, preset[3], phdr[1][3])
    preset_global = {}
    regions = []
    for preset_zone in preset_zones:
        if 41 not in preset_zone:
            preset_global.update(preset_zone)
            continue
        instrument_id = preset_zone[41]
        if instrument_id >= len(inst) - 1:
            raise ValueError(f"Invalid instrument index {instrument_id}")
        zone_maps = generators(
            igen, ibag, inst[instrument_id][1], inst[instrument_id + 1][1]
        )
        instrument_global = {}
        for zone in zone_maps:
            if 53 not in zone:
                instrument_global.update(zone)
                continue
            sample_id = zone[53]
            if sample_id >= len(shdr) - 1:
                raise ValueError(f"Invalid sample index {sample_id}")
            sample = shdr[sample_id]
            key_range = intersect_range(
                unpack_range(preset_global.get(43)),
                unpack_range(preset_zone.get(43)),
                unpack_range(instrument_global.get(43)),
                unpack_range(zone.get(43)),
            )
            vel_range = intersect_range(
                unpack_range(preset_global.get(44)),
                unpack_range(preset_zone.get(44)),
                unpack_range(instrument_global.get(44)),
                unpack_range(zone.get(44)),
            )
            if key_range[0] > key_range[1] or vel_range[0] > vel_range[1]:
                continue
            combined = {**preset_global, **preset_zone, **instrument_global, **zone}
            pan = sum(
                signed(g.get(17))
                for g in (preset_global, preset_zone, instrument_global, zone)
            )
            attenuation = sum(
                signed(g.get(48))
                for g in (preset_global, preset_zone, instrument_global, zone)
            )
            tuning = sum(
                100 * signed(g.get(51)) + signed(g.get(52))
                for g in (preset_global, preset_zone, instrument_global, zone)
            ) + sample[7]
            root_key = combined.get(58, sample[6])
            if root_key > 127:
                raise ValueError(f"Invalid root key {root_key}")
            # SoundFont releaseVolEnv is in timecents.
            release_timecents = signed(combined.get(38), -12000)
            release_s = min(30.0, max(0.005, 2 ** (release_timecents / 1200)))
            sample_modes = combined.get(54, 0) & 3
            looped = sample_modes in (1, 3) and sample[3] + 16 < sample[4]
            # shdr: name, start, end, startLoop, endLoop, rate, pitch,
            # pitchCorrection, sampleLink, sampleType.
            if not (0 <= sample[1] < sample[2]):
                raise ValueError(f"Bad sample boundaries {sample_id}")
            if not (8000 <= sample[5] <= 384000):
                raise ValueError(f"Unsupported sample rate {sample[5]}")
            regions.append(
                {
                    "sample_id": sample_id,
                    "instrument": name(inst[instrument_id][0]),
                    "key": key_range,
                    "velocity": vel_range,
                    "root": root_key,
                    "pan": max(-100.0, min(100.0, pan / 5)),
                    "volume_db": max(-120.0, min(24.0, -attenuation / 10)),
                    "tune_cents": tuning,
                    "release_s": release_s,
                    "start": sample[1],
                    "end": sample[2],
                    "loop": (sample[3] - sample[1], sample[4] - sample[1])
                    if looped
                    else None,
                    "rate": sample[5],
                    "type": sample[9],
                }
            )
    return preset, regions


def source_metadata(mm: mmap.mmap, chunks):
    result = {}
    for key, (start, end) in chunks[b"INFO"].items():
        if key in (b"ifil", b"iver"):
            continue
        result[key.decode("ascii", "replace")] = name(mm[start:end])
    return result


def fmt_number(value: float):
    return f"{value:.6f}".rstrip("0").rstrip(".")


def convert(source: Path, dest: Path, title: str, sfz_name: str | None = None):
    with source.open("rb") as file, mmap.mmap(
        file.fileno(), 0, access=mmap.ACCESS_READ
    ) as mm:
        chunks = get_chunk_map(mm)
        if b"smpl" not in chunks[b"sdta"]:
            raise ValueError("Source SoundFont has no signed 16-bit PCM samples")
        pcm_start, pcm_end = chunks[b"sdta"][b"smpl"]
        preset, regions = synth_regions(mm, chunks)
        if not regions:
            raise ValueError("Preset has no playable sample regions")
        dest.mkdir(parents=True, exist_ok=True)
        sample_dir = dest / "samples" / title
        sample_dir.mkdir(parents=True, exist_ok=True)
        paths = {}
        for region in regions:
            sid = region["sample_id"]
            if sid in paths:
                continue
            first = pcm_start + region["start"] * 2
            last = pcm_start + region["end"] * 2
            if first < pcm_start or last > pcm_end:
                raise ValueError(f"PCM region {sid} exceeds sdta sample bytes")
            filename = f"{sid:03d}.wav"
            with wave.open(str(sample_dir / filename), "wb") as wav:
                wav.setnchannels(1)
                wav.setsampwidth(2)
                wav.setframerate(region["rate"])
                wav.writeframes(mm[first:last])
            paths[sid] = f"samples/{title}/{filename}"

        output_stem = sfz_name or f"Fantasia-Bells-{title}"
        out = dest / f"{output_stem}.sfz"
        lines = [
            f"// Converted from {source.name} (SoundFont 2)",
            f"// Original preset: {name(preset[0])}; bank {preset[2]}, program {preset[1]}",
            "// Conversion: keyboard/velocity ranges, pan, pitch and envelope preserved.",
            "// Original SoundFont loops remain only when sampleModes explicitly enables them.",
        ]
        for region in regions:
            attrs = {
                "sample": paths[region["sample_id"]],
                "lokey": region["key"][0],
                "hikey": region["key"][1],
                "lovel": region["velocity"][0],
                "hivel": region["velocity"][1],
                "pitch_keycenter": region["root"],
                "pan": fmt_number(region["pan"]),
                "volume": fmt_number(region["volume_db"]),
                "tune": region["tune_cents"],
                "ampeg_release": fmt_number(region["release_s"]),
            }
            if region["loop"] is not None:
                attrs["loop_mode"] = "loop_continuous"
                attrs["loop_start"] = region["loop"][0]
                attrs["loop_end"] = region["loop"][1]
            else:
                attrs["loop_mode"] = "no_loop"
            lines.append("<region> " + " ".join(f"{k}={v}" for k, v in attrs.items()))
        out.write_text("\n".join(lines) + "\n", encoding="utf-8")

        with source.open("rb") as source_stream:
            sha = hashlib.file_digest(source_stream, "sha256").hexdigest()
        report = {
            "source_file": source.name,
            "source_sha256": sha,
            "sf2_info": source_metadata(mm, chunks),
            "preset_name": name(preset[0]),
            "preset_program": preset[1],
            "preset_bank": preset[2],
            "output_sfz": out.name,
            "wav_files": len(paths),
            "regions": len(regions),
            "key_range": [
                min(z["key"][0] for z in regions),
                max(z["key"][1] for z in regions),
            ],
            "velocity_ranges": sorted({tuple(z["velocity"]) for z in regions}),
            "loops": sum(z["loop"] is not None for z in regions),
            "sample_types": sorted({z["type"] for z in regions}),
        }
        (dest / f"{output_stem}.json").write_text(
            json.dumps(report, indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--premium", type=Path)
    parser.add_argument("--classic", type=Path)
    parser.add_argument("--source", type=Path, help="Convert one user-owned SF2")
    parser.add_argument("--name", help="Output filename stem and sample folder")
    parser.add_argument("--outdir", type=Path, required=True)
    args = parser.parse_args()
    if args.source is not None:
        if not args.name or "/" in args.name or "\\" in args.name or args.name in (".", ".."):
            parser.error("--source requires a safe --name without path separators")
        print(json.dumps(convert(args.source, args.outdir, args.name, args.name), indent=2))
        return
    if not args.premium or not args.classic:
        parser.error("Provide --source/--name or both --premium and --classic")
    for title, source in (("Premium", args.premium), ("Classic", args.classic)):
        print(json.dumps(convert(source, args.outdir, title), indent=2))


if __name__ == "__main__":
    main()

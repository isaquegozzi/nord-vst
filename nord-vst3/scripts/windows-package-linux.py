#!/usr/bin/env python3
"""Private Windows x64 VST3/CLAP ZIP, gated on converted SF2 validation.

The PAD sample tree is a sibling of the plugins within the archive, not
embedded in either plugin. NPNO piano files and source SF2 are never bundled.
"""

import argparse
import hashlib
import re
from pathlib import Path
import shutil
import struct
import tempfile
import zipfile

PAD_FILES = (
    "Warm Pad 1_NLA1 CL 4.1.nsmp4",
    "Super M Pad_CL 4.1.nsmp4",
)
BELLS_FILES = (
    Path("bells-sf2/Fantasia-Bells-Premium.sfz"),
    Path("bells-sf2/Fantasia-Bells-Classic.sfz"),
)
EXTRA_SFZ_FILES = (
    Path("sf2-extra/Ambiance-1-Pad.sfz"),
    Path("sf2-extra/Nord-Black-Upright.sfz"),
    Path("sf2-extra/Hammond-Organ.sfz"),
)
SFZ_FILES = BELLS_FILES + EXTRA_SFZ_FILES
SAMPLE_EXTENSIONS = {".sfz", ".wav"}


def verify_windows_dll(path):
    with path.open("rb") as source:
        hdr = source.read(4096)
    if len(hdr) < 0x100 or hdr[:2] != b"MZ":
        raise ValueError(f"Missing real Windows PE header in {path}")
    offset = struct.unpack_from("<I", hdr, 0x3C)[0]
    if offset + 6 > len(hdr) or hdr[offset : offset + 4] != b"PE\0\0":
        raise ValueError(f"Bad Windows PE header in {path}")
    if struct.unpack_from("<H", hdr, offset + 4)[0] != 0x8664:
        raise ValueError(f"Not a Windows x64 AMD64 binary: {path}")


def copy_pads(source, destination):
    # Source layout is research/pad-samples/nord-user, bells-sf2 and sf2-extra.
    # The target layout is flattened to the exact NORD_PAD_DIR file names.
    pads = source / "nord-user"
    needed = [pads / file for file in PAD_FILES] + [source / file for file in SFZ_FILES]
    for file in needed:
        if not file.is_file():
            raise FileNotFoundError(f"Required PAD sample missing: {file}")
    destination.mkdir(parents=True, exist_ok=True)
    for file in PAD_FILES:
        shutil.copy2(pads / file, destination / file)

    for subfolder in ("bells-sf2", "sf2-extra"):
        sample_root = source / subfolder
        for entry in sample_root.rglob("*"):
            if entry.is_symlink():
                raise ValueError(f"Symlink not allowed in portable samples: {entry}")
            if not entry.is_file() or entry.suffix.casefold() not in SAMPLE_EXTENSIONS:
                continue
            output = destination / subfolder / entry.relative_to(sample_root)
            output.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(entry, output)

    # Guard against incomplete conversion and absolute/traversal sample refs.
    # A self-contained SFZ tree is required for the USB test on another PC.
    for relative_sfz in SFZ_FILES:
        sfz = destination / relative_sfz
        content = sfz.read_text(encoding="utf-8-sig")
        references = re.findall(r"(?:^|\s)sample=([^\s]+)",
                                "\n".join(line.split("//", 1)[0] for line in content.splitlines()))
        if not references:
            raise ValueError(f"No samples referenced by converted SFZ: {relative_sfz}")
        for reference in set(references):
            normalized = reference.replace("\\", "/")
            path = Path(normalized)
            if path.is_absolute() or ":" in normalized or ".." in path.parts:
                raise ValueError(f"Unsafe SFZ sample reference in {relative_sfz}: {reference}")
            wav = sfz.parent / path
            if wav.suffix.casefold() != ".wav" or not wav.is_file():
                raise FileNotFoundError(f"Missing converted WAV for {relative_sfz}: {reference}")


def main():
    project = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dll", type=Path, default=(
        project / "target/windows-msvc/x86_64-pc-windows-msvc/release/nord_vst3.dll"))
    parser.add_argument("--pad-root", type=Path, required=True,
                        help="research/pad-samples containing nord-user, bells-sf2 and sf2-extra")
    parser.add_argument("--output-dir", type=Path, default=project / "dist/windows-x64")
    parser.add_argument("--confirmed-sf2-tested", action="store_true",
                        help="Prime confirms Fantasia and 3 additional SF2 conversions and integration tests")
    args = parser.parse_args()
    if not args.confirmed_sf2_tested:
        parser.error("Package blocked until all five converted SF2 banks are integrated and tested")

    binary = args.dll.resolve(strict=True)
    pads = args.pad_root.resolve(strict=True)
    if not pads.is_dir():
        parser.error(f"PAD root is not a directory: {pads}")
    verify_windows_dll(binary)
    args.output_dir.mkdir(parents=True, exist_ok=True)
    archive = args.output_dir / "Nord-Windows-x64-Fantasia.zip"

    with tempfile.TemporaryDirectory(prefix="nord-win-", dir=args.output_dir) as temp:
        stage = Path(temp)
        plugin = stage / "Nord.vst3/Contents/x86_64-win/Nord.vst3"
        plugin.parent.mkdir(parents=True)
        shutil.copy2(binary, plugin)
        shutil.copy2(binary, stage / "Nord.clap")
        copy_pads(pads, stage / "Samples/PAD")

        # Portable launch and privacy-preserving REAPER crash diagnostics.
        for name in (
            "Abrir-REAPER-Nord.cmd",
            "Abrir-REAPER-Nord.ps1",
            "ABRIR-REAPER-NORD-MODO-SEGURO.cmd",
            "Diagnosticar-Nord.cmd",
            "Diagnosticar-Nord.ps1",
            "DIAGNOSTICO-WINDOWS.md",
            "LEIA-ME-PENDRIVE.txt",
        ):
            shutil.copy2(project / "scripts" / name, stage / name)

        instructions = (
            "NORD — VST3 + CLAP PARA WINDOWS 10/11 x64\n\n"
            "1. Extraia o ZIP. Copie Nord.vst3 inteiro para:\n"
            "   C:\\Program Files\\Common Files\\VST3\\Nord.vst3\n"
            "2. Opcional: copie Nord.clap para C:\\Program Files\\Common Files\\CLAP\\\n"
            "3. Copie a pasta Samples\\PAD para %APPDATA%\\Nord\\Pads\n"
            "   (mantenha os nomes de arquivos e as subpastas).\n"
            "4. No PowerShell configure os PADs:\n"
            "   $pads = Join-Path $env:APPDATA 'Nord\\Pads'\n"
            "   [Environment]::SetEnvironmentVariable('NORD_PAD_DIR', $pads, 'User')\n"
            "5. Coloque seus pianos .npno separadamente em %APPDATA%\\Nord\\NPNO\n"
            "   [Environment]::SetEnvironmentVariable('NORD_NPNO_DIR', (Join-Path $env:APPDATA 'Nord\\NPNO'), 'User')\n"
            "6. Feche o REAPER completamente, abra-o novamente (64 bits) e rode Re-scan.\n"
            "7. Ative PAD, teste Fantasia Premium/Classic, Ambiance 1, Black Upright e Hammond.\n"
            "8. Em PCs com pouca RAM, use ABRIR-REAPER-NORD-MODO-SEGURO.cmd.\n"
            "9. Se falhar, execute Diagnosticar-Nord.cmd e envie o TXT resultante.\n\n"
            "Os inicializadores portáteis exigem seus NPNO em Samples\\NPNO.\n"
            "O ZIP e seus PADs destinam-se a teste privado. Não contém NPNO nem SF2 original.\n"
            "Veja WINDOWS.md para detalhes de caminhos e uso.\n"
        )
        (stage / "INSTALAR-NO-WINDOWS.txt").write_text(instructions, encoding="utf-8")
        shutil.copy2(project / "WINDOWS.md", stage / "WINDOWS.md")

        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED,
                             compresslevel=6, allowZip64=True) as zf:
            for entry in sorted(stage.rglob("*")):
                if entry.is_file():
                    zf.write(entry, entry.relative_to(stage).as_posix())

    with zipfile.ZipFile(archive) as zf:
        broken = zf.testzip()
        if broken:
            raise ValueError(f"Corrupt ZIP entry: {broken}")
        names = set(zf.namelist())
        mandatory = {
            "Nord.vst3/Contents/x86_64-win/Nord.vst3", "Nord.clap",
            "INSTALAR-NO-WINDOWS.txt", "WINDOWS.md",
        }
        mandatory.update(f"Samples/PAD/{bell.as_posix()}" for bell in SFZ_FILES)
        mandatory.update(f"Samples/PAD/{pad}" for pad in PAD_FILES)
        mandatory.update(("ABRIR-REAPER-NORD-MODO-SEGURO.cmd", "Diagnosticar-Nord.ps1", "Diagnosticar-Nord.cmd"))
        if not mandatory.issubset(names):
            raise ValueError(f"ZIP is incomplete: {sorted(mandatory - names)}")
        if any(name.casefold().endswith((".npno", ".sf2", ".so")) for name in names):
            raise ValueError("ZIP accidentally contains a restricted or Linux sample/module")

    hasher = hashlib.sha256()
    with archive.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            hasher.update(block)
    digest = hasher.hexdigest()
    checksum = archive.with_suffix(archive.suffix + ".sha256")
    checksum.write_text(f"{digest}  {archive.name}\n", encoding="ascii")
    print(f"Windows portable package: {archive}")
    print(f"SHA-256: {digest}")
    print(f"Files in ZIP: {len(names)}; ZIP bytes: {archive.stat().st_size:,}")


if __name__ == "__main__":
    main()

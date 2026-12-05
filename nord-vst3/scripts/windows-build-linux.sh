#!/usr/bin/env bash
# Compile a real Windows x64 DLL on Linux; do not package until SF2 tests pass.
set -euo pipefail

project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
target_triple=x86_64-pc-windows-msvc
target_dir="$project_root/target/windows-msvc"

# Pentium Dual-Core CPUs in the Toshiba lack modern AVX/SSE4 extensions.
# A native-tuned build on a newer development machine may SIGILL on startup.
for flags in "${RUSTFLAGS-}" "${CARGO_ENCODED_RUSTFLAGS-}"; do
    if [[ "$flags" == *'target-cpu='* && "$flags" != *'target-cpu=x86-64'* ]] || \
       [[ "$flags" == *'+avx'* || "$flags" == *'+sse4'* || \
          "$flags" == *'+fma'* || "$flags" == *'+bmi'* ]]; then
        echo 'Unsafe CPU tuning in RUSTFLAGS/CARGO_ENCODED_RUSTFLAGS for the old Toshiba. Use generic x86-64/SSE2.' >&2
        exit 1
    fi
done

# The user's mise may shadow the installed rustup toolchain.
rust_bin="${RUST_BIN_DIR:-$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin}"
[[ ! -d "$rust_bin" ]] || export PATH="$rust_bin:$PATH"
if [[ -x "$project_root/target/windows-tools/bin/cargo-xwin" ]]; then
    export PATH="$project_root/target/windows-tools/bin:$PATH"
fi

command -v cargo-xwin >/dev/null || {
    echo 'Install cargo-xwin: cargo install --locked cargo-xwin' >&2
    exit 1
}
rustup_cmd="${RUSTUP_BIN:-$HOME/.cargo/bin/rustup}"
if ! "$rustup_cmd" target list --installed | grep -Fxq "$target_triple"; then
    echo "Install Windows target: rustup target add $target_triple" >&2
    exit 1
fi

cd "$project_root"
cargo xwin build --locked --release --lib -p nord-vst3 \
    --target "$target_triple" --target-dir "$target_dir" "$@"

binary="$target_dir/$target_triple/release/nord_vst3.dll"
python3 - "$binary" <<'PY'
from pathlib import Path
import struct
import sys

path = Path(sys.argv[1])
if not path.is_file():
    raise SystemExit(f"Missing Windows DLL: {path}")
header = path.read_bytes()[:4096]
if len(header) < 0x100 or header[:2] != b"MZ":
    raise SystemExit(f"Not a Windows PE binary: {path}")
offset = struct.unpack_from("<I", header, 0x3C)[0]
if offset + 6 > len(header) or header[offset:offset+4] != b"PE\0\0":
    raise SystemExit(f"Invalid PE header: {path}")
machine = struct.unpack_from("<H", header, offset + 4)[0]
if machine != 0x8664:
    raise SystemExit(f"Wrong Windows CPU type: 0x{machine:04x}")
print(f"Verified Windows x64 PE: {path} ({path.stat().st_size:,} bytes)")
PY

if command -v llvm-readobj >/dev/null; then
    exports="$(llvm-readobj --coff-exports "$binary")"
    grep -Fq 'Name: GetPluginFactory' <<< "$exports" || {
        echo 'Missing VST3 export GetPluginFactory' >&2; exit 1;
    }
    grep -Fq 'Name: clap_entry' <<< "$exports" || {
        echo 'Missing CLAP export clap_entry' >&2; exit 1;
    }
    echo 'Verified GetPluginFactory (VST3) and clap_entry (CLAP) exports.'
fi

echo 'No distribution ZIP created; await integration tests for all five SF2 banks.'

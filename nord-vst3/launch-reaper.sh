#!/usr/bin/env bash
# Local opt-in test launcher: does not install, update, or modify REAPER.
set -euo pipefail

usage() {
    cat >&2 <<'EOF'
Uso: ./launch-reaper.sh <astoria|felt|royal|soft|black|italian|ep8|nefertiti|dx7|fulltines> [argumentos opcionais do REAPER]

Bibliotecas presentes neste computador:
  astoria  Astoria Grand XL 6.1.npno
  felt     Felt Upright XL 6.2.npno
  royal    Royal Grand 3D XL 6.1.npno
  soft     Soft Grand XL 6.2.npno
  black    Black Upright Lrg 6.1.npno
  italian  Italian Grand XL 6.1.npno
  ep8      EP8 Nefertiti XL 6.2.npno      (também: nefertiti)
  dx7      DX7 FullTines Lrg 6.0.npno     (também: fulltines)
EOF
}

if (( $# < 1 )); then
    usage
    exit 2
fi

selection="$1"
shift
case "$selection" in
    astoria) piano_file='Astoria Grand XL 6.1.npno' ;;
    felt)    piano_file='Felt Upright XL 6.2.npno' ;;
    royal)   piano_file='Royal Grand 3D XL 6.1.npno' ;;
    soft)    piano_file='Soft Grand XL 6.2.npno' ;;
    black)   piano_file='Black Upright Lrg 6.1.npno' ;;
    italian) piano_file='Italian Grand XL 6.1.npno' ;;
    ep8|nefertiti) piano_file='EP8 Nefertiti XL 6.2.npno' ;;
    dx7|fulltines) piano_file='DX7 FullTines Lrg 6.0.npno' ;;
    *) usage; exit 2 ;;
esac

project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
selected_path="$project_root/$piano_file"
if [[ ! -r "$selected_path" ]]; then
    printf 'Piano inacessível: %s\n' "$selected_path" >&2
    exit 1
fi

# Opening a second process (or forwarding a command to an existing instance)
# could reuse a piano decoded with a different path. Require a clean launch.
if pgrep -u "$(id -u)" -x reaper >/dev/null 2>&1; then
    printf 'REAPER já está aberto. Para trocar de piano, use o seletor do plugin no REAPER.\n' >&2
    exit 2
fi

if [[ -n "${REAPER_EXECUTABLE:-}" ]]; then
    reaper_bin="$REAPER_EXECUTABLE"
elif command -v reaper >/dev/null 2>&1; then
    reaper_bin="$(command -v reaper)"
elif [[ -x "$HOME/.local/bin/reaper" ]]; then
    reaper_bin="$HOME/.local/bin/reaper"
else
    printf 'REAPER não encontrado. Defina REAPER_EXECUTABLE=/caminho/para/reaper.\n' >&2
    exit 1
fi

export NORD_NPNO_PATH="$selected_path"
printf 'Abrindo REAPER com NORD_NPNO_PATH=%s\n' "$NORD_NPNO_PATH"
exec "$reaper_bin" "$@"

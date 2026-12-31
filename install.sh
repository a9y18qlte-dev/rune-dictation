#!/bin/sh
# Lanzador opcional: todo el trabajo lo hace el propio rune-dictation.
# Uso:
#   curl -fsSL https://raw.githubusercontent.com/a9y18qlte-dev/rune-dictation/main/install.sh | sh
#   sh install.sh uninstall
set -eu

REPO="https://raw.githubusercontent.com/a9y18qlte-dev/rune-dictation/main"
BIN="${RUNE_DICTATION_BIN_DIR:-$HOME/.local/bin}/rune-dictation"
TMP="$(mktemp /tmp/opencode/rune-dictation.XXXXXX)"
trap 'rm -f "$TMP"' EXIT

case "${1:-}" in
  uninstall)
    if [ -x "$BIN" ]; then
      python3 "$BIN" --uninstall ${2:-}
    else
      echo "rune-dictation no está instalado"
    fi
    exit 0
    ;;
  '' | install) ;;
  *) echo "Uso: $0 [install|uninstall]" >&2; exit 2 ;;
esac

command -v python3 >/dev/null || { echo "Falta python3" >&2; exit 1; }
curl -fsSL "$REPO/rune-dictation" -o "$TMP"
python3 -m py_compile "$TMP"
python3 "$TMP" --install

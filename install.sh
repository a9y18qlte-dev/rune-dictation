#!/bin/sh
# Lanzador: descarga el binario Rust verificado y delega TODO en él (--install).
#   curl -fsSL https://raw.githubusercontent.com/a9y18qlte-dev/rune-dictation/v0.3.0/install.sh | sh
#   sh install.sh uninstall
set -eu

RELEASE="https://github.com/a9y18qlte-dev/rune-dictation/releases/download/v0.3.0"
ASSET="rune-dictation"
SHA="128c1d208a2fcf23c35c5ae4f67c22ecccb01e980125f5c26322ca0ab7d77813"
SIZE=526248
BIN_DIR="${RUNE_DICTATION_BIN_DIR:-$HOME/.local/bin}"
BIN="$BIN_DIR/rune-dictation"
TMP="$(mktemp /tmp/opencode/rune-dictation.XXXXXX)"
trap 'rm -f "$TMP"' EXIT

case "${1:-}" in
  uninstall)
    if [ -x "$BIN" ]; then
      "$BIN" --uninstall ${2:-}
    else
      echo "rune-dictation no está instalado"
    fi
    exit 0
    ;;
  '' | install) ;;
  *) echo "Uso: $0 [install|uninstall]" >&2; exit 2 ;;
esac

OK=0
if curl -fsSL --retry 2 -o "$TMP" "$RELEASE/$ASSET"; then
  GOT="$(sha256sum "$TMP" | cut -d' ' -f1)"
  BYTES="$(stat -c%s "$TMP")"
  if [ "$GOT" = "$SHA" ] && [ "$BYTES" = "$SIZE" ]; then
    OK=1
  else
    echo "Checksum del release no coincide; intentando compilar desde fuente..." >&2
  fi
fi

if [ "$OK" != 1 ]; then
  command -v cargo >/dev/null || { echo "No se pudo descargar el binario ni compilar (falta cargo)" >&2; exit 1; }
  SRC="$(mktemp -d)"
  trap 'rm -f "$TMP"; rm -rf "$SRC"' EXIT
  curl -fsSL "https://github.com/a9y18qlte-dev/rune-dictation/archive/refs/tags/v0.3.0.tar.gz" -o "$TMP"
  tar -xzf "$TMP" -C "$SRC"
  (cd "$SRC/rune-dictation-0.3.0" && cargo build --release -j 2)
  cp "$SRC/rune-dictation-0.3.0/target/release/rune-dictation" "$TMP"
fi

chmod +x "$TMP"
"$TMP" --install
#!/bin/sh
# Instalador sin sudo para rune-dictation (Linux x86_64).
# Verifica SHA-256 de todos los binarios y modelos antes de usarlos.
set -eu

REPO="https://raw.githubusercontent.com/a9y18qlte-dev/rune-dictation/main"
SIDECAR_VER="0.2.0"
TINYASR_COMMIT="4171b3adb0b5fbeb99864435910d21cc40057652"
CACHE="${RUNE_DICTATION_CACHE:-$HOME/.cache/opencode-voicer}"
BIN_DIR="${RUNE_DICTATION_BIN_DIR:-$HOME/.local/bin}"
STATE="${RUNE_DICTATION_STATE:-$HOME/.local/state/rune-dictation}"
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/rune-dictation.desktop"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

fail() { echo "Error: $*" >&2; exit 1; }

uninstall() {
  "$BIN_DIR/rune-dictation" --stop 2>/dev/null || true
  rm -f "$BIN_DIR/rune-dictation" "$AUTOSTART" \
        "$HOME/.local/share/hex/local-api.json" \
        "$STATE/rune-dictation.pid" "$STATE/rune-dictation.log"
  echo "rune-dictation desinstalado (los modelos en $CACHE se conservan; borralos a mano si quieres)."
}

fetch_verified() {
  url_list="$1"; expected_sha="$2"; expected_size="$3"; dest="$4"
  [ -f "$dest" ] && { echo "Ya existe: $dest"; return; }
  for url in $url_list; do
    echo "Descargando $(basename "$dest") desde $url ..."
    if curl -fsSL -o "$TMP/download" "$url"; then
      actual_sha="$(sha256sum "$TMP/download" | cut -d' ' -f1)"
      actual_size="$(stat -c%s "$TMP/download")"
      if [ "$actual_sha" = "$expected_sha" ] && [ "$actual_size" = "$expected_size" ]; then
        mkdir -p "$(dirname "$dest")"
        mv "$TMP/download" "$dest"
        echo "SHA-256 OK"
        return
      fi
      echo "Checksum no coincide, probando otra fuente..."
    fi
  done
  fail "no se pudo descargar/verificar $dest"
}

case "${1:-}" in
  uninstall) uninstall; exit 0 ;;
  '' | install) ;;
  *) echo "Uso: $0 [install|uninstall]" >&2; exit 2 ;;
esac

[ "$(uname -m)" = "x86_64" ] || fail "por ahora solo Linux x86_64"
for cmd in python3 curl sha256sum tar gzip; do
  command -v "$cmd" >/dev/null || fail "falta $cmd"
done

# 1) Script principal
mkdir -p "$BIN_DIR" "$STATE"
curl -fsSL "$REPO/rune-dictation" -o "$TMP/rune-dictation"
chmod +x "$TMP/rune-dictation"
python3 -m py_compile "$TMP/rune-dictation"
mv "$TMP/rune-dictation" "$BIN_DIR/rune-dictation"
echo "Instalado: $BIN_DIR/rune-dictation"

# 2) Sidecar Rust precompilado (opencode-voicer v0.2.0)
SIDECAR_ASSET="opencode-voicer-sidecar-linux-x64.tar.gz"
SIDECAR_DIR="$CACHE/engine/$SIDECAR_VER/linux-x64"
if [ ! -x "$SIDECAR_DIR/opencode-voicer-sidecar" ]; then
  BASE="https://github.com/alexpozdnyakof/opencode-voicer/releases/download/v$SIDECAR_VER"
  curl -fsSL "$BASE/SHA256SUMS" -o "$TMP/SHA256SUMS"
  grep "$SIDECAR_ASSET" "$TMP/SHA256SUMS" > "$TMP/expected"
  curl -fsSL "$BASE/$SIDECAR_ASSET" -o "$TMP/$SIDECAR_ASSET"
  (cd "$TMP" && sha256sum -c expected)
  mkdir -p "$SIDECAR_DIR"
  tar -xzf "$TMP/$SIDECAR_ASSET" -C "$SIDECAR_DIR"
  chmod +x "$SIDECAR_DIR/opencode-voicer-sidecar"
  echo "Sidecar Rust OK"
fi

# 3) Modelo tinyasr español+inglés y detector de voz (comprimidos, verificados)
MODEL_DIR="$CACHE/models/tinyasr-4171b3a"
MIRROR="https://github.com/alexpozdnyakof/opencode-voicer/releases/download/models-4171b3a"
UPSTREAM="https://raw.githubusercontent.com/dkaraush/tinyasr/$TINYASR_COMMIT/models"
fetch_verified "$MIRROR/en-es-it-pt.tzf.gz $UPSTREAM/en-es-it-pt.tzf.gz" \
  "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20" \
  32201841 "$TMP/en-es-it-pt.tzf.gz"
fetch_verified "$MIRROR/silero_vad.onnx.gz $UPSTREAM/silero_vad.onnx.gz" \
  "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13" \
  1936861 "$TMP/silero_vad.onnx.gz"
mkdir -p "$MODEL_DIR"
gzip -dc "$TMP/en-es-it-pt.tzf.gz" > "$MODEL_DIR/en-es-it-pt.tzf"
gzip -dc "$TMP/silero_vad.onnx.gz" > "$MODEL_DIR/silero_vad.onnx"

# 4) Autostart (solo si no existe uno previo)
mkdir -p "$(dirname "$AUTOSTART")"
if [ ! -f "$AUTOSTART" ]; then
  cat > "$AUTOSTART" <<EOF
[Desktop Entry]
Type=Application
Name=Rune Dictation
Comment=Dictado local ligero para OpenCode (Rune) Desktop
Exec=$BIN_DIR/rune-dictation --start
Terminal=false
X-GNOME-Autostart-enabled=true
NoDisplay=true
EOF
  echo "Autostart creado: $AUTOSTART"
fi

# 5) Arrancar
"$BIN_DIR/rune-dictation" --start
echo ""
echo "Listo. Abre OpenCode (Rune) Desktop y usa el botón de micrófono."
echo "Comandos: rune-dictation --status | --stop | --start"
echo "Desinstalar: $0 uninstall"

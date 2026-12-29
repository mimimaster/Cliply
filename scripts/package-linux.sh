#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

ARCH_RAW="$(uname -m)"
case "$ARCH_RAW" in
  x86_64|amd64) ARCH="x86_64" ;;
  aarch64|arm64) ARCH="arm64" ;;
  *) ARCH="$ARCH_RAW" ;;
esac

echo "=== Building Cliply (Linux ${ARCH} release, bundled SQLite) ==="
cargo build --release --locked

BIN="$ROOT/target/release/cliply"
DIST="$ROOT/dist"
STAGE_NAME="Cliply-linux-${ARCH}"
STAGE="$DIST/$STAGE_NAME"
TARBALL="$DIST/${STAGE_NAME}.tar.gz"

rm -rf "$STAGE" "$TARBALL"
mkdir -p "$STAGE"

cp "$BIN" "$STAGE/cliply"
chmod +x "$STAGE/cliply"
cp "$ROOT/LICENSE" "$ROOT/README.md" "$ROOT/README.en.md" "$STAGE/"
if [[ -f "$ROOT/assets/icon.png" ]]; then
  cp "$ROOT/assets/icon.png" "$STAGE/cliply.png"
fi

cat > "$STAGE/cliply.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Cliply
GenericName=Clipboard Manager
Comment=Ultra-low-memory native clipboard manager
Exec=cliply
Icon=cliply
Terminal=false
Categories=Utility;
StartupWMClass=app.cliply.desktop
DESKTOP

cat > "$STAGE/install.sh" <<'INSTALL'
#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "$0")" && pwd)"
DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${DATA_HOME}/applications"
ICON_DIR="${DATA_HOME}/icons/hicolor/512x512/apps"

mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"
install -m 755 "$DIR/cliply" "$BIN_DIR/cliply"
if [[ -f "$DIR/cliply.png" ]]; then
  install -m 644 "$DIR/cliply.png" "$ICON_DIR/cliply.png"
fi
sed "s|^Exec=cliply$|Exec=${BIN_DIR}/cliply|" "$DIR/cliply.desktop" > "$APP_DIR/cliply.desktop"

echo "Installed Cliply to ${BIN_DIR}/cliply"
echo "Desktop entry: ${APP_DIR}/cliply.desktop"
if [[ ":${PATH}:" != *":${BIN_DIR}:"* ]]; then
  echo "Note: add ${BIN_DIR} to your PATH if you want to launch 'cliply' from a terminal."
fi
INSTALL
chmod +x "$STAGE/install.sh"

cat > "$STAGE/uninstall.sh" <<'UNINSTALL'
#!/usr/bin/env bash
set -euo pipefail

DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}"
CONFIG_HOME="${XDG_CONFIG_HOME:-${HOME}/.config}"
rm -f "${HOME}/.local/bin/cliply" \
      "${DATA_HOME}/applications/cliply.desktop" \
      "${DATA_HOME}/icons/hicolor/512x512/apps/cliply.png" \
      "${HOME}/.local/share/applications/cliply.desktop" \
      "${HOME}/.local/share/icons/hicolor/512x512/apps/cliply.png" \
      "${CONFIG_HOME}/autostart/cliply.desktop" \
      "${HOME}/.config/autostart/cliply.desktop"
echo "Uninstalled Cliply binary and desktop entry (data in ${DATA_HOME}/cliply kept)."
UNINSTALL
chmod +x "$STAGE/uninstall.sh"

tar -C "$DIST" -czf "$TARBALL" "$STAGE_NAME"
rm -rf "$STAGE"

echo "Packaged: $BIN"
echo "Packaged: $TARBALL"

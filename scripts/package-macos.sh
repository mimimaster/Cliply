#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

LOCAL_ONLY=0
SKIP_NOTARIZE=0
NOTARY_PROFILE="${NOTARY_PROFILE:-cliply-notary}"
TARGET=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --local)
      LOCAL_ONLY=1
      shift
      ;;
    --skip-notarize)
      SKIP_NOTARIZE=1
      shift
      ;;
    --notary-profile)
      NOTARY_PROFILE="${2:-}"
      if [[ -z "$NOTARY_PROFILE" ]]; then
        echo "Error: --notary-profile requires a keychain profile name" >&2
        exit 1
      fi
      shift 2
      ;;
    --target)
      TARGET="${2:-}"
      if [[ -z "$TARGET" ]]; then
        echo "Error: --target requires a Rust target triple" >&2
        exit 1
      fi
      shift 2
      ;;
    *)
      echo "Error: unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
if [[ -z "$VERSION" ]]; then
  echo "Error: failed to read package version from Cargo.toml" >&2
  exit 1
fi

if [[ ! -f "$ROOT/assets/icon.icns" ]]; then
  python3 - <<'PY'
import os, struct, subprocess, tempfile, zlib
from pathlib import Path

def write_png(path: Path, size: int):
    # Minimalist pure-line clipboard app icon (Inkstone Paper bg + Zhu line mark)
    bg = (0xF8, 0xF7, 0xF5, 255)
    fg = (0x1B, 0x1B, 0x19, 255)
    zhu = (0xB0, 0x3A, 0x24, 255)
    rows = []
    cx = size / 2.0
    cy = size / 2.0
    r_outer = size * 0.44
    stroke = max(2, int(size * 0.045))
    body_l = int(size * 0.28)
    body_r = int(size * 0.72)
    body_t = int(size * 0.24)
    body_b = int(size * 0.79)
    clip_l = int(size * 0.40)
    clip_r = int(size * 0.60)
    clip_t = int(size * 0.19)
    clip_b = int(size * 0.29)
    for y in range(size):
        row = bytearray([0])
        for x in range(size):
            # Rounded squircle clip
            dx = max(abs(x - cx) - r_outer * 0.55, 0.0)
            dy = max(abs(y - cy) - r_outer * 0.55, 0.0)
            dist = (dx * dx + dy * dy) ** 0.5
            if dist > r_outer * 0.45:
                row.extend((0, 0, 0, 0))
                continue
            col = bg
            in_body = body_l <= x <= body_r and body_t <= y <= body_b
            on_body_edge = in_body and (
                x < body_l + stroke or x > body_r - stroke or y < body_t + stroke or y > body_b - stroke
            )
            on_clip = clip_l <= x <= clip_r and clip_t <= y <= clip_b
            l1 = (body_l + int(size * 0.10)) <= x <= (body_r - int(size * 0.10)) and abs(y - int(size * 0.45)) <= stroke // 2
            l2 = (body_l + int(size * 0.10)) <= x <= (body_r - int(size * 0.18)) and abs(y - int(size * 0.58)) <= stroke // 2
            if on_clip:
                col = zhu
            elif on_body_edge or l1 or l2:
                col = fg
            row.extend(col)
        rows.append(bytes(row))

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    raw = b"".join(rows)
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b"")
    path.write_bytes(png)

root = Path(os.getcwd()) / "assets"
root.mkdir(parents=True, exist_ok=True)
write_png(root / "icon.png", 512)
with tempfile.TemporaryDirectory() as td:
    iconset = Path(td) / "Cliply.iconset"
    iconset.mkdir()
    for sz in (16, 32, 128, 256, 512):
        write_png(iconset / f"icon_{sz}x{sz}.png", sz)
        write_png(iconset / f"icon_{sz}x{sz}@2x.png", sz * 2)
    subprocess.run(["iconutil", "-c", "icns", str(iconset), "-o", str(root / "icon.icns")], check=True)
PY
fi

# Always invoke cargo build so Cargo's incremental check guarantees fresh sources are packaged.
if [[ -n "$TARGET" ]]; then
  cargo build --release --locked --target "$TARGET"
  BIN="$ROOT/target/$TARGET/release/cliply"
else
  cargo build --release --locked
  BIN="$ROOT/target/release/cliply"
fi
DIST="$ROOT/dist"
APP="$DIST/Cliply.app"
DMG="$DIST/Cliply.dmg"

rm -rf "$APP" "$DMG"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/cliply"
cp "$ROOT/assets/icon.icns" "$APP/Contents/Resources/icon.icns"

# STRICTLY NO NSScreenCaptureUsageDescription — Cliply requests zero screen recording access.
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>Cliply</string>
  <key>CFBundleExecutable</key>
  <string>cliply</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundleIdentifier</key>
  <string>app.cliply.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Cliply</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

SIGN_IDENTITY=""
if [[ "$LOCAL_ONLY" -eq 1 ]]; then
  codesign --force --deep --sign - "$APP"
else
  IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' | head -n 1 || true)"
  if [[ -n "$IDENTITY" ]]; then
    SIGN_IDENTITY="$IDENTITY"
    codesign --force --deep --options runtime --timestamp --sign "$IDENTITY" "$APP"
  else
    echo "Error: no 'Developer ID Application' signing identity found. Pass --local for ad-hoc local builds." >&2
    exit 1
  fi
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

if [[ -n "$SIGN_IDENTITY" && "$SKIP_NOTARIZE" -eq 0 ]]; then
  APP_ZIP="$STAGE/Cliply-app.zip"
  echo "Submitting $APP for notarization (profile: $NOTARY_PROFILE)..."
  ditto -c -k --keepParent "$APP" "$APP_ZIP"
  xcrun notarytool submit "$APP_ZIP" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$APP"
  rm -f "$APP_ZIP"
fi

cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Cliply" -srcfolder "$STAGE" -ov -format UDZO "$DMG" -quiet
if [[ -n "$SIGN_IDENTITY" ]]; then
  codesign --force --sign "$SIGN_IDENTITY" --timestamp "$DMG"
  if [[ "$SKIP_NOTARIZE" -eq 0 ]]; then
    echo "Submitting $DMG for notarization (profile: $NOTARY_PROFILE)..."
    xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$DMG"
    xcrun stapler validate "$APP"
    xcrun stapler validate "$DMG"
  fi
fi
echo "Packaged: $APP"
echo "Packaged: $DMG"

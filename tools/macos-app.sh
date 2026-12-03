#!/bin/bash
# Build Kolphin.app on macOS (needs: brew install gtk4 libadwaita adwaita-icon-theme librsvg, or the same built
# into ~/kolphin-deps with PKG_CONFIG_PATH pointing there).
# The app links Homebrew's GTK, so it runs on Macs that have those installed.
# Usage: tools/macos-app.sh [install]   ("install" copies it to /Applications)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin:$PATH"

cargo build --release
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=target/Kolphin.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/kolphin "$APP/Contents/MacOS/kolphin"

ICONSET=$(mktemp -d)/kolphin.iconset
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
    sips -z $s $s assets/icons/kolphin-256.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
    d=$((s * 2))
    sips -z $d $d assets/icons/kolphin-256.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/kolphin.icns"

# GTK built into ~/kolphin-deps (Macs Homebrew has no bottles for) keeps its schemas and data there.
DATA_DIRS=/opt/homebrew/share:/usr/local/share
if [ -d "$HOME/kolphin-deps/share" ]; then
    glib-compile-schemas "$HOME/kolphin-deps/share/glib-2.0/schemas" 2>/dev/null || true
    DATA_DIRS="$HOME/kolphin-deps/share:$DATA_DIRS"
fi

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Kolphin</string>
    <key>CFBundleDisplayName</key><string>Kolphin</string>
    <key>CFBundleIdentifier</key><string>io.github.datlt4.Kolphin</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleExecutable</key><string>kolphin</string>
    <key>CFBundleIconFile</key><string>kolphin</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>LSEnvironment</key>
    <dict><key>XDG_DATA_DIRS</key><string>$DATA_DIRS</string></dict>
</dict>
</plist>
EOF
codesign --force --deep -s - "$APP"
echo "built $APP ($VERSION)"

if [ "${1:-}" = install ]; then
    rm -rf /Applications/Kolphin.app
    cp -R "$APP" /Applications/
    echo "installed /Applications/Kolphin.app"
fi

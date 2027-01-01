#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Expected absolute path to a local sample}"
test -f "$src"
cargo build --release --locked
mkdir -p .local
app="Rust Video Engine.app"
mkdir -p "$app/Contents/"{MacOS,Resources}
cp target/release/rust-video-engine "$app/Contents/MacOS/RustVideoEngine"
cp "$src" "$app/Contents/Resources/sample.mp4"
sidecar="$app/Contents/Resources/sample.mp4.proxy.mp4"
if [ -f "$sidecar" ]; then mv "$sidecar" "$(mktemp .local/previous-proxy.XXXXXX)"; fi
scripts/proxy.sh "$app/Contents/Resources/sample.mp4"
edit="$app/Contents/Resources/sample.mp4.rve"
if [ -d "$edit" ]; then mv "$edit" "$(mktemp -d .local/previous-edit.XXXXXX)/"; fi
if [ -d "$src.rve" ]; then
  mkdir "$edit"
  cp "$src.rve/edit.mp4" "$src.rve/manifest" "$edit/"
fi
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.rust-video-engine.preview</string>
<key>CFBundleName</key><string>Rust Video Engine</string>
<key>CFBundleExecutable</key><string>RustVideoEngine</string>
<key>CFBundleVersion</key><string>1</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"

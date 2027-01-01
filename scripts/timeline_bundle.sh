#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Expected absolute path to a local sample}"
out="${2:-.local/p5-demo}"
test -f "$src"
cargo build --release --locked
mkdir -p .local
mkdir "$out"
bin=target/release/rust-video-engine
cp "$src" "$out/sample.mp4"
scripts/proxy.sh "$out/sample.mp4"
for n in 2 4 8; do
    "$bin" timeline demo "$out/grid-$n.rvt" "$out/sample.mp4" "$n" grid
done
cp "$out/grid-8.rvt" "$out/demo.rvt"
"$bin" timeline poster "$out/demo.rvt" 0 "$out/preview.png"
app="$out/Rust Timeline.app"
mkdir -p "$app/Contents/MacOS"
cp "$bin" "$app/Contents/MacOS/RustTimeline"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.rust-video-engine.timeline</string>
<key>CFBundleName</key><string>Rust Timeline</string>
<key>CFBundleExecutable</key><string>RustTimeline</string>
<key>CFBundleVersion</key><string>1</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"

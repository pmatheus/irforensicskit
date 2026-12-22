#!/usr/bin/env bash
# Wrap the macOS window binary in an application bundle.
#
#   scripts/macos-app.sh <irkit-gui binary> <folder>   -> <folder>/irkit.app
#
# The bundle gives the window its icon in the Dock and Finder and a name
# ("irkit") that Full Disk Access can be granted to. It looks for
# `artifacts/` and `tools/` beside the folder it is in, like the other
# binaries of the stick. Signed ad hoc: it is not notarized.
set -euo pipefail

bin="$1"
dest="$2"
root="$(cd "$(dirname "$0")/.." && pwd)"
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
app="$dest/irkit.app"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/irkit-gui"
chmod 755 "$app/Contents/MacOS/irkit-gui"
cp "$root/assets/icon/irkit.icns" "$app/Contents/Resources/irkit.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>irkit</string>
  <key>CFBundleDisplayName</key><string>irkit</string>
  <key>CFBundleIdentifier</key><string>io.github.pmatheus.irkit</string>
  <key>CFBundleExecutable</key><string>irkit-gui</string>
  <key>CFBundleIconFile</key><string>irkit</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>Apache-2.0</string>
</dict>
</plist>
PLIST
codesign --force --sign - "$app" >/dev/null 2>&1
codesign --verify --strict "$app"
echo "$app"

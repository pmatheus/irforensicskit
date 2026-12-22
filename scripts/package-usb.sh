#!/usr/bin/env bash
# Build every binary and assemble the USB stick folder and zip, on a Mac.
#
#   scripts/package-usb.sh            -> dist/irkit-usb/ and dist/irkit-<version>-usb.zip
#
# Needs: rustup (stable + nightly with rust-src), cargo-zigbuild and zig, the
# targets below (`rustup target add ...`), and for the Linux GUI an x86_64
# Linux host reachable over SSH with zig, cargo-zigbuild and fontconfig
# headers (Slint's font engine links libfontconfig, which a Mac cannot provide).
#
# Env:
#   LINUX_GUI_HOST=lab-ts   SSH host that builds linux/irkit-gui; "none" skips it
#   LINUX_GUI_DIR=...       work folder on that host (default ~/rbuild/irkit-package)
#   SKIP_BUILD=1            reuse binaries already in target/
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
out="$root/dist/irkit-usb"
zip="$root/dist/irkit-$version-usb.zip"
host="${LINUX_GUI_HOST:-lab-ts}"
rdir="${LINUX_GUI_DIR:-rbuild/irkit-package}"
T="$root/target"

step() { printf '\n== %s\n' "$*"; }

if [ "${SKIP_BUILD:-0}" != 1 ]; then
  step "Windows x64"
  cargo zigbuild --release -p irkit-cli -p irkit-gui --target x86_64-pc-windows-gnu

  step "Windows ARM64"
  cargo zigbuild --release -p irkit-cli -p irkit-gui --target aarch64-pc-windows-gnullvm

  # Rust's standard library needs Windows 10 since 1.78; the tier-3 win7
  # target rebuilds it for Windows 7 / 2008 R2 / 2012 R2. CLI and TUI only:
  # the GUI's font engine imports combase.dll, which Windows 7 does not have.
  step "Windows 7 / 2008 R2 / 2012 R2 (CLI and TUI)"
  cargo +nightly zigbuild --release -Z build-std=std,panic_abort \
    --target x86_64-win7-windows-gnu -p irkit-cli

  step "Linux CLI/TUI (static musl, x86_64 and aarch64)"
  cargo zigbuild --release -p irkit-cli --target x86_64-unknown-linux-musl
  cargo zigbuild --release -p irkit-cli --target aarch64-unknown-linux-musl

  if [ "$host" != none ]; then
    step "Linux GUI (glibc 2.17+) on $host"
    rsync -az --delete --exclude target --exclude .git --exclude dist \
      --exclude tests/vm/results --exclude tests/vm/screens ./ "$host:$rdir/"
    ssh "$host" "source ~/.cargo/env 2>/dev/null; cd $rdir && \
      rustup target add x86_64-unknown-linux-gnu >/dev/null && \
      PKG_CONFIG_ALLOW_CROSS=1 cargo zigbuild --release -p irkit-gui --target x86_64-unknown-linux-gnu.2.17"
    mkdir -p "$T/x86_64-unknown-linux-gnu/release"
    scp -q "$host:$rdir/target/x86_64-unknown-linux-gnu/release/irkit-gui" \
      "$T/x86_64-unknown-linux-gnu/release/irkit-gui"
  fi

  step "macOS universal"
  for t in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release -p irkit-cli -p irkit-gui --target "$t"
  done
fi

step "Memory tools"
[ -f tools/SHA256SUMS ] || bash scripts/fetch-tools.sh

step "Layout $out"
rm -rf "$out" "$zip" "$zip.sha256"
mkdir -p "$out"/{windows/arm64,windows-legacy,linux,macos,evidencias,tools}
cp -R artifacts "$out/"
cp LICENSE NOTICE README.md "$out/"
cp "$T"/x86_64-pc-windows-gnu/release/{irkit,irkit-gui}.exe "$out/windows/"
cp "$T"/aarch64-pc-windows-gnullvm/release/{irkit,irkit-gui}.exe "$out/windows/arm64/"
cp "$T"/x86_64-win7-windows-gnu/release/irkit.exe "$out/windows-legacy/"
cp "$T"/x86_64-unknown-linux-musl/release/irkit "$out/linux/irkit"
cp "$T"/aarch64-unknown-linux-musl/release/irkit "$out/linux/irkit-aarch64"
if [ -f "$T/x86_64-unknown-linux-gnu/release/irkit-gui" ] && [ "$host" != none ]; then
  cp "$T/x86_64-unknown-linux-gnu/release/irkit-gui" "$out/linux/"
else
  echo "warning: linux/irkit-gui not included" >&2
fi
lipo -create -output "$out/macos/irkit" \
  "$T/aarch64-apple-darwin/release/irkit" "$T/x86_64-apple-darwin/release/irkit"
# The window is an application (icon in the Dock, a name for Full Disk
# Access); `macos/irkit-gui` stays as the way to start it from a terminal.
lipo -create -output "$T/irkit-gui-universal" \
  "$T/aarch64-apple-darwin/release/irkit-gui" "$T/x86_64-apple-darwin/release/irkit-gui"
scripts/macos-app.sh "$T/irkit-gui-universal" "$out/macos" >/dev/null
rm -f "$T/irkit-gui-universal"
printf '%s\n' '#!/bin/sh' '# Start the irkit window (use sudo for a full collection).' \
  'exec "$(dirname "$0")/irkit.app/Contents/MacOS/irkit-gui" "$@"' > "$out/macos/irkit-gui"
chmod +x "$out"/linux/* "$out"/macos/*
cp -R tools/windows tools/linux tools/SHA256SUMS "$out/tools/"
rm -f "$out"/tools/*/README.md
touch "$out/evidencias/.keep"

(cd "$out" && find . -type f ! -name SHA256SUMS ! -name .DS_Store -print0 | sort -z \
  | xargs -0 shasum -a 256 > SHA256SUMS)
(cd "$root/dist" && zip -qr -X "$(basename "$zip")" irkit-usb \
  && shasum -a 256 "$(basename "$zip")" > "$(basename "$zip").sha256")

step "Done"
ls -la "$zip" "$zip.sha256"
du -sh "$out"

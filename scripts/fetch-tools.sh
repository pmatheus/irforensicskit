#!/usr/bin/env bash
# Download the third-party memory acquisition tools into tools/<os>/ and
# write tools/SHA256SUMS. Needs curl and python3 (no GitHub CLI required).
#
#   WinPmem  https://github.com/Velocidex/WinPmem   Apache-2.0
#   AVML     https://github.com/microsoft/avml      MIT
#
# Versions are pinned because both projects publish releases without the
# binaries we need (AVML v0.22.0 has no assets; WinPmem's newest is a
# pre-release without the "mini" build). Override with WINPMEM_TAG / AVML_TAG.
set -euo pipefail

WINPMEM_TAG="${WINPMEM_TAG:-v4.0.rc1}"
AVML_TAG="${AVML_TAG:-v0.21.0}"

root="$(cd "$(dirname "$0")/.." && pwd)"
win="$root/tools/windows"
lin="$root/tools/linux"
mkdir -p "$win" "$lin"

fetch() { # url dest
  echo "  $1"
  curl -fsSL --retry 3 -o "$2" "$1"
}

echo "WinPmem $WINPMEM_TAG"
fetch "https://github.com/Velocidex/WinPmem/releases/download/$WINPMEM_TAG/winpmem_mini_x64_rc2.exe" "$win/winpmem_mini_x64_rc2.exe"
fetch "https://github.com/Velocidex/WinPmem/releases/download/$WINPMEM_TAG/winpmem_mini_x86.exe" "$win/winpmem_mini_x86.exe"

echo "AVML $AVML_TAG"
fetch "https://github.com/microsoft/avml/releases/download/$AVML_TAG/avml" "$lin/avml"
fetch "https://github.com/microsoft/avml/releases/download/$AVML_TAG/avml-aarch64" "$lin/avml-aarch64"
chmod +x "$lin"/avml*

{
  echo "# Fetched $(date -u +%Y-%m-%dT%H:%M:%SZ): WinPmem $WINPMEM_TAG, AVML $AVML_TAG"
  (cd "$root/tools" && sha256sum windows/*.exe linux/avml* 2>/dev/null || shasum -a 256 windows/*.exe linux/avml*)
} | tee "$root/tools/SHA256SUMS"

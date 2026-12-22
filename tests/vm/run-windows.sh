#!/usr/bin/env bash
# Exercise irkit's Windows binaries in a Vagrant/VirtualBox VM on the lab box.
#
#   tests/vm/run-windows.sh [build|stick|tests|gui|all] [win2025|win11]
#
#   build   cargo zigbuild the Windows .exe files on this Mac
#   stick   copy exe + artifacts/ to the lab, rebuild the ISO, swap the VM's DVD
#   tests   run tests/vm/guest-tests.ps1 in the guest (CLI, collect+memory, exit
#           codes, second disk E:) and pull the results to tests/vm/results/
#   logon   log a local standard user (irkituser, no password) on at the guest
#           console with keystrokes, so there is a desktop for the GUI test
#   gui     start irkit-gui.exe in the logged-on console session and screenshot
#   click   CLICKS="x,y;x,y" [KEYS=...] SHOT=name: click in the console session
#           (coordinates of the screenshot) and take a screenshot
#   all     build, stick, tests, logon, gui (default)
#
# Env: TESTS="cli,collect,exit,second" to run a subset ("vss" is the shadow
#      copy test and "pack" the archive, verify and report test; neither is
#      in the default set); DEST=E:\\out to collect to
#      another folder than C:\\irkit-out; LAB=lab-ts;
#      BIN=<dir with irkit.exe, irkit-gui.exe> ARTS=<artifacts dir> for the stick step.
# Requires: the VM is up (`vagrant up` in $LABDIR/vagrant/<vm>), a 20 GB disk
# formatted NTFS as E: for the "second" test (see NOTES.md), and for "gui" an
# interactive user on the console (`logon` step).
set -euo pipefail
STEP=${1:-all}
VM=${2:-win2025}
LAB=${LAB:-lab-ts}
LABDIR=/home/user/hd10tb/irkit-test
VAGDIR=$LABDIR/vagrant/$VM
REPO=$(cd "$(dirname "$0")/../.." && pwd)
HERE=$REPO/tests/vm
TARGET=${BIN:-$REPO/target/x86_64-pc-windows-gnu/release}   # BIN=<dir> to use a saved build
ARTS=${ARTS:-$REPO/artifacts}
TESTS=${TESTS:-cli,collect,exit,second}
case $VM in win2025) VBOXNAME=irkit-srv2025 ;; win11) VBOXNAME=irkit-win11 ;; *) VBOXNAME=$VM ;; esac
LABEL=${LABEL:-$VM-$(date -u +%Y%m%dT%H%M%SZ)}

vag() { ssh "$LAB" "cd $VAGDIR && export VAGRANT_HOME=$LABDIR/vagrant-home && $*"; }

build() {
  (cd "$REPO" && cargo zigbuild --release -p irkit-cli -p irkit-gui --target x86_64-pc-windows-gnu)
  shasum -a 256 "$TARGET"/irkit.exe "$TARGET"/irkit-gui.exe
}

stick() {
  ssh "$LAB" "mkdir -p $LABDIR/winstick/windows $LABDIR/winstick/tools/windows && rm -rf $LABDIR/winstick/artifacts"
  scp -q "$TARGET"/irkit.exe "$TARGET"/irkit-gui.exe "$LAB:$LABDIR/winstick/windows/"
  scp -qr "$ARTS" "$LAB:$LABDIR/winstick/artifacts"
  ssh "$LAB" "set -e; cd $LABDIR
    ls winstick/tools/windows/winpmem*.exe >/dev/null
    xorriso -as mkisofs -J -joliet-long -r -V IRKIT -o irkit-stick.new.iso winstick 2>/dev/null
    VBoxManage storageattach $VBOXNAME --storagectl 'IDE Controller' --port 1 --device 0 --type dvddrive --medium emptydrive --forceunmount || true
    VBoxManage closemedium dvd $LABDIR/irkit-stick.iso 2>/dev/null || true
    mv -f irkit-stick.new.iso irkit-stick.iso
    VBoxManage storageattach $VBOXNAME --storagectl 'IDE Controller' --port 1 --device 0 --type dvddrive --medium $LABDIR/irkit-stick.iso
    sha256sum winstick/windows/*.exe"
}

tests() {
  scp -q "$HERE/guest-tests.ps1" "$LAB:$VAGDIR/guest-tests.ps1"
  local list
  list=$(echo "$TESTS" | sed "s/[^,]*/'&'/g")
  vag "timeout 10800 vagrant winrm -e -c \"powershell -NoProfile -ExecutionPolicy Bypass -File C:\\\\vagrant\\\\guest-tests.ps1 -Stick D:\\\\ -Results C:\\\\vagrant\\\\results\\\\$LABEL ${DEST:+-Dest $DEST }-Tests $TESTS\"" \
    > "$HERE/results-$LABEL.log" 2>&1 || true
  mkdir -p "$HERE/results"
  # Bring back logs, manifests and events only; the collected files and the
  # memory image (GBs) stay on the lab. PULL_ALL=1 copies everything.
  if [ "${PULL_ALL:-0}" = 1 ]; then
    rsync -a "$LAB:$VAGDIR/results/$LABEL" "$HERE/results/"
  else
    rsync -a --exclude 'files/' --exclude 'memory/' --exclude 'binaries/' --exclude '*.zip' "$LAB:$VAGDIR/results/$LABEL" "$HERE/results/"
  fi
  echo "results: $HERE/results/$LABEL (summary.json; evidence stays in $LAB:$VAGDIR/results/$LABEL)"
}

gui() {
  mkdir -p "$HERE/screens"
  scp -q "$HERE/gui-launch.ps1" "$LAB:$VAGDIR/gui-launch.ps1"
  vag "vagrant winrm -e -c 'powershell -NoProfile -ExecutionPolicy Bypass -File C:\\vagrant\\gui-launch.ps1'" || true
  ssh "$LAB" "VBoxManage controlvm $VBOXNAME screenshotpng /tmp/irkit-gui-$LABEL.png"
  scp -q "$LAB:/tmp/irkit-gui-$LABEL.png" "$HERE/screens/gui-$LABEL.png"
  echo "screenshot: $HERE/screens/gui-$LABEL.png"
}

logon() {
  # Local standard user with no password: logs on at the console only (Windows
  # refuses blank passwords over the network). Nothing secret is typed.
  vag "vagrant winrm -e -c '
    if (-not (Get-LocalUser irkituser -ErrorAction SilentlyContinue)) {
      New-LocalUser -Name irkituser -NoPassword -Description \"irkit GUI test (standard user)\" | Out-Null }
    net user irkituser /logonpasswordchg:no | Out-Null; Set-LocalUser irkituser -PasswordNeverExpires \$true
    Set-ItemProperty HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System dontdisplaylastusername 1
    Get-Process LogonUI -ErrorAction SilentlyContinue | Stop-Process -Force'" || true
  ssh "$LAB" "set -e; V=$VBOXNAME; sleep 3
    VBoxManage controlvm \$V keyboardputscancode 01 81; sleep 2
    VBoxManage controlvm \$V keyboardputscancode 1d 38 e0 53 e0 d3 b8 9d; sleep 6
    VBoxManage controlvm \$V keyboardputstring irkituser; sleep 1
    VBoxManage controlvm \$V keyboardputscancode 1c 9c; sleep 60
    VBoxManage controlvm \$V setvideomodehint 1600 1000 32 || true"
  vag "vagrant winrm -e -c 'Set-ItemProperty HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System dontdisplaylastusername 0; query user'"
}

click() {
  scp -q "$HERE/gui-click.ps1" "$LAB:$VAGDIR/gui-click.ps1"
  ssh "$LAB" "cd $VAGDIR && printf '{\"clicks\":\"%s\",\"keys\":\"%s\"}' '${CLICKS:-}' '${KEYS:-}' > click.json"
  vag "vagrant winrm -e -c '\$d=\"C:\\ProgramData\\irkit-test\"; New-Item -ItemType Directory -Force \$d | Out-Null
    Copy-Item C:\\vagrant\\gui-click.ps1,C:\\vagrant\\click.json \$d -Force
    \$u=((query user | Select-Object -Skip 1 | Where-Object { \$_ -match \"Active\" } | Select-Object -First 1) -replace \"^[ >]+\",\"\" -split \"\\s+\")[0]
    schtasks /create /tn irkitclick /tr \"powershell -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \$d\\gui-click.ps1\" /sc once /st 23:59 /ru \$u /it /f | Out-Null
    schtasks /run /tn irkitclick | Out-Null; Start-Sleep 7'" >/dev/null || true
  sleep "${WAIT:-3}"
  mkdir -p "$HERE/screens"
  ssh "$LAB" "VBoxManage controlvm $VBOXNAME screenshotpng /tmp/irkit-${SHOT:-click}.png"
  scp -q "$LAB:/tmp/irkit-${SHOT:-click}.png" "$HERE/screens/${SHOT:-click}.png"
  echo "screenshot: $HERE/screens/${SHOT:-click}.png"
}

case $STEP in
  build) build ;; stick) stick ;; tests) tests ;; logon) logon ;; gui) gui ;; click) click ;;
  all) build; stick; tests; logon; gui ;;
  *) echo "unknown step $STEP" >&2; exit 2 ;;
esac

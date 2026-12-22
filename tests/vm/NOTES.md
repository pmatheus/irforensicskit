# Windows VM tests

`run-windows.sh` drives Windows guests on the lab box (`ssh lab-ts`) through
Vagrant + VirtualBox and runs `guest-tests.ps1` inside them over WinRM.

```bash
tests/vm/run-windows.sh build                 # cargo zigbuild the .exe files
BIN=<dir> ARTS=<dir> tests/vm/run-windows.sh stick win2025   # optional: a saved build
tests/vm/run-windows.sh stick win2025         # copy exe + artifacts/, rebuild ISO, swap DVD
tests/vm/run-windows.sh tests win2025         # CLI, collect+memory, exit codes, E: disk
TESTS=cli,exit tests/vm/run-windows.sh tests win2025         # subset
TESTS=vss tests/vm/run-windows.sh tests win2025              # shadow copies (below)
TESTS=pack tests/vm/run-windows.sh tests win2025             # archive, verify, report (below)
TESTS=collect DEST='E:\\\\triage' tests/vm/run-windows.sh tests win2025   # collect to E: instead of C:
tests/vm/run-windows.sh logon win2025         # console logon of irkituser (for the GUI)
tests/vm/run-windows.sh gui win2025           # start irkit-gui.exe, screenshot
CLICKS="1150,135" SHOT=name tests/vm/run-windows.sh click win2025   # click + screenshot
```

Results land in `tests/vm/results/<label>/summary.json` (plus each command's
stdout/stderr and the collected output without memory.raw or files over 50 MB);
screenshots in `tests/vm/screens/`.

## Shadow copy test (`TESTS=vss`)

Plays an intruder's clean-up with a shadow copy on each side of it: a
machine-wide PowerShell profile is written and a shadow copy of C: is taken;
the profile is deleted and the "Windows PowerShell" event log is cleared; a
second shadow copy is taken. The collection (`win.persistence_extra`,
`win.evtx`, system hives, `$MFT`, plus `win.shadow_copies`) must then store
the deleted profile and the earlier log from the first copy, store no content
twice, and leave no drive letter behind. The test deletes the two shadow
copies it created. It writes to `E:\vss`.

## Archive, verify and report test (`TESTS=pack`)

Two collections to `E:\pack` (the test empties `E:\pack`, `E:\triage`,
`E:\vss` and `E:\ev` first: the second disk is 20 GB).

1. Event logs, system hives and extra persistence, packed without a password
   and with the folder kept. The folder and the archive must both verify
   (exit 0); then one byte of an event log is flipped and `verify` must exit
   1 and name that file. `report.html` is copied to the results.
2. The SANS triage with the memory image (over 4 GiB, so zip64) and a
   password. The folder must be gone, the archive must verify with the
   password, and a wrong or missing password must be refused (exit 1).

The archives are copied to the results folder on the lab and are not pulled
to the Mac (`*.zip` is excluded): check them there with the Linux binary and
with `7z t -p<password>`; the test password is in `pw.txt` beside them.

Run it alone. The VM disks are on the same hard disk as the Linux test
folder, and two packing runs at once made each take four times longer.

## Lab layout (`/home/user/hd10tb/irkit-test`)

- `vagrant/win2025`, `vagrant/win11`, `vagrant/win2012r2`, `vagrant/win2008r2`:
  Vagrant projects (copies of the Vagrantfiles are in `tests/vm/vagrant/`).
  Always `export VAGRANT_HOME=/home/user/hd10tb/irkit-test/vagrant-home`.
- The VMs (`irkit-srv2025`, `irkit-win11`, `irkit-2012r2`, `irkit-2008r2`) are
  all on the HDD in `vms/`. VirtualBox's default machine folder belongs to
  another project, so a new VM is imported by hand (`VBoxManage import box.ovf
  --vsys 0 --vmname <name> --basefolder <dir>`) and its UUID written to
  `vagrant/<vm>/.vagrant/machines/default/virtualbox/id`; after that
  `vagrant up` reuses it (`/home/user/hd10tb/irkit-test/legacy-2012.sh` does
  this for 2012 R2).
- 2012 R2 (`jborean93/WindowsServer2012R2`) and 2008 R2 SP1
  (`tas50/windows_2008r2`, a Bento build; boots in about 30 s) test
  `windows-legacy/irkit.exe`: `run2012.sh` and `run2008.sh` in the lab folder
  find the stick and run `legacy-tests.ps1`. The 2008 R2 box of jborean93
  never finished its first-boot setup on VirtualBox 7.2 (loops on "Windows
  Error Recovery"). Windows 7 itself is untested: no image from a source we
  trust (it shares the 6.1.7601 kernel with 2008 R2).
- `disks/evidence-e*.vdi`: 20 GB second disk on SATA port 2 (format it NTFS
  as E: once, in the guest).
- `winstick/` -> `irkit-stick.iso` (DVD on IDE port 1, drive D: in the guest).
  WinPmem lives in `winstick/tools/windows/`.
- `legacystick/` -> `irkit-legacy.iso` for 2012 R2 and 2008 R2: `windows-legacy/`,
  `artifacts/`, `tools/windows/` and `legacy-tests.ps1` (PowerShell 2.0).
  Copying files in with `vagrant upload` takes one WinRM request per file and
  is far too slow; use the ISO.

## Gotchas
- PowerShell 2.0 (2008 R2) over WinRM: a native program writing to the
  console it shares with PowerShell ends the script with "The OS handle's
  position is not what FileStream expected". `legacy-tests.ps1` starts irkit
  through `System.Diagnostics.Process` with its output in a file.

- UAC is off in these boxes (EnableLUA=0) and WinRM runs as admin, so a
  "not elevated" test needs a standard user: `logon` creates `irkituser` (no
  password, console logon only) and `guest-tests` can be run as that user
  through a scheduled task with `/ru irkituser /it`.
- No one is logged on after a reboot; the GUI needs the `logon` step first.
- win11: the first `vagrant up` timed out during first-boot OOBE, so the synced
  folder was never mounted. The fix was done by hand: `VBoxManage sharedfolder add irkit-win11
  --name vagrant --hostpath <dir> --transient`, then in the guest
  `mklink /D C:\vagrant \\vboxsvr\vagrant\` (the trailing backslash is required).
  Hostname stayed DESKTOP-TL1RLUR. A clean `vagrant reload` should do it properly.
- The VM display can go to sleep: `screenshotpng` then fails with
  NS_ERROR_FAILURE. Send a key first (`keyboardputscancode 2a aa`).
- `vagrant winrm -s cmd` expands `%errorlevel%` at parse time; use PowerShell
  and `$LASTEXITCODE` to read exit codes.
- A process started from PowerShell over WinRM inherits a console handle as
  stdin, so `is_terminal()` is true and an interactive prompt hangs forever.

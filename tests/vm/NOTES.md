# Windows VM tests

`run-windows.sh` drives Windows guests on the lab box (`ssh lab-ts`) through
Vagrant + VirtualBox and runs `guest-tests.ps1` inside them over WinRM.

```bash
tests/vm/run-windows.sh build                 # cargo zigbuild the .exe files
BIN=<dir> ARTS=<dir> tests/vm/run-windows.sh stick win2025   # optional: a saved build
tests/vm/run-windows.sh stick win2025         # copy exe + artifacts/, rebuild ISO, swap DVD
tests/vm/run-windows.sh tests win2025         # CLI, collect+memory, exit codes, E: disk
TESTS=cli,exit tests/vm/run-windows.sh tests win2025         # subset
tests/vm/run-windows.sh logon win2025         # console logon of irkituser (for the GUI)
tests/vm/run-windows.sh gui win2025           # start irkit-gui.exe, screenshot
CLICKS="1150,135" SHOT=name tests/vm/run-windows.sh click win2025   # click + screenshot
```

Results land in `tests/vm/results/<label>/summary.json` (plus each command's
stdout/stderr and the collected output without memory.raw or files over 50 MB);
screenshots in `tests/vm/screens/`.

## Lab layout (`/home/user/hd10tb/irkit-test`)

- `vagrant/win2025`, `vagrant/win11`: Vagrant projects (copies of the
  Vagrantfiles are in `tests/vm/vagrant/`). Always
  `export VAGRANT_HOME=/home/user/hd10tb/irkit-test/vagrant-home`.
- `vbox-vms/irkit-srv2025`, `vbox-vms/irkit-win11`: the VMs. VirtualBox's
  default machine folder belongs to another project, so a new VM is imported by
  hand with `--basefolder`/`--settingsfile` into `vbox-vms/` and its UUID
  written to `vagrant/<vm>/.vagrant/machines/default/virtualbox/id`; after
  that `vagrant up` reuses it.
- `disks/evidence-e*.vdi`: 20 GB second disk on SATA port 2 (format it NTFS
  as E: once, in the guest).
- `winstick/` -> `irkit-stick.iso` (DVD on IDE port 1, drive D: in the guest).
  WinPmem lives in `winstick/tools/windows/`.

## Gotchas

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

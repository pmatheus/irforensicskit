<img src="assets/icon/irkit-256.png" alt="irkit icon: a fingerprint that ends in a USB plug" width="96" align="right">

# irkit

Live-response collection from a USB stick for Windows, Linux and macOS:
physical memory plus a selectable set of triage artifacts, written to a
destination you choose, with SHA-256 for every file and a manifest.

Use it when imaging the whole disk is not possible or there is not enough
space, and as the default way to capture memory.

![irkit-gui on Windows Server 2025: preset cards, searchable artifact tree, description pane, destination with free space and the measured size](docs/images/gui-windows.png)

**Download**: the [latest release](https://github.com/pmatheus/irforensicskit/releases/latest)
has `irkit-<version>-usb.zip`, a ready stick folder with the binaries for
every system, WinPmem and AVML, and a `SHA256SUMS`. Unzip it onto an exFAT or
NTFS stick.

- **Presets with plain descriptions**: Memory only, Basic collection, SANS triage,
  KAPE triage, and Full + executables. Pick one, then add or remove single
  artifacts.
- **Full KAPE target coverage, no download wall**: all 388 KapeFiles targets
  and 40 compound targets (`!SANS_Triage`, `!BasicCollection`, `KapeTriage`,
  `ServerTriage`, `WebBrowsers`, `RemoteAdmin`…) ship as toggles, next to
  irkit's own curated Windows, Linux and macOS artifacts.
- **Locked files read raw**: registry hives in use, `$MFT`, `$LogFile`,
  `$UsnJrnl:$J` (leading sparse part skipped), `$Secure:$SDS`, Amcache, SRUM
  and the event logs are read straight from the NTFS volume when a normal
  copy is refused.
- **Earlier versions from volume shadow copies** (Windows, like KAPE's
  `--vss`): with "Volume shadow copies" ticked, everything else you selected
  is looked up in each existing shadow copy. A log that was cleared, a file
  that was deleted or a hive as it was last week is stored when its content
  differs from what was already collected; unchanged files are only listed
  with their hash. `$MFT` and `$UsnJrnl:$J` of each copy are read too.
  Nothing is created on the examined disk.
- **Live state from the system's own tools**: network connections with their
  process, DNS cache, ARP, routes, port proxies, firewall rules, logged-on
  sessions, services and drivers, WMI subscriptions, named pipes, Defender
  exclusions, BITS jobs (Windows); sockets, kernel modules and taint, eBPF
  programs, deleted-but-running binaries, systemd units (Linux); background
  task items (`sfltool dumpbtm`), system extensions, profiles (macOS).
  Programs are called by absolute path, each with a timeout, a few at a time.
- **AI-era evidence**: transcripts, command history, settings, hooks,
  permissions and MCP servers of AI coding agents (Claude Code, Codex, Gemini
  CLI, Copilot, Cursor, Cline, Roo, OpenCode, Aider, Goose, Windsurf, Kiro),
  Claude Desktop MCP config and logs, Ollama and LM Studio, Windows Recall,
  browser and IDE extension manifests, global npm/pipx/uv packages and npm
  install logs; on request, cloud/AI/developer credential files to know what
  to rotate.
- **DevOps and cloud footholds**: the configs that make routine commands run
  something else (AWS CLI `credential_process` and `!` aliases, kubeconfig
  `exec:` plugins, Docker credential helpers and CLI plugins, Terraform
  `provider_installation`/`dev_overrides`, Helm/krew plugins, Git hooksPath
  and aliases, direnv), gcloud and az command logs; Kubernetes/k3s/RKE2
  static-pod and auto-deploy manifests, audit logs and registries; Ansible,
  Salt, Puppet, Chef and cloud-init user-data; GitHub Actions, GitLab,
  Jenkins and Azure DevOps runners; AWS SSM, Azure Run Command and Google
  guest agent logs; Docker/Podman `inspect`, WSL, Lima/Colima and Rancher
  Desktop.
- **Domain controllers**: `NTDS.dit` with its logs and SYSVOL are in every
  preset; nothing is taken on machines that are not DCs.
- **Executable inventory**: every PE/ELF/Mach-O/script (found by content,
  not extension; object files and source code skipped) with MD5, SHA-1,
  SHA-256, TLSH and ssdeep, hashed on several threads; optionally the files
  themselves, deduplicated by SHA-256.
- **GUI** (`irkit-gui`) with preset cards, search, collapsible categories and a
  description of what each artifact proves and exactly which files it takes.
  The size is measured as you choose and compared with the free space of the
  destination, which you can pick from a list of drives. During the run it
  shows each step (memory, live state, files, executables), what is being
  written, time left, warnings and errors, and ends on a result screen with
  the output folder. It draws in software, so it opens on VMs without a GPU
  and over RDP.
- **Wording for the system at hand**: presets, help and search hints name what
  exists on that system. On Linux and macOS "SANS triage" is "Extended
  triage", the KAPE card is not shown, and macOS (where live memory capture is
  not possible) shows "Live state only" instead of "Memory only".
- **TUI** (`irkit` with no arguments) with the same features in a terminal,
  over SSH and on Server Core: number keys for presets, `/` search, space to
  toggle.
- **CLI** for scripts and AI agents: `--json` everywhere, side-effect-free
  `plan`, NDJSON events, stable exit codes.
- **Never fills the disk**: the plan compares the estimate with the real free
  space (not macOS "purgeable" space), and during the copy every file is
  checked against what is left; files that do not fit are skipped and
  recorded, keeping 2 GiB free on the system disk and 64 MiB elsewhere.

- **A report to read**: every collection ends with `report.html`, one page
  with the case, the machine, what was collected per item, the memory image
  and its hash, shadow copies, and every item that was not collected with the
  reason. It is built from the manifest and has no scripts or outside links.
- **Check it later**: `irkit verify` reads a collection again, on any of the
  three systems, and compares every file with the manifest (size and
  SHA-256) and the manifest with its recorded hash. It names what is missing,
  different, or present but not listed.
- **One file, with a password**: `--pack` closes the collection into a single
  zip; `--encrypt` protects it with AES-256, so a lost stick does not hand
  over the hives, `NTDS.dit` and the memory image. The archive is read back
  and checked against the manifest before the folder is removed. 7-Zip and
  other tools that read AES zip open it; so does `irkit verify`.

> Status: early development; expect rough edges. Tested on Windows 11 25H2
> and Windows Server 2025 (SANS triage with memory, 0 errors), Arch Linux
> (SANS with the executable inventory), macOS 27, and the legacy binary on
> Windows Server 2012 R2 and 2008 R2 SP1 (Basic with memory, 0 errors).
> Shadow copy collection was run on Windows Server 2025, 2012 R2 and 2008 R2
> (a deleted file and a cleared event log recovered from the earlier copy).
> Encrypted archives with the memory image (over 4 GiB) were made on Windows
> Server 2025, 2012 R2 and 2008 R2 and on Linux, verified with the password
> there, and the Windows Server 2025 one also on Linux and with 7-Zip.
> Windows 7 has the same kernel as 2008 R2 (6.1.7601) and uses the same
> binary, but it has not been run on Windows 7 itself yet.

## USB stick layout

```
irkit-usb/
  windows/irkit.exe, irkit-gui.exe    (arm64/ for Windows on ARM)
  windows-legacy/irkit.exe            Windows 7 / 2008 R2 / 2012 R2 (CLI, TUI)
  linux/irkit, irkit-aarch64          static, any distribution
  linux/irkit-gui                     glibc 2.17+
  macos/irkit                         universal binary (CLI, TUI)
  macos/irkit.app                     the window, as an application
  macos/irkit-gui                     starts irkit.app from a terminal (sudo)
  artifacts/                          YAML definitions (edit or add your own)
  tools/windows/winpmem_mini_*.exe    memory, Windows
  tools/linux/avml                    memory, Linux
  evidencias/                         default destination
```

Format the stick as **exFAT** or NTFS: FAT32 cannot hold a memory image
larger than 4 GiB (irkit warns before starting).

## Usage

Run as Administrator / root.

```bash
irkit list                                   # presets, profiles and artifacts for this OS
irkit show win.evtx                          # what an artifact collects and why
irkit show sans                              # what a preset includes
irkit plan -p sans -d E:\evidence            # dry run: sizes vs free space
irkit collect -p sans -d E:\evidence --case IR-2026-014 --examiner "Name" -y
irkit collect -p basic -a win.executables.hashes -d E:\evidence -y
irkit collect -p sans --vss -d E:\evidence -y # plus earlier versions from shadow copies
irkit collect -a live.processes,win.evtx --memory -d /mnt/usb -y --json
irkit collect -p sans -d E:\evidence -y --encrypt   # one AES-256 zip; asks for the password
irkit verify E:\evidence\IR-2026-014_PC01_20261221T101500Z      # folder or .zip
irkit pack E:\evidence\IR-2026-014_PC01_20261221T101500Z --encrypt
irkit                                        # terminal UI
```

Exit codes: `0` ok, `1` failure, `2` finished with errors (see manifest),
`3` refused (no space, no confirmation, nothing selected), `4` cancelled.

Output:

```
<case>_<host>_<UTC>/
  memory/memory.raw | memory.lime     + tool log (+ kernel symbol files on Linux)
  live/system.json, processes.json
  files/C/Windows/...  |  files/etc/...    ($UsnJrnl:$J is stored as $UsnJrnl_$J)
  shadow/<shadow copy>_<UTC>/C/...          earlier versions that differ
  shadow/<shadow copy>_<UTC>/identical.csv  files unchanged in that copy, with SHA-256
  binaries/<artifact>/inventory.csv, inventory.jsonl
  binaries/store/<sha256[..2]>/<sha256>     executable copies, when chosen
  events.ndjson
  manifest.json, manifest.json.sha256
  report.html                               the manifest as a page to read and print
```

Order of collection follows volatility: memory, then live state, then files,
then shadow copies, then the executable inventory. The destination is never
inside the paths being collected, and irkit warns when it is on the system
volume.

Up to four live commands run at a time and up to four files are copied at a
time (files of 64 MiB or more go one by one); the manifest keeps the order of
the plan either way. The memory image is hashed while the rest is collected.
`IRKIT_WORKERS=1` makes it strictly one at a time, for a fragile host.

## After the collection: verify, report, pack

```bash
irkit verify <folder or .zip>      # exit 0 only if every listed file matches the manifest
irkit verify <folder> --json       # the same as data: missing, different, unlisted
irkit report <folder>              # write report.html again from the manifest
irkit pack <folder>                # <folder>.zip, compressed, folder removed
irkit pack <folder> --encrypt      # the same with AES-256
```

`verify` works on the folder or on the packed archive, on any system: a
collection made on Windows can be checked on a Linux or macOS workstation.
Write down the SHA-256 of `manifest.json` (the report shows it): the manifest
vouches for the files, and that hash vouches for the manifest.

`collect --pack` and `collect --encrypt` pack as the last step; the window
has the same option ("Close into one .zip file", with a password); after a
run from the terminal UI, use `irkit pack`. How it behaves:

- **Password**: asked for twice in a terminal, or read from `--password-file`
  (first line) or the `IRKIT_PASSWORD` variable. It is never a command-line
  argument: the collection records the command lines of running processes.
- **Nothing is deleted before it is proven**: the archive is written, read
  back, and every file compared with the manifest. Only then is the folder
  removed (`--keep-folder` keeps it). If the check fails, the archive is
  discarded and the folder stays.
- **Space**: the archive is written beside the folder, so packing needs free
  space for it; irkit refuses to pack, and keeps the folder, when the
  destination could not hold it.
- **The plain copies**: with a password, the files of the folder are
  overwritten with zeros before they are deleted. On hard disks that removes
  them; on flash media (USB sticks, SSDs) the controller may keep old blocks,
  so treat it as best effort and use an encrypted stick (BitLocker To Go,
  LUKS, APFS encrypted) when the evidence must never touch the stick in the
  clear.
- **Format**: zip with AES-256 (WinZip AE-2), files over 4 GiB included.
  File names are readable without the password; contents are not. The key is
  derived from the password with the format's PBKDF2 (1,000 rounds): use a
  long passphrase.

## Memory

| OS | Tool | Notes |
|---|---|---|
| Windows | WinPmem (Apache-2.0) | Signed driver; EDR products may alert on the driver load. WinPmem writes its driver to `%TEMP%` on the system drive and removes it afterwards, and exits with code 1 even after a complete image: irkit checks the image size and the "Driver Unloaded" line in its log instead. Needs an elevated prompt. |
| Linux | AVML (MIT) | No kernel module needed. Also saves `/sys/kernel/btf/vmlinux`, `System.map` and `/proc/version` to build Volatility symbols. |
| macOS | not possible | Apple does not allow physical memory reads on a live system (Apple Silicon, SIP). Collect triage instead. |

`scripts/fetch-tools.sh` downloads both tools into `tools/`.

## Presets

| Preset | Memory | What you get | Typical size |
|---|---|---|---|
| Memory only | yes | RAM image plus live state: processes with command lines, network connections and owning process, DNS cache, ARP, routes, sessions, services, drivers, WMI subscriptions, named pipes (Windows); sockets, modules, eBPF, deleted binaries (Linux) | size of RAM |
| Basic collection | no | Live state, plus on Windows: all registry hives (SYSTEM, SOFTWARE, SAM, SECURITY, NTUSER, UsrClass: ShellBags, BAM/DAM, UserAssist, ShimCache, USB, services, Run keys), event logs, Prefetch, Amcache, PCA, SRUM, LNK, jump lists, tasks, Recycle Bin, PowerShell history and profiles, WMI repository, Notepad tabs, RDP cache, BITS queue, `$MFT`, `$LogFile`, `$J`; `NTDS.dit` and SYSVOL on DCs. On Linux: logs, journal, auditd, accounts, shell history, SSH, cron, systemd, PAM/udev/module persistence, network config. On macOS: logs, launch items, background task items, TCC, quarantine, XProtect, profiles, accounts. Every OS: AI agents (30 days of transcripts), MCP, local LLMs, browser/IDE extensions, DevOps/IaC/CI configs and cloud agent logs, container inspect | 200 MB – 2 GB; more on heavy AI-agent users |
| SANS triage | yes | Basic plus KAPE's `!SANS_Triage` and `ServerTriage` (browsers, cloud sync, remote-access tools, antivirus logs, messaging apps, Timeline, Windows Search, IIS/Exchange/SQL logs), full AI agent history, Linux/macOS browsers, containers, all of `/var/log` | 1 – 5 GB + RAM |
| KAPE triage | yes | KAPE's `KapeTriage` and `ServerTriage` targets plus live state, DC files and AI agents | 1 – 4 GB + RAM |
| Full + executables | yes | SANS triage plus every executable hashed (MD5, SHA-1, SHA-256, TLSH, ssdeep), executables in user-writable folders copied, pagefile/hiberfil, earlier versions from volume shadow copies, and cloud/AI/developer credential files (the output then holds live secrets) | large |

The 35 other KAPE compound targets (`ServerTriage`, `WebBrowsers`,
`RemoteAdmin`, `CloudStorage_All`, `Exchange`…) are under "More presets".
Memory is a separate switch on every preset. The names above are the Windows
ones: on Linux and macOS `sans` is shown as "Extended triage", `kapetriage` is
not a card, and on macOS `memory` is "Live state only".

## Artifacts

Definitions are YAML (`artifacts/`), one entry per toggle:

```yaml
artifacts:
  - id: win.prefetch
    name: Prefetch
    category: Execution
    os: [windows]
    default: true
    description: One line next to the toggle.
    details: |
      What it contains, what it answers, typical size.
    sources:
      - { path: 'C:\Windows\Prefetch\', mask: '*.pf' }
```

`%user%` matches every user folder; on Windows `C:` means the system drive.
`max_age_days: 30` on a source keeps only files changed in that window.
`mask` is a glob, a literal name (NTFS metadata files and streams such as
`$MFT` or `$UsnJrnl:$J` work), or `regex:<pattern>` as in KAPE.

An executable scan is an artifact with `scan:` instead of `sources:`:

```yaml
  - id: win.executables.hashes
    ...
    scan:
      roots: ['C:\Windows\', 'C:\Users\%user%\']
      kinds: [pe, script]          # pe, elf, macho, script
      max_size_mb: 100             # larger files: hashes without fuzzy hashes, not copied
      copy: false                  # true stores the files too
      exclude: ['\WinSxS\']
```
A live command is an artifact with `commands:`; the program may list
alternatives, tried in order, and its output lands in `live/<artifact>/`:

```yaml
  - id: linux.live.network
    ...
    commands:
      - { name: ss_tunap.txt, run: ['/usr/bin/ss|/usr/sbin/ss', '-tunapeO'], timeout_s: 60 }
```

Profiles (`artifacts/profiles/`) group artifacts, can `include` other
profiles, and decide whether memory is taken.

The bundled `windows/kapefiles.yaml` was generated from KapeFiles (MIT). To
refresh it from a newer checkout (KAPE itself is not needed):

```bash
irkit import-kape KapeFiles/Targets --out artifacts/windows/kapefiles.yaml
```

## Building

```bash
cargo test --workspace
cargo build --release -p irkit-cli -p irkit-gui
```

Builds and tests run locally; there is no hosted CI. Cross builds:

```bash
# Windows x64 (CLI/TUI and GUI)
cargo zigbuild --release --target x86_64-pc-windows-gnu -p irkit-cli -p irkit-gui
# Linux, fully static CLI/TUI
cargo zigbuild --release --target x86_64-unknown-linux-musl -p irkit-cli
```

`scripts/package-usb.sh` builds every binary (Windows x64/ARM64/legacy, Linux
x86_64/aarch64, macOS universal) and writes `dist/irkit-usb/` and
`dist/irkit-<version>-usb.zip`. The Linux GUI links libfontconfig, so it is
built over SSH on an x86_64 Linux host (`LINUX_GUI_HOST`).

The Windows 7 / Server 2008 R2 / 2012 R2 binary (CLI and TUI) uses the
tier-3 `x86_64-win7-windows-gnu` target on nightly with `-Z build-std`. It
needs the Universal C Runtime (KB2999226, installed by Windows Update).
`scripts/macos-app.sh` wraps the macOS window in `irkit.app` (icon, a name
for Full Disk Access; signed ad hoc, not notarized, so a downloaded copy has
to be allowed in System Settings > Privacy & Security like the other
binaries). The Windows executables get their icon and version details from
`build-support/winres.rs`, compiled with `zig rc` (see `assets/icon/`).
`tests/vm/run-windows.sh` runs the Windows checks in Vagrant VMs.

## License

Apache-2.0. See [NOTICE](NOTICE) for bundled third-party tools.

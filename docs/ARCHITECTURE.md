# Architecture and decisions

## Decisions (2026-12-20)

| Topic | Decision | Reason |
|---|---|---|
| Language | Rust | One binary per platform with no runtime to install on the host; AVML is Rust; good cross-compilation. |
| KAPE | Own engine only; KapeFiles `.tkape` definitions can be imported | KAPE cannot be redistributed in a public repository and runs only on Windows. |
| GUI | Slint with the software renderer | Opens without a GPU or OpenGL (VMs, RDP, old servers) and has no WebView2/WebKitGTK dependency. |
| Terminal UI | ratatui | SSH, Server Core, consoles without a display. |
| Legacy Windows | Built from day one (`x86_64-win7-windows-msvc`, nightly, `-Z build-std`) | Server 2008 R2 / 2012 R2 still show up in incidents; stable Rust targets Windows 10+. |
| Memory | WinPmem (Windows), AVML (Linux), none on macOS | Redistributable, no per-kernel builds; macOS does not allow live physical memory reads. |
| License | Apache-2.0 | Same as WinPmem, patent grant, no friction for consulting use. Velociraptor (AGPL) is a reference only, no code copied. |

## Crates

- `irkit-core`: catalog (YAML), path expansion, planning (sizes, free space,
  FAT limit, system-volume warning), collection (memory → live → files →
  shadow copies → executables), hashing, manifest, KapeFiles importer.
- `irkit-cli`: `irkit` binary: CLI subcommands and the TUI.
- `irkit-gui`: `irkit-gui` binary: Slint UI over the same core.

Front-ends never collect anything themselves; they build a `Selection`, ask
core for a `Plan`, and run `collect::run` with an event callback. The same
events go to `events.ndjson`, so a GUI run and a CLI run leave identical records.

## Parallel work in the collector

`collect::run` keeps one rule: worker threads only read, hash and write
files; the calling thread owns the records, the counters and the events. So
the manifest lists files in plan order whatever the order they finished in,
and front-ends still get their events from a single thread.

- Live commands: up to four at a time (they do not depend on each other).
- Files: up to four at a time, each worker with its own 1 MiB buffer. Files of
  64 MiB or more take a lock so that only one large file is read at a time
  (a spinning source disk would seek back and forth otherwise). A file that
  cannot be opened goes back to the calling thread, which reads it with the
  raw NTFS reader.
- Free space is checked per file against what the other workers are still
  writing.
- Memory: the image is hashed on a thread of its own while the rest runs.
- `IRKIT_WORKERS` sets the number of workers (1 = one at a time).

SHA-256, SHA-1 and MD5 are compiled for speed (`opt-level = 3`) while the
rest of the binary is compiled for size.

## Volume shadow copies

`shadow.rs` lists the copies (WMI through PowerShell, `vssadmin` as fallback,
reading only the parts of its output that do not change with the display
language) and gives one a drive letter with `DefineDosDevice`: an in-memory
name for `\Device\HarddiskVolumeShadowCopyN`, not broadcast to Explorer and
removed when the pass over that copy ends. The glob expansion and the raw
NTFS reader then work on it like on any drive.

For each copy, newest first, every file source of the selection is expanded
on that letter. A file is hashed where it is; it is stored under
`shadow/<copy>/` only when no stored file has that SHA-256 yet (live files
first, then newer copies), otherwise it becomes a line of `identical.csv`.
Modification time and size are not used to skip files: a loaded registry hive
changes without either moving. The manifest has one `shadow_copies` entry per
copy with counts and the stored files; the size is not part of the estimate.

## Roadmap

1. Raw NTFS reader (crate `ntfs`) to copy locked files: registry hives in use,
   `$MFT`, `$LogFile`, `$UsnJrnl:$J`, pagefile/hiberfil on request.
2. Network connections and logged-on sessions as live collectors (native APIs).
3. Windows GUI: offer "restart as administrator" when not elevated.
4. Output options: single zip64 container, optional encryption to a public key
   (age), streaming to an SMB share or S3-compatible bucket.
5. Verify the output layout loads in `dissect.target` and mirror its expectations.
6. Test matrix on real hosts: Server 2008 R2/2012 R2/2016/2022 (with and without
   GPU, over RDP), Windows 11 with HVCI, RHEL 7/9, Ubuntu 20.04/24.04, macOS
   Intel and Apple Silicon.

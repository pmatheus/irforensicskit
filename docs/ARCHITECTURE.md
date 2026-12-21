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
  FAT limit, system-volume warning), collection (memory → live → files),
  hashing, manifest, KapeFiles importer.
- `irkit-cli`: `irkit` binary: CLI subcommands and the TUI.
- `irkit-gui`: `irkit-gui` binary: Slint UI over the same core.

Front-ends never collect anything themselves; they build a `Selection`, ask
core for a `Plan`, and run `collect::run` with an event callback. The same
events go to `events.ndjson`, so a GUI run and a CLI run leave identical records.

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

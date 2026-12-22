# Icon

A fingerprint whose base is a USB plug: evidence collected from a stick.

| File | Use |
|---|---|
| `source.png` | 1024 px artwork, square and full-bleed (generated with Nano Banana 3, then cut by the commands below) |
| `irkit-1024.png`, `irkit-256.png` | rounded square with transparent corners: README, stores, Linux desktop entries |
| `irkit.ico` | Windows executables (16, 24, 32, 48 px drawn tighter; 256 px as PNG). Embedded by `build-support/winres.rs` |
| `irkit.icns` | macOS, for an app bundle |
| `irkit-112.png` | the icon at the top of `report.html`, embedded in the page |
| `irkit-64.rgba` | raw 64x64 RGBA for the window icon, included in `irkit-gui` without an image decoder |

To change the icon, replace `source.png` and regenerate the others (ImageMagick
and, for `.icns`, macOS `iconutil`): rounded corners at 22% of the side; the
sizes up to 64 px use the central 800 px of the artwork so the glyph stays
readable.

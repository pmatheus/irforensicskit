// Shared by the build scripts of irkit-cli and irkit-gui (via `include!`).
//
// Gives the Windows executables their icon and version details (what
// Explorer shows under Properties > Details). The resource is compiled with
// `zig rc`, which is there whenever the binaries are cross-compiled with
// cargo-zigbuild; without zig the build still works, the executable just has
// no icon.

fn embed_windows_resources(description: &str) {
    use std::path::PathBuf;
    use std::process::Command;

    println!("cargo:rerun-if-changed=../../assets/icon/irkit.ico");
    println!("cargo:rerun-if-changed=../../build-support/winres.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = manifest.join("../../assets/icon/irkit.ico");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut parts: Vec<u16> = version.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    let commas = parts.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    let name = std::env::var("CARGO_PKG_NAME").unwrap();
    let exe = if name == "irkit-cli" { "irkit.exe".to_string() } else { format!("{name}.exe") };
    let rc = format!(
        r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004L
FILETYPE 0x1L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "ProductName", "irkit"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "OriginalFilename", "{exe}"
      VALUE "InternalName", "{name}"
      VALUE "LegalCopyright", "Apache-2.0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        ico = ico.display().to_string().replace('\\', "/"),
    );
    let rc_path = out.join("irkit.rc");
    let res_path = out.join("irkit.res");
    std::fs::write(&rc_path, rc).expect("writing irkit.rc");
    let zig = std::env::var("CARGO_ZIGBUILD_ZIG_PATH").unwrap_or_else(|_| "zig".into());
    let done = Command::new(&zig).arg("rc").arg("/fo").arg(&res_path).arg(&rc_path).output();
    match done {
        Ok(o) if o.status.success() => {
            // Binaries only: the resource must not end up in tests or examples twice.
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
        Ok(o) => println!(
            "cargo:warning=icon not embedded: zig rc failed: {}",
            String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("")
        ),
        Err(_) => println!("cargo:warning=icon not embedded: zig not found (build with cargo-zigbuild)"),
    }
}

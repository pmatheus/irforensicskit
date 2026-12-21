include!("../../build-support/winres.rs");

fn main() {
    // One look on every system: the same widgets on Windows, Linux and macOS.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-light".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");
    embed_windows_resources("irkit live response collector (window)");
}

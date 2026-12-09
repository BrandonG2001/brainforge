//! Build script: embeds the application icon into the Windows executable.

// Build scripts talk to Cargo by printing `cargo::` directives to stdout.
#![allow(clippy::print_stdout)]

fn main() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed=../../assets/icon.ico");
    // `CARGO_CFG_TARGET_OS` is the OS being compiled *for*, so cross-compiling to
    // Windows embeds the icon too. Linux uses the window icon and a .desktop file instead.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("../../assets/icon.ico")
            .compile()?;
    }
    Ok(())
}

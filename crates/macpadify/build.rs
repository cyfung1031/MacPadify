//! Embeds the Windows application manifest, the icon and the version information without a resource
//! compiler, so the exe also builds where there is none: asInvoker, per-monitor-v2 DPI, long paths,
//! UTF-8 code page.

#[path = "resources.rs"]
mod resources;

use std::path::Path;
use std::{env, fs};

const ICON: &str = "../../assets/macpadify.ico";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources.rs");
    println!("cargo:rerun-if-changed={ICON}");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    use embed_manifest::manifest::{DpiAwareness, ExecutionLevel};
    let manifest = embed_manifest::new_manifest("MacPadify")
        .requested_execution_level(ExecutionLevel::AsInvoker)
        .dpi_awareness(DpiAwareness::PerMonitorV2);
    embed_manifest::embed_manifest(manifest).expect("embed manifest");
    // The MSVC linkers take a .res file as it is; others would need it converted to an object.
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        embed_icon_and_version();
    }
}

fn embed_icon_and_version() {
    let number = |name: &str| -> u16 {
        let value = env::var(name).expect(name);
        value.parse().expect(name)
    };
    let version = [
        number("CARGO_PKG_VERSION_MAJOR"),
        number("CARGO_PKG_VERSION_MINOR"),
        number("CARGO_PKG_VERSION_PATCH"),
        0,
    ];
    let text = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let ico = fs::read(ICON).expect(ICON);
    let res = resources::res_file(
        &ico,
        version,
        &[
            ("CompanyName", "MacPadify"),
            // Task Manager and the UAC prompt show this one.
            ("FileDescription", "MacPadify"),
            ("FileVersion", &text),
            ("InternalName", "macpadify"),
            ("LegalCopyright", "MacPadify contributors"),
            ("OriginalFilename", "macpadify.exe"),
            ("ProductName", "MacPadify"),
            ("ProductVersion", &text),
        ],
    );
    let out = env::var_os("OUT_DIR").expect("OUT_DIR");
    let path = Path::new(&out).join("macpadify.res");
    fs::write(&path, res).expect("write macpadify.res");
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

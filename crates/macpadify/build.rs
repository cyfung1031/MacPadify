//! Embeds the Windows application manifest without a resource compiler, so cross-checks from
//! macOS work too: asInvoker, per-monitor-v2 DPI, long paths, UTF-8 code page.
//! TODO [P6]: exe icon + version info (needs rc.exe; build on Windows CI only).

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        use embed_manifest::manifest::{DpiAwareness, ExecutionLevel};
        let manifest = embed_manifest::new_manifest("MacPadify")
            .requested_execution_level(ExecutionLevel::AsInvoker)
            .dpi_awareness(DpiAwareness::PerMonitorV2);
        embed_manifest::embed_manifest(manifest).expect("embed manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}

//! Smoke test of the `macpadify-replay` binary on a recording written by mp-core's writer.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::twelve_report_recording;
use mp_core::record::{write_header, write_report, RecordHeader, FORMAT_VERSION};
use mp_core::DeviceInfo;

/// Writes the synthetic recording into `dir` and returns its path.
fn write_recording(dir: &Path) -> PathBuf {
    let path = dir.join("touch.mprec");
    let header = RecordHeader {
        mprec: FORMAT_VERSION,
        device: DeviceInfo::mock(),
        created: "2026-01-01T00:00:00Z".into(),
        note: "synthetic: three-finger tap, then a second tap".into(),
    };
    let file = std::fs::File::create(&path).expect("create recording");
    let mut w = std::io::BufWriter::new(file);
    write_header(&mut w, &header).expect("header");
    for r in &twelve_report_recording() {
        write_report(&mut w, r).expect("report");
    }
    w.flush().expect("flush");
    path
}

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_macpadify-replay"))
        .args(args)
        .output()
        .expect("run macpadify-replay")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A fresh directory under the system temp dir, removed when dropped, also when a test panics.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn info_and_run_on_a_synthetic_recording() {
    let dir = TempDir::new("macpadify-replay-smoke");
    let path = write_recording(&dir.0);
    let path_str = path.to_str().expect("utf-8 temp path");

    let settings = dir.0.join("settings.toml");
    let text = "[bindings.tap_three]\ntype = \"system\"\nname = \"copy\"\n";
    std::fs::write(&settings, text).expect("settings");
    let settings_str = settings.to_str().expect("utf-8 temp path");

    let info = cli(&["info", path_str]);
    let run = cli(&["run", path_str, "--settings", settings_str]);

    assert!(info.status.success(), "info failed: {info:?}");
    let info_out = stdout(&info);
    assert!(info_out.contains("reports  : 12"), "{info_out}");
    assert!(info_out.contains("note     : synthetic"), "{info_out}");

    assert!(run.status.success(), "run failed: {run:?}");
    let run_out = stdout(&run);
    let taps: Vec<&str> = run_out
        .lines()
        .filter(|l| l.contains("Tap { fingers: 3 }"))
        .collect();
    assert_eq!(taps.len(), 2, "{run_out}");
    assert!(taps[1].contains("215.0 ms"), "{run_out}");
    assert!(run_out.starts_with("# mode agent, 96 DPI"), "{run_out}");
    let after = std::fs::read_to_string(&settings).expect("settings");
    assert_eq!(after, text, "the settings file is only read");

    // Switched off: the agent does nothing, the raw view still shows the taps.
    std::fs::write(&settings, format!("[general]\nenabled = false\n{text}")).expect("settings");
    let off = stdout(&cli(&["run", path_str, "--settings", settings_str]));
    assert!(
        off.contains("switched off") && !off.contains("Tap {"),
        "{off}"
    );
    let raw = cli(&["run", path_str, "--settings", settings_str, "--mode", "raw"]);
    assert_eq!(stdout(&raw).matches("Tap { fingers: 3 }").count(), 2);

    // A settings file the agent would refuse is an error, not a run on defaults.
    std::fs::write(&settings, "version = 99\n").expect("settings");
    let newer = cli(&["run", path_str, "--settings", settings_str]);
    assert_eq!(newer.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&newer.stderr).contains("newer"));
}

/// MP-29: usage errors exit with 2 before any file is opened or created.
#[test]
fn usage_errors_are_reported_and_create_nothing() {
    let dir = TempDir::new("macpadify-replay-usage");
    let out = dir.0.join("out.mprec");
    let out_str = out.to_str().expect("utf-8 temp path");
    for args in [
        &["run", out_str, "--settings"][..],
        &["record", out_str, "--seconds"],
        &["record", out_str, "--seconds", "5", "--seconds", "6"],
        &["record", out_str, "--sceonds", "5"],
    ] {
        let got = cli(args);
        assert_eq!(got.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&got.stderr).contains("usage:"));
        assert!(!out.exists());
    }
}

#[test]
fn missing_file_is_reported_with_exit_status_one() {
    let out = cli(&["info", "/nonexistent/macpadify-replay-test.mprec"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!out.stderr.is_empty());
}

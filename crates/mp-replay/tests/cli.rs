//! Smoke test of the `macpadify-replay` binary on a recording written by mp-core's writer.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::twelve_report_recording;
use mp_core::record::{write_header, write_report, RecordHeader, FORMAT_VERSION};
use mp_core::DeviceInfo;

/// Writes the synthetic recording into a fresh directory and returns its path. The directory is
/// removed by the caller.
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

#[test]
fn info_and_run_on_a_synthetic_recording() {
    let dir = std::env::temp_dir().join(format!("macpadify-replay-smoke-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = write_recording(&dir);
    let path_str = path.to_str().expect("utf-8 temp path");

    let info = cli(&["info", path_str]);
    let run = cli(&["run", path_str]);
    let _ = std::fs::remove_dir_all(&dir);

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
}

#[test]
fn missing_file_is_reported_with_exit_status_one() {
    let out = cli(&["info", "/nonexistent/macpadify-replay-test.mprec"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!out.stderr.is_empty());
}

//! `--apply-elevation` for another user stops before it touches anything (WINDOWS_INTEGRATION.md
//! §6). This runs the real executable: on Windows it compares real SIDs; elsewhere there is no SID
//! to compare with, which must stop it just the same.

// The Windows release build shows a message box, which would wait for a click.
#![cfg(any(not(windows), debug_assertions))]

use std::process::Command;

/// Runs `macpadify` with `args`. Returns the exit code, the message, and whether a data folder was
/// created.
fn run(name: &str, args: &[&str]) -> (Option<i32>, String, bool) {
    let dir = std::env::temp_dir().join(format!("macpadify-{name}-{}", std::process::id()));
    assert!(!dir.exists());
    let out = Command::new(env!("CARGO_BIN_EXE_macpadify"))
        .args(args)
        .env("MACPADIFY_CONFIG_DIR", &dir)
        .output()
        .unwrap();
    let touched = dir.exists();
    let _ = std::fs::remove_dir_all(&dir);
    let message = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code(), message, touched)
}

#[test]
fn a_helper_for_another_user_changes_nothing() {
    // Not the SID of the account that runs this test.
    let args = ["--apply-elevation=on", "--for-user=S-1-5-21-1-2-3-4"];
    let (code, message, touched) = run("other-user", &args);
    assert_eq!(code, Some(3), "the agent tells it from other failures");
    assert!(message.contains("Nothing was changed"), "{message}");
    #[cfg(windows)]
    assert!(message.contains("another Windows account"), "{message}");
    assert!(!touched, "no settings and no log in the wrong data folder");
}

/// Without a valid `--for-user` the data folder may be the wrong one too.
#[test]
fn a_bad_helper_command_line_writes_no_log() {
    let (code, message, touched) = run("bad-helper", &["--apply-elevation=on"]);
    assert_eq!(code, Some(2), "{message}");
    assert!(message.contains("needs --for-user"), "{message}");
    assert!(!touched, "no log in the wrong data folder");
}

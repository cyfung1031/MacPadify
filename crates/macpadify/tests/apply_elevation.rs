//! `--apply-elevation` for another user stops before it touches anything (WINDOWS_INTEGRATION.md
//! §6). This runs the real executable: on Windows it compares real SIDs; elsewhere there is no SID
//! to compare with, which must stop it just the same.

// The Windows release build shows a message box, which would wait for a click.
#![cfg(any(not(windows), debug_assertions))]

use std::process::Command;

#[test]
fn a_helper_for_another_user_changes_nothing() {
    let dir = std::env::temp_dir().join(format!("macpadify-other-user-{}", std::process::id()));
    assert!(!dir.exists());
    let out = Command::new(env!("CARGO_BIN_EXE_macpadify"))
        // Not the SID of the account that runs this test.
        .args(["--apply-elevation=on", "--for-user=S-1-5-21-1-2-3-4"])
        .env("MACPADIFY_CONFIG_DIR", &dir)
        .output()
        .unwrap();
    let touched = dir.exists();
    let _ = std::fs::remove_dir_all(&dir);

    let message = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{message}");
    assert!(message.contains("Nothing was changed"), "{message}");
    #[cfg(windows)]
    assert!(message.contains("another Windows account"), "{message}");
    assert!(!touched, "no settings and no log in the wrong data folder");
}

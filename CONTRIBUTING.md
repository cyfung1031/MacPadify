# Contributing to MacPadify

Thanks for working on MacPadify. Read `README.md` first, then the design docs it links. The
design in `docs/` is the contract: code that changes a contract must change the doc too.

## Prerequisites

- **Rust 1.95 or newer**, the `rust-version` in the workspace `Cargo.toml`. Install with
  [rustup](https://rustup.rs). `rustfmt` and `clippy` are needed for the gates below.
- **Linux only:** `pkg-config` and `libfontconfig1-dev`. Slint's software renderer links
  fontconfig at build time. CI installs them with:
  ```bash
  sudo apt-get update && sudo apt-get install -y --no-install-recommends pkg-config libfontconfig1-dev
  ```
- **Windows targets** for the cross-check (macOS and Linux):
  ```bash
  rustup target add x86_64-pc-windows-msvc aarch64-pc-windows-msvc i686-pc-windows-msvc
  ```

macOS and Linux can build and test the pure crates and the mock platform. Windows-only code
(`crates/mp-platform/src/windows/`) is compiled only by `cargo check` for the Windows targets
locally. It is linted and tested natively on the Windows CI job. See `docs/TESTING.md`.

## Local gates

These are the commands CI runs. Run them from the repository root before you push. Every command
except `cargo fmt` uses `--locked`, so `Cargo.lock` must already match `Cargo.toml`.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo check --workspace --locked --target x86_64-pc-windows-msvc
cargo check --workspace --locked --target aarch64-pc-windows-msvc
```

CI also runs the minimum-version check on Rust 1.95, which must match `rust-version`:

```bash
rustup toolchain install 1.95
rustup run 1.95 cargo check --workspace --all-targets --locked
```

Windows CI (`windows-latest`) runs `cargo clippy`, `cargo test` and `cargo build --release -p
macpadify` with the same flags. If you changed `cfg(windows)` code, check that job's result.

Do not drop `--locked` to make a build pass. If the lock file needs an update, change it on
purpose and commit it with the dependency change.

## Phases and `todo!` markers

MacPadify is built phase by phase. `docs/ROADMAP.md` lists the phases, what each one delivers,
and its manual checks on Windows. Unfinished code is marked with a `todo!` that names its phase:

```rust
todo!("[P3] <what is missing, and where the spec is>")
```

Find the work for a phase with:

```bash
grep -rn 'todo!("\[P1\]' crates
```

When you complete a `todo!`, remove the marker. When a roadmap item lands, update
`docs/ROADMAP.md` in the same pull request.

## Commits and pull requests

- **Tests for every fix.** Add a regression test that fails without the fix and passes with it.
  Say in the pull request that you checked this.
- **Docs with contract changes.** If you change behaviour, a setting, a message, a recognizer
  threshold or a Windows integration, update the matching `docs/*.md` file and the rustdoc.
- **Commit `Cargo.lock`.** Changes to dependencies must include the updated lock file.
- **Keep the gates green.** Each pull request must pass the CI gates above.
- **Commit messages.** Use a short imperative subject. The existing history uses a
  `crate: summary` or `type(scope): summary` form, for example `mp-core: drop an idle device's
  scan base after a silence gap`.

Fill in `.github/pull_request_template.md` when you open a pull request.

## Where the design lives

| Document | Owns |
|---|---|
| `docs/ARCHITECTURE.md` | Processes, threads, crates, data flow, platform boundary, budgets |
| `docs/SETTINGS_SPEC.md` | Every user setting: default, range, macOS source, Windows strategy |
| `docs/GESTURE_ENGINE.md` | Contact pipeline, recognizers, arbitration, thresholds |
| `docs/UI_DESIGN.md` | Settings window screens and controls (`docs/ui-design.html` is the mockup) |
| `docs/WINDOWS_INTEGRATION.md` | Win32 APIs per platform trait, privileges, pipe security |
| `docs/TESTING.md` | Developing without Windows, recording and replay, acceptance per crate |
| `docs/ROADMAP.md` | Fill order and done criteria for each phase |
| `references/` | How Windows, the touchpad hardware, macOS and prior projects behave |

Items marked **VERIFY** in the design docs must be confirmed on real Windows hardware before you
rely on them.

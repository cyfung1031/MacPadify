## Summary

<!-- What changes and why. Link the ROADMAP item or issue, if there is one. -->

## Tests

<!-- New or changed tests. For a fix, name the regression test and say it failed before the fix. -->

## Docs

<!-- Which docs/*.md, rustdoc or README sections changed. Write "None needed" only if no behaviour or contract changed. -->

## Checklist

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `cargo test --workspace --locked`
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`
- [ ] `cargo check --workspace --locked --target x86_64-pc-windows-msvc`
- [ ] `cargo check --workspace --locked --target aarch64-pc-windows-msvc`
- [ ] Rust 1.95 check passes (`cargo check --workspace --all-targets --locked`)
- [ ] Tests added for every fix
- [ ] `docs/` and rustdoc updated for any contract change
- [ ] `Cargo.lock` committed and up to date
- [ ] `docs/ROADMAP.md` updated if a phase item landed

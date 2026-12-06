# References

How the systems and projects MacPadify depends on actually behave. Read the relevant file
before implementing or changing the matching part of MacPadify: most touchpad bugs come from a
wrong assumption about Windows or about the device, not from our own logic.

| File | Covers | Read before touching |
|---|---|---|
| [windows-precision-touchpad.md](windows-precision-touchpad.md) | Precision Touchpad HID reports, Raw Input API, hybrid reporting, units | `mp-platform/src/windows/rawinput.rs`, `mp-core/src/assembler.rs` |
| [windows-input-injection.md](windows-input-injection.md) | `SendInput`, low-level mouse hook, UIPI, wheel and button rules | `windows/sendinput.rs`, `windows/hook.rs`, `mp-actions` |
| [windows-touchpad-settings.md](windows-touchpad-settings.md) | Windows' own touchpad settings (SPI and registry) and gestures we must switch off | `windows/system_touchpad.rs`, `mp-config/src/system_plan.rs` |
| [windows-startup-and-elevation.md](windows-startup-and-elevation.md) | Run key, Task Scheduler, UAC, `uiAccess`, single instance | `windows/autostart.rs`, `windows/elevation.rs`, `windows/instance.rs` |
| [macos-trackpad.md](macos-trackpad.md) | The macOS behaviour we imitate: settings panes, gestures, three-finger drag | `mp-engine`, `mp-config/src/schema.rs`, `docs/SETTINGS_SPEC.md` |
| [threefingerdragonwindows.md](threefingerdragonwindows.md) | The prior Windows project this design learned from: how it works, its limits, what we changed | `mp-engine/src/recognizers/drag.rs`, `mp-actions/src/transfer.rs` |
| [libinput-three-finger-drag.md](libinput-three-finger-drag.md) | Linux libinput's three-finger drag rules (second opinion on edge cases) | `mp-engine/src/recognizers/drag.rs` |

## Rules for this folder

- **Describe, don't copy.** Explain behaviour, constants and algorithms in prose, tables or
  math. Never paste source code from another project into this folder or into `crates/`.
  MacPadify's code is written from these descriptions and our own specs in `docs/`.
- **Cite the source** (URL) for every external fact, and the date it was checked.
- **Mark uncertainty.** Anything not yet confirmed on real Windows hardware is tagged
  **VERIFY**, matching the convention in `docs/WINDOWS_INTEGRATION.md`. When a VERIFY item
  is settled, update the reference *and* the doc that depends on it in the same change.
- **Licences.** ThreeFingerDragOnWindows is MIT (© 2022 Clément Grennerat). Because we do not
  copy its code, no notice is required; we credit it in the top-level README anyway.

Sources were last checked on 2026-12-06.

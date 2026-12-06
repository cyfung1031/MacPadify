# Windows' own touchpad settings

Windows keeps processing Precision Touchpad input while MacPadify runs, so every gesture both
of us handle would fire twice. MacPadify therefore turns specific Windows behaviours off and
restores them later (`mp-config::system_plan`, `docs/WINDOWS_INTEGRATION.md` §4–5).

Sources (checked 2026-12-06):
- `SystemParametersInfoW` (`SPI_GETTOUCHPADPARAMETERS`): https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow
- ThreeFingerDragOnWindows README (manual steps it asks users to do): https://github.com/ClementGre/ThreeFingerDragOnWindows

## 1. `SPI_GETTOUCHPADPARAMETERS` / `SPI_SETTOUCHPADPARAMETERS`

- Values `0x00AE` / `0x00AF`. Microsoft documents them as available **starting with
  Windows 11, version 24H2** (our earlier note said 22H2; the documentation says 24H2).
- `pvParam` points to a `TOUCHPAD_PARAMETERS` structure whose `versionNumber` field must be
  set by the caller to the structure version in use.
- The structure carries user settings (tap, tap-and-drag, two-finger tap, right-click zone,
  pan, zoom, scroll direction, sensitivity, cursor speed, keep active with a mouse, haptic
  feedback and click force) and capability flags. Field list as used by our code:
  `docs/WINDOWS_INTEGRATION.md` §4.
- Not covered by SPI: three- and four-finger swipe and tap gestures.

## 2. Registry: `HKCU\Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad`

Per-user DWORD values written by the Settings app. The ones MacPadify needs because SPI does
not cover them: `ThreeFingerSlideEnabled`, `ThreeFingerTapEnabled`,
`FourFingerSlideEnabled`, `FourFingerTapEnabled`. Older builds (no SPI) also keep tap, pan,
zoom, scroll direction, right-click zone, tap-and-drag, cursor speed, sensitivity and
"leave on with mouse" here.

**VERIFY on hardware before relying on it:**
- the exact meaning of each value of the `*Slide*` and `*Tap*` keys (0 is "nothing"; other
  values select Windows' presets such as switching apps/desktops or opening search);
- whether a registry write takes effect immediately, after `WM_SETTINGCHANGE`, or only after
  sign-out (the Settings app also notifies the touchpad service, which a plain registry write
  does not);
- behaviour on Windows 10 vs Windows 11.

These values are undocumented by Microsoft; treat the registry path as an implementation
detail that can change between Windows releases and detect failures instead of assuming.

## 3. Conflicts users hit without MacPadify managing them

ThreeFingerDragOnWindows' README tells users to switch off, by hand, Windows'
"Tap twice and drag to multi-select" and every three-finger swipe gesture; otherwise Windows
switches apps or desktops while the user drags. MacPadify automates exactly that
(`general.manage_windows_gestures`) and records the originals first
(`windows-originals.toml`) so it can restore them on exit or `--restore-windows`.

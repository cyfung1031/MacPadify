# Alpha testing guide

For people trying a MacPadify test build on a Windows 10 or 11 laptop with a Precision
Touchpad. Thank you: what you report decides what the first real release can promise.

## What this build does

- **Three-finger drag** (move windows, select text, drag files) is the feature under test.
- Four fingers left and right move the desktops, which follow the fingers on Windows 11. Other three- and
  four-finger swipes and taps start Windows actions, such as Task View.
- Windows keeps doing the pointer, two-finger scrolling and pinch zoom by default. MacPadify's own
  engines can be chosen under **Fine tuning**.
- Also in: smart zoom, Look up (a three-finger tap shows what the word under the pointer means),
  Launchpad and Show Desktop (thumb pinch), rotate, the three-finger click, force click, the
  bottom-left right-click corner, drag lock, strict palm rejection, actions of your own and per app.
- While it runs, MacPadify turns off the Windows gestures that would clash with it (for example
  Windows' own three-finger swipes) and puts them back when you quit.

## Before you start

1. Keep a USB or Bluetooth mouse at hand, in case the touchpad stops behaving.
2. Download the zip for your PC from the pre-release: `windows-x64` (Intel or AMD),
   `windows-arm64` (Snapdragon) or `windows-x86` (32-bit Windows only). Check it against the `.sha256` file:
   `Get-FileHash .\macpadify-*.zip` in PowerShell.
3. Unzip it into a folder of its own, for example `C:\Tools\MacPadify`. For a fully portable
   test, create an empty `MacPadifyData` folder next to `macpadify.exe`; settings and logs then
   stay in that folder instead of `%APPDATA%\MacPadify`.
4. Unless the release notes say that the exe is code-signed, Windows SmartScreen warns on the first start. Choose
   **More info**, then **Run anyway**.

## First run

1. Start `macpadify.exe`. A tray icon appears and the window asks what MacPadify should do. Choose **Three-finger
   drag only** to begin with little, or **Full Mac-style trackpad**. **General → Features** changes it later.
2. In **General**, turn **Launch at login** off for the first sessions. Turn it on later to
   test autostart.
3. To get a detailed log for a report, set **General → Diagnostics → Log level** to **Debug** (or start it
   from PowerShell with `$env:MACPADIFY_LOG = "debug"; .\macpadify.exe`; the environment
   variable wins over the setting).

## If something goes wrong

Use a mouse if needed, then in PowerShell in the MacPadify folder:

```powershell
.\macpadify.exe --restore-windows   # stop MacPadify and put back Windows' touchpad settings
.\macpadify.exe --uninstall         # the same, and remove launch at login
```

Run them as the user who uses MacPadify, not with another account's password.

- A mouse button that seems stuck: press and release that button on the touchpad or the mouse.
  Then please report it, with the log.
- Pause gestures from the tray menu, or with **Ctrl+Alt+Shift+T**.
- Going back to an older build: first run `--restore-windows` with the **newer** `macpadify.exe`, check that
  `windows-originals.toml` is gone from the data folder, and only then start the older one, which may not read
  a file the newer one wrote. If restoring fails, keep the file, the log and the newer build, and try again.
- Removing MacPadify: run `--uninstall`, then delete the folder (and
  `%APPDATA%\MacPadify` if you did not use `MacPadifyData`). If other Windows accounts use the same folder,
  run `--uninstall` in each of them first: `MacPadifyData` may hold the only copy of another account's
  original touchpad settings. Do not delete it while `windows-originals.toml` is there.

## What to test

Tick what works, and describe what does not. Each item is worth testing with MacPadify freshly
started and after some use.

**Three-finger drag**
- [ ] Drag a window by its title bar; release; the window stays where you dropped it.
- [ ] Select text in a browser and in Notepad.
- [ ] Drag a file in Explorer to another folder.
- [ ] Lift all three fingers and put three back down at once: within the release delay
      (**Dragging → Keep holding after lifting fingers**) the drag continues; after it, the item
      is dropped.
- [ ] Drag inside MacPadify's own settings window.
- [ ] While dragging, lift two fingers and keep one down for a few seconds: the item stays held.
      Put the two back and go on. Then lift two and finish the drag with the one finger.
- [ ] Drop something, then point somewhere else with one finger at once: the item stays put.
- [ ] Select text, lift, and press Ctrl+C at once: the text is copied.
- [ ] Start a drag as fast as you can, many times, left and right: the pointer never jumps.
- [ ] Drag with your fingers close together: the pointer does not shake.
- [ ] Scroll with two fingers and let your palm or thumb touch the pad: nothing is dragged.
- [ ] **General → Features → Three-finger drag only**: three fingers drag, and taps, scrolling and four-finger
      swipes are as they were before MacPadify.
- [ ] Bluetooth touchpad, if you have one: a long drag is never dropped.

- [ ] **Dragging style → Double-tap and drag**, then the same with drag lock: with the lock, lifting the finger
      does not drop the item; a tap does.

**First start and features**
- [ ] The first start asks what MacPadify should do. Before you answer, Windows' own gestures all still work.
- [ ] Close the window without choosing: the three-finger drag works and nothing else has changed.
- [ ] Switch between the presets under **General → Features**. Each time a group is turned off, Windows does that
      part again as before; if that takes a sign-out, the row says so.

**Gestures** (with **Full Mac-style trackpad**)
- [ ] Pointer movement, two-finger scrolling and pinch zoom in a browser work as before (Windows does them).
- [ ] Tap to click, and a two-finger tap for the context menu. The menu comes a moment later than before,
      because MacPadify waits for the second tap of smart zoom. Is that delay acceptable?
- [ ] **Smart zoom**: double-tap with two fingers in a browser. It zooms in at the pointer, the next
      time back out, and no menu opens. The same in Word.
- [ ] **Look up**: tap a word with three fingers. A small window beside it says what it means (needs the
      internet; the meanings are in English). Typing still goes to the app. A click elsewhere or Esc closes it.
- [ ] **App Exposé**: open three windows of one app and swipe down with four fingers. Only those windows show,
      side by side. A click, or the arrow keys and Enter, brings one forward; the same swipe or Esc closes them.
      It has the keyboard at once: the arrow keys work without a click first.
- [ ] **Desktops**: with two or more desktops, swipe left and right with four fingers.
  - The next desktop comes in with your fingers, in the same direction as on a Mac.
  - Stop half-way, go back and lift: you stay where you were.
  - A short, quick flick is enough. Several in a row each count once.
  - Break a swipe off by putting a fifth finger down: you stay where you were.
  - Does it move as far as your fingers do? Say if it runs ahead or lags.
  - With a second monitor, if you have one, and with a full-screen video or game.
- [ ] Right after the first start, before any sign-out: every four-finger swipe does one thing.
- [ ] **Mission Control**: swipe up with four fingers. Task View opens in one go. Without lifting, go back down:
      it closes. Then up, lift, and down: it closes too.
- [ ] Drag with three fingers and let your thumb touch the pad, before and during the drag: the desktop stays.
- [ ] End MacPadify in Task Manager with everything switched on: within a few seconds two-finger scrolling and
      the two-finger right-click work as before MacPadify.
- [ ] Set the dragging style to **Double-tap and drag** and pick three fingers for these swipes: they work with
      three fingers as well.
- [ ] Swipe in from the right edge with two fingers: notifications open. Scrolling near the edge does not do it.
- [ ] Pinch with the thumb and three fingers: Start opens. Spread them: the desktop shows.
- [ ] Turn **Rotate** on and give it a shortcut under **Actions**, such as one that turns a picture. Rotate two
      fingers both ways. It is off, and without an action, until you do.
- [ ] Secondary click in the bottom right corner, then in the bottom left one.
- [ ] Nothing happens that you did not mean: rest your palm, type, and scroll fast for a few minutes.

**Mac-style feel** (under **Point & Click** and **Scroll & Zoom**; each is a choice of its own)
- [ ] **Pointer feel → Mac-style**: slow movement is precise, fast movement crosses the screen, and the pointer
      never stops or jumps. Say how it compares with a Mac if you have one.
- [ ] **Scrolling feel → Mac-style**: scrolling follows the fingers, runs on after a flick and stops when you touch
      the pad. Try a browser, Explorer and Office. A two-finger swipe goes back a page, and pinch zoom works
      as before, without scrolling along.
- [ ] **Pinch feel → MacPadify**: say which of the two you like better.
- [ ] Set all three back to **Windows**: everything is as before.

**Actions, apps and the window**
- [ ] Give a gesture a shortcut of your own with **Record**, and another one a program to start.
- [ ] Add a rule for an app under **General**: turn gestures off there, or change one. Other apps keep theirs.
- [ ] **Try it**: the live touchpad shows your fingers, and the log names each gesture.
- [ ] Change the language. Tell us about wrong or odd wording: no native speaker has read the translations.
- [ ] Use Windows' dark theme and 150 % or 200 % scaling: everything is readable and nothing is cut off.
- [ ] If your touchpad has haptic feedback: click pressure, intensity and force click.

**Safety**
- [ ] Pause and resume from the tray and the hotkey.
- [ ] Quit from the tray: Windows' own three-finger gestures come back.
- [ ] Lock the screen (Win+L) in the middle of a drag; unlock: no button is stuck.
- [ ] Sleep and wake the laptop; MacPadify keeps working.
- [ ] Unplug or disable the touchpad (Device Manager) mid-drag, then re-enable it.
- [ ] Focus an elevated window (Task Manager) during a drag, lift your fingers, then click
      elsewhere: no button is stuck.
- [ ] Sign out and back in with **Launch at login** on: MacPadify starts by itself.
- [ ] **Work with administrator apps** on: MacPadify restarts after one prompt, and dragging works in
      Task Manager. Off again: it does not. Cancel the prompt: the switch goes back.
- [ ] As a standard user, turn **Work with administrator apps** on and enter an administrator's password:
      a message says that another account approved it, one MacPadify keeps running, and the switch goes back
      when the message is closed, or after 20 s. The log gives the reason.
- [ ] As an administrator with Windows' **Administrator protection** on, do the same: the same message, and one
      MacPadify keeps running.
- [ ] As a standard user, quit MacPadify, set `work_with_admin_apps = true` in `settings.toml` and start it:
      the switch is on and says that it is not in effect. Turn it off: there is no prompt, and it stays off.
- [ ] As a standard user, start PowerShell with **Run as administrator** and an administrator's password, and
      run `macpadify.exe --restore-windows` there: a message says that nothing was changed. From a normal
      PowerShell it works.
- [ ] With a `MacPadifyData` folder that two accounts can write: start MacPadify in the first, switch users
      without quitting it, and start it in the second. Its window says that the saved originals belong to
      another account, and `windows-originals.toml` stays as it was. The same when MacPadify is off in both and
      is turned on in the first, then in the second. `--uninstall` in the second removes its **Launch at
      login** entry and leaves the file.
- [ ] With **Work with administrator apps** on, quit MacPadify, move its folder, start it there without
      administrator rights and turn the switch off: there is a prompt, and afterwards Task Scheduler has no
      `\MacPadify\Logon`.
- [ ] With two touchpads: click with the second one during a drag on the first; the drag holds. Again, but
      switch the primary mouse button in Windows' settings during the drag: after the drag no button is stuck.
- [ ] Move the MacPadify folder and start it there: **Launch at login** still works, from the new place.
- [ ] With two other entries under MacPadify's name (a `Run` value and a `\MacPadify\Logon` task):
      General asks about each one separately, and one answer changes only that one.
- [ ] Unplug the touchpad while recording a gesture: the status line says that it was disconnected.

## What to report

Open an issue with:

- Laptop model, touchpad maker if known, and the Windows version (`winver`).
- The pre-release tag and whether you used x64 or arm64.
- What you did, what you expected and what happened.
- For a gesture that misbehaves, a recording of it: **General → Diagnostics → Record a
  gesture**, do the gesture, then **Stop and save**. The file goes to the `recordings` folder
  next to `logs`. It holds only touchpad finger positions, which lets us replay your gesture
  exactly.
- The log: **General → Diagnostics → Logs → Open folder**, then `agent.log` (and
  `agent.1.log`), in `MacPadifyData` or `%APPDATA%\MacPadify`.
  A crash also leaves its last lines there. MacPadify never records what you type, so logs hold
  no typed text (while a drag waits for your fingers to return it checks *whether* a key was
  pressed, not which, so that it can let go of the button); they can contain app names, folder paths and settings.

# Fluent strings for the settings window (`macpadify --settings`). TODO [P6]: load these instead of the English
# literals in ui/panes/*.slint and vm.rs. Keys mirror setting keys (UI_DESIGN.md §8).

point_click-tap_to_click-title = Tap to click
point_click-tap_to_click-subtitle = Tap with one finger

warn-moved-to-four-fingers-drag = Set to four fingers because Three finger drag uses three.
warn-pages-two-fingers-drag = Set to two fingers because Three finger drag uses three.
warn-pages-conflict-desktops = Three-finger horizontal swipes switch desktops.
warn-binding-shadowed = Another gesture uses this finger count and direction, so this action never runs.
warn-zoom-macpadify-pinch = Windows pinch zoom is off because the MacPadify scroll engine owns pinch.
warn-windows-pending = Windows' touchpad settings are not all changed yet. MacPadify keeps trying.
warn-windows-signout = Sign out of Windows and in again if a gesture still does what Windows set: some touchpad changes only take effect then.
warn-autostart-pending = The entry that starts MacPadify at sign-in could not be fully changed. MacPadify keeps trying; an entry made with administrator rights can only be removed with them.
warn-autostart-conflict = Something else starts at sign-in under MacPadify's name, so MacPadify left it alone.
warn-hook-missing = Not in effect: Windows did not let MacPadify watch the mouse, so Windows keeps doing this itself. MacPadify keeps trying.
warn-hotkey-invalid = Not used: a shortcut needs exactly one key besides Ctrl, Alt, Shift and Win.
warn-hotkey-taken = Another program already uses this shortcut. The previous one still works.
warn-hotkey-failed = Windows did not accept this shortcut yet. MacPadify keeps trying.
warn-admin-not-running = Not in effect: MacPadify runs without administrator rights. Switch this off and on again.
warn-admin-still-running = MacPadify still runs with administrator rights. To drop them, quit it from the tray and start it again.
warn-settings-reset = Settings file was unreadable and has been reset.
warn-settings-unwritable = Settings can't be saved in the data folder. Changes last until MacPadify quits.
warn-settings-unreadable = The settings file can't be read, so MacPadify is off and changes nothing in Windows.
warn-settings-damaged = The settings file is damaged and could not be backed up, so MacPadify is off and changes nothing in Windows. The file is unchanged. Delete old settings.toml.bad files in the data folder, then try again.
warn-settings-moved = The settings file was damaged and is kept as settings.toml.bad, but a new one can't be written. MacPadify is off and changes nothing in Windows.
warn-settings-newer = The settings were saved by a newer MacPadify, so this one is off and changes nothing in Windows. The file is unchanged.
err-settings-save = Couldn't save settings: { $detail }
err-windows-originals = The saved Windows touchpad originals need attention: { $detail }
err-engine-recovered = The gesture engine hit a problem and restarted. Gestures in progress were cancelled.
err-protocol-mismatch = The settings window and MacPadify are different versions. Restart MacPadify.
err-elevation = Couldn't restart MacPadify as administrator: { $detail }
err-not-implemented = This isn't available in this version of MacPadify yet.
err-recording = Couldn't record: { $detail }
err-open-folder = Couldn't open the folder: { $detail }
err-settings-unresponsive = The settings window stopped responding and was closed.
err-settings-open = A settings window is already open.

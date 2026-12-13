# Fluent strings for the settings window (`macpadify --settings`). TODO [P6]: load these instead of the English
# literals in ui/panes/*.slint and vm.rs. Keys mirror setting keys (UI_DESIGN.md §8).

point_click-tap_to_click-title = Tap to click
point_click-tap_to_click-subtitle = Tap with one finger

warn-moved-to-four-fingers-drag = Set to four fingers because Three finger drag uses three.
warn-pages-two-fingers-drag = Set to two fingers because Three finger drag uses three.
warn-pages-conflict-desktops = Three-finger horizontal swipes switch desktops.
warn-binding-shadowed = Another gesture uses this finger count and direction, so this action never runs.
warn-zoom-macpadify-pinch = Windows pinch zoom is off because the MacPadify scroll engine owns pinch.
warn-settings-reset = Settings file was unreadable and has been reset.
warn-settings-unwritable = Settings can't be saved in the data folder. Changes last until MacPadify quits.
warn-settings-unreadable = Settings file can't be read. Using default settings.
warn-settings-newer = Settings were saved by a newer MacPadify. Using default settings; the file is unchanged.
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

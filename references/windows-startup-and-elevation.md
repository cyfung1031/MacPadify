# Startup, elevation and single instance on Windows

Sources (checked 2026-12-06):
- How UAC works (integrity levels, UIPI, `uiAccess`): https://learn.microsoft.com/en-us/windows/security/application-security/application-control/user-account-control/how-it-works
- Task Scheduler: https://learn.microsoft.com/en-us/windows/win32/taskschd/task-scheduler-start-page
- `SendInput` (UIPI note): https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput

## 1. Why elevation matters

Under UIPI a process cannot send input to, or hook input of, windows running at a higher
integrity level. A gesture tool running as a normal user therefore does nothing while an
elevated window (Task Manager, an admin terminal, an installer, a UAC-launched app) has focus,
and gives no error. Ways out:

| Option | Effect | Cost |
|---|---|---|
| Run elevated | Works everywhere | Needs a UAC prompt at each start unless launched by an elevated scheduled task |
| `uiAccess="true"` in the manifest | Can drive higher-integrity UI without being elevated | Binary must be Authenticode-signed **and** installed in a protected location (e.g. Program Files); not possible for a portable exe |
| Stay non-elevated | Simple | Gestures silently fail over elevated windows |

MacPadify's portable exe uses option 1 as an opt-in ("Work with administrator apps"); a signed,
installed `uiAccess` edition is a possible later product (`docs/WINDOWS_INTEGRATION.md` §6).

## 2. Autostart mechanisms

- **Run key** (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, one string value with the
  quoted exe path and arguments): per user, no admin rights, starts non-elevated after logon.
  An elevated program listed here still gets a UAC prompt, so it is not a way to start elevated.
- **Scheduled task** with a logon trigger and "run with highest privileges": starts elevated at
  logon **without a UAC prompt**. Creating it requires being elevated once. ThreeFingerDragOnWindows
  configured its task with: highest run level, logon trigger, interactive token, no execution
  time limit, allowed on battery and not stopped when switching to battery, not stopped on
  idle end, high priority. Those settings are the ones that matter for an always-on input tool:
  the defaults (stop after 3 days, don't start on battery) would kill or skip the agent.
  The same task can be started on demand (`IRegisteredTask::Run`) to get an elevated instance
  later without a prompt.
- **MSIX StartupTask**: only for packaged apps. Not used by MacPadify (portable, unpackaged).

Portable-exe pitfall: the registered path goes stale when the user moves the exe. Compare the
registered command with the running exe's path at startup and re-register when they differ.

## 3. Changing elevation from a non-elevated process

Creating or deleting the elevated task needs admin rights. Launch the same exe elevated with
`ShellExecuteExW` and the `runas` verb plus an argument that names the one action to perform
(MacPadify: `--apply-elevation=on|off`). ThreeFingerDragOnWindows instead shipped a second
"Elevator" exe and passed the pending action through its settings file, which leaves stale
state behind if the elevated step is cancelled.

## 4. Single instance

A named mutex in the session namespace (`Local\…`) plus the user's SID in the name gives one
agent per user per session. A second launch hands its request (for example "open settings")
to the first over IPC and exits. If an elevated instance starts while a non-elevated one runs,
the elevated one asks the old one to quit and takes over; never kill the process, because the
old instance must first release held mouse buttons and restore Windows settings.

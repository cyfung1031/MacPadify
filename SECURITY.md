# Security Policy

## Supported versions

MacPadify is pre-1.0. Only the latest commit on `main` receives security fixes. There are no
backports to older commits or releases.

## Reporting a vulnerability

Please do not open a public issue, pull request or discussion for a security problem.

Report it privately with GitHub's **Report a vulnerability** button, on the repository's
**Security** tab. This is GitHub private vulnerability reporting, and the report is visible only
to the maintainers until they publish an advisory.

If the button is not shown, private reporting is not enabled on this repository yet. In that case,
open a regular issue that only asks for a private contact channel for a security report. Do not
put any details of the vulnerability in that issue. A maintainer will reply in the issue with a
private channel, on a best-effort basis.

Response times are best effort. We will try to acknowledge a report and keep you informed, but
there is no fixed service-level commitment.

## Scope

MacPadify runs with the privileges of the logged-in user, and optionally elevated. The Windows
integration is built phase by phase (see `docs/ROADMAP.md`). The areas below are in scope as they
are designed in `docs/` and as they land.

- **Input hook.** The low-level mouse hook (`WH_MOUSE_LL`, `crates/mp-platform/src/windows/hook.rs`)
  that suppresses and replaces OS mouse events, and the rule that ignores events MacPadify
  itself injects.
- **Elevation.** The UAC prompt used to relaunch with `--apply-elevation`, the elevated logon
  Scheduled Task, and autostart registration.
- **IPC pipe.** The named pipe `\\.\pipe\MacPadify-<SID>-<session>`, its security descriptor
  (SDDL), the handshake and its error budgets, and the size caps and schema validation applied to
  messages from the settings window.
- **Settings and data files.** Parsing of `settings.toml` and the portable `MacPadifyData` folder,
  including the rule that the agent only launches `Action::Launch` entries already present in
  saved settings, and `windows-originals.toml`, which records Windows values to restore.
- **Restoring Windows settings.** Any path that changes Windows touchpad settings or fails to
  restore them (`--restore-windows`, `--uninstall`, orderly shutdown).

Out of scope:

- Vulnerabilities in Windows, in the touchpad driver or hardware, or in third-party dependencies.
  Please report those to their maintainers. Tell us too if MacPadify's use of them makes the
  problem worse.
- Attacks that need code execution or administrator rights on the machine already. MacPadify
  does not claim to protect against them.
- Social engineering, denial of service by local resource exhaustion, and missing hardening with
  no demonstrated impact.

## What to include

A report is most useful when it includes:

- the affected commit or version, and the Windows version and architecture (x64 or ARM64);
- the component involved (from the scope list above);
- steps to reproduce, or a proof of concept;
- the impact you expect, and what privileges an attacker needs;
- any logs, with personal data removed. `logs/agent.log` and `settings.toml` can contain file
  paths and app names.

Please test only against your own machine and installation, and do not access other people's
data.

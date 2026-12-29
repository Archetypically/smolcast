---
id: 044
slug: first-run-setup-in-the-portable-exe
author: archetypically
status: resolved
created: 2026-12-21
updated: 2026-12-21
tags: [release, packaging, install, updates]
---

# The portable exe offers a styled first-run setup; a zip stays portable

## Decision

smolcast stays one portable exe. Its first start by the user (no settings or
state yet, no `smolcast.portable` marker beside it, not the Store package)
opens a setup window drawn in the palette's own language that copies the exe
to `%LOCALAPPDATA%\Programs\smolcast` (or a folder the user picks), adds a
Start menu shortcut (and a desktop one if asked), a per-user Uninstall entry
under `HKEY_CURRENT_USER`, and the start-at-sign-in choice, then starts the
installed copy. "Run without installing" writes the marker and runs where it
is. The Uninstall entry runs `smolcast.exe --uninstall`, a matching window
that removes only what setup added. Releases ship two downloads of the same
exe: `smolcast-<version>-x86_64.exe` (setup on first run, and still the
updater's asset) and `smolcast-<version>-x86_64-portable.zip` (the exe beside
the marker). Plan §16 holds the contract.

## Context

The user (2026-12-21) asked for an installer that follows the usual Windows
flow but looks like smolcast, then refined it: the app should stay portable,
with a first-time setup that feels like an install and puts the exe in a
well-known place; and both a portable and an installer download. Updates swap
the exe in place wherever it runs (decision 019), so a fixed location is not
what makes updates work; it is what keeps the sign-in Run entry and shortcuts
from pointing into Downloads, and what gives smolcast a Start entry and an
uninstaller.

## Alternatives considered

- Inno Setup, NSIS or WiX with custom art (rejected: their pages are Win32
  dialogs, so "our styling" reduces to a banner bitmap and colors; a second
  toolchain in CI; and the installed exe would still be the same portable
  exe).
- A separate `smolcast-setup.exe` that embeds the app (rejected: two
  binaries to build, sign and test, a download twice the size, and the
  updater would still replace only `smolcast.exe`).
- MSIX for everyone (rejected: needs a signed package outside the Store,
  decision 034 is not approved yet, and the Store already ships one,
  decision 040).
- A setup view inside the palette's own window (rejected: the palette is a
  hidden, always-on-top, taskbar-less window with tray and hotkeys; winit
  allows one event loop per process, so setup runs in its own window and
  hands over to the build it installed, as the updater's relaunch does).
- Choosing the mode from the file name (rejected: renaming the file would
  change behavior silently; a marker file is visible and survives updates).

## Rationale

One exe keeps every test, the smoke test included, covering every download.
Setup needs no admin rights because it writes only under the user's profile
(or a folder they choose), and everything it adds is something Settings >
Apps and the Start menu already understand. The marker makes portability a
fact about a folder, not a build, so the in-place updater (decision 019)
keeps a portable copy portable and an installed one installed.

## Consequences

- A copy that has run before (its config or local state folder exists) is
  never interrupted by setup after it updates. `smolcast.exe --setup`
  offers it on purpose, once the running copy has quit.
- Uninstall that keeps settings leaves an `uninstalled` marker in
  `%LOCALAPPDATA%\smolcast`, so the next download offers setup again.
- Uninstall ends other running copies of the installed exe
  (`TerminateProcess`; state files are replaced atomically, §10.5), and the
  exe deletes itself after the window closes through a hidden PowerShell
  that waits for the process to exit. Without admin rights there is no
  delete-on-reboot. The folder goes only if setup created it and it is
  empty, and the Uninstall entry goes last, so a failed uninstall can be
  run again.
- The installed copy refreshes the Uninstall entry's version and size on
  each start, since updates replace the exe without setup.
- `tests/setup.rs` drives the whole flow on CI's disposable desktop and
  saves a picture of each page in both themes (artifact `setup-screens`).
- Not code-signed yet (decision 034): SmartScreen may still warn about the
  first download, installer or zip alike.

---
id: 047
slug: run-as-administrator-on-request
author: archetypically
status: resolved
created: 2026-12-29
updated: 2026-12-29
tags: [launcher, elevation, shell]
---

# Run as Administrator is offered only where Windows can do it

## Decision

A program's right-click menu starts with "Run as Administrator"
(Ctrl+Shift+Enter). It launches that one entry with the shell's `runas`
verb, so Windows shows its own prompt. smolcast stays unelevated and never
asks for elevation on its own. The item appears only on entries Windows can
start elevated.

## Context

The user asked for it in issue 50. "Automatic elevation" stays out of scope
(`projectbrief.md`): this is one launch the user asks for by name. Entries
come from several sources, and a `runas` launch of a document, a folder or a
Store app fails with `ERROR_NO_ASSOCIATION`.

## Alternatives considered

- Show the item on every row and report the failure (rejected: most Store
  apps, documents and web links would offer something that never works).
- Ask each entry's shell context menu for a `runas` verb (rejected: it loads
  third-party shell extensions into smolcast for every shortcut).
- Read each package's manifest to tell desktop apps from Store apps
  (rejected: `System.AppUserModel.HostEnvironment` is on the AppsFolder item
  the scan already holds).
- Cover scripts (left out: they run without a window from a built argument
  list, and `runas` takes one command line, so they need their own quoting).
- Elevate smolcast itself (rejected: everything it launches would be
  elevated, and paste-back and the clipboard would run with rights they do
  not need).

## Rationale

The shell's own "Run as administrator" matched these rules for all 162 Start
Menu shortcuts and 6 packaged apps on CI's Windows Server 2025 runner. The
extensions are the types with a `runas` key in the registry. Ctrl+Shift+Enter
is what the Start menu uses.

## Consequences

- `LaunchSpec::can_elevate` decides (plan §6.7); the scan sets it for
  shortcuts and packaged apps.
- `HostEnvironment` is not documented by Microsoft. An unknown value hides
  the item, and the ordinary launch still works.
- Declining the prompt shows no notice, also for a program that asks for
  administrator rights on an ordinary launch.
- Scripts, quicklinks, commands and system actions have no such item.

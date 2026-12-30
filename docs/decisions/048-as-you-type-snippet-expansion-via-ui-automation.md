---
id: 048
slug: as-you-type-snippet-expansion-via-ui-automation
author: archetypically
status: resolved
created: 2026-12-30
updated: 2026-12-30
tags: [snippets, input, privacy]
---

# Expand snippets as you type through UI Automation

## Decision

Add opt-in as-you-type snippet expansion (`snippet_expansion = false` by
default) driven by Windows UI Automation (`IUIAutomation`) rather than a
low-level keyboard hook. Expand only in a built-in list of supported apps
(never password managers, terminals, or smolcast itself), with
`snippet_expansion_disabled_apps` to turn off individual apps.

## Context

Decision 009 shipped palette snippets first and deferred as-you-type expansion
because `WH_KEYBOARD_LL` sees every keystroke in every unelevated app (including
password fields), has to reconstruct dead keys, layouts and IME composition, and
triggers keylogger heuristics in antivirus products on unsigned binaries.

Windows UI Automation exposes the text before the caret in editable controls
without hooking the keyboard. When `snippet_expansion` is off or no snippet has
an expandable keyword, no watcher thread or UIA handler is created.

## Alternatives considered

- **`WH_KEYBOARD_LL` keyboard hook** (rejected: sees every keystroke including
  password fields, breaks on layouts/dead keys/IME, Windows silently removes
  slow hooks, and antivirus keylogger rules flag unsigned exes).
- **Raw Input (`WM_INPUT`)** (rejected: still sees every keystroke globally and
  triggers similar keylogger alerts on unsigned exes).
- **Global UIA `TextChanged` on the Desktop root** (rejected: forces every
  running application to materialize its accessibility tree).

## Rationale

Attaching UIA `Text_TextChanged` and `Text_TextSelectionChanged` handlers only
to the currently focused editable, non-password control inside supported apps
keeps unsupported apps untouched, lets the target app handle layouts, dead keys
and IME composition, and uses zero CPU when idle. Incremental-typing checks and
a post-expansion cooldown prevent pastes, Backspace, Ctrl+Z undo and recursive
expansions from firing.

Matching rules:
- Keywords must be 2–32 printable non-whitespace ASCII characters; case matters.
  (1-character and non-ASCII keywords remain valid for palette search.)
- Alphanumeric-leading keywords require a non-alphanumeric boundary before them
  (`sig` never expands inside `design`); punctuation-leading keywords (`;sig`)
  expand anywhere.
- Keywords with no longer prefix expand immediately; keywords that begin a
  longer keyword (`;s` vs `;sig`) wait for a trailing space, tab or ASCII
  punctuation that does not extend a longer keyword, keeping the delimiter.
- Single-line snippets type via `SendInput` (`KEYEVENTF_UNICODE`), leaving the
  clipboard untouched. Multi-line snippets write CRLF text through the clipboard
  worker (with smolcast's self-write marker) and inject Ctrl+V so line breaks
  cannot submit chat messages.
- Snippet text stays literal (no placeholders).

## Consequences

- Updates `docs/systemPatterns.md` §10.6 and §12.6 (Tier 2 now specifies UI
  Automation instead of `WH_KEYBOARD_LL`).
- Updates `docs/projectbrief.md` ("Zero CPU while hidden" holds while expansion
  is off or nobody is typing).
- Updates `website/public/privacy.html` (and `privacy.md`), `README.md`, the
  home page FAQ and `website/scripts/compare.jsonnet`.
- Follows decision 009; Search Snippets in the palette remains the fallback for
  unsupported apps such as terminals.

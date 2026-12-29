---
id: 045
slug: footer-logo-mark
author: archetypically
status: resolved
created: 2026-12-29
updated: 2026-12-29
tags: [design]
---

# Show the bare "s." mark in the main view's footer

## Decision

The main view's footer leads with the bare `"s."` logo mark (`16 × 12` points,
left-aligned to the 16-point gutter) instead of the word `"smolcast"`, with the
letter in the theme's text color and the full stop in the theme's accent. Sub-views
keep their text title.

## Context

Issue #46 proposed replacing `"smolcast"` in the main view's footer with the
logo, leaving open whether to use the full dark squircle app icon (`assets/smolcast.ico`)
or only the `"s."` mark. smolcast supports five independent themes (Default,
Claude, Slate, Sage, Mono) in light, dark, and high-contrast variants, each with
its own accent color.

## Alternatives considered

- Full app icon squircle (rejected: its dark tile blends into the dark footer and
  its fixed `#FF6363` dot clashes with the Claude, Slate, Sage and Mono accents).
- Pre-rendered static bitmap mask in `assets/` (rejected: `Cargo.toml` only
  enables BMP in `image`, and a fixed bitmap blurs when scaled to arbitrary DPIs).

## Rationale

Rasterizing the exact cubic Bézier contour of `<g id="mark">` from
`assets/smolcast.svg` in pure Rust (`src/core/logo.rs`) into two alpha masks
(`letter` and `dot`) needs no new crate or binary asset, lands on whole device
pixels at every 25% Windows scale from 100% to 300% (`16×12` pt gives `16×12`,
`20×15`, `24×18`, `28×21`, `32×24`, `36×27`, `40×30`, `48×36` px), and adapts
immediately when the theme, appearance or high-contrast mode changes. The mark
is also narrower than `"smolcast"`, leaving more space beside it for the
`"hotkey conflict"` message.

## Consequences

- `src/core/logo.rs` embeds `<g id="mark">` geometry from `assets/smolcast.svg`;
  update it alongside `website/public/app.js`, `website/public/404.html`,
  `website/media/film.js` and `website/public/stipple.svg` if the logo changes.
- `theme::footer_logo` caches both alpha textures per pixel size in `ctx.data`,
  tints them with `ui.visuals().text_color()` and `theme::accent(ui)`, and
  labels the slot `"smolcast"` via `egui::WidgetInfo` (`Role::Image`).
- `docs/DESIGN.md` includes the footer mark's full stop among the accent's uses
  and updates the footer layout description.
- The website palette, `404.html` and the demo film source use the matching
  inline SVG (`role="img"`, `aria-label="smolcast"`).

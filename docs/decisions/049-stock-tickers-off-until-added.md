---
id: 049
slug: stock-tickers-off-until-added
author: archetypically
status: resolved
created: 2026-12-30
updated: 2026-12-30
tags: [network, privacy, tickers, design]
---

# Show stock ticker cards from Yahoo Finance, off until the user adds a symbol

## Decision

Stock tickers are configured as a list of symbols (`tickers` in `[settings]`,
edited under Settings > General) and shown as compact cards in the root card
area above Favorites/Suggestions while the query is empty, sharing the 3-card
limit with Weather (decision 046). There is no separate on/off switch: with no
symbols set, smolcast makes no price request and shows no ticker card. Quotes
come from Yahoo Finance's `v8/finance/chart` endpoint (`query1`, then `query2`)
over WinHTTP with `smolcast/<version>` as the user agent, refreshed on summon
when at least 60 seconds old and never while hidden.

## Context

Issue #45 asked for stock ticker cards over the empty root list, companion to
weather (decision 046). The project brief keeps the core network-free except
for the daily update check, weather (once a city is added), and stock tickers
(once a symbol is added). The user chose Yahoo Finance's undocumented chart
endpoint on 2026-12-30 and accepted its risks, requiring that it answer
smolcast's own user agent and stay easy to swap later.

## Alternatives considered

- Finnhub or Twelve Data (rejected: both require every user to register for and
  paste a personal API key; kept as future drop-in replacements if Yahoo stops
  answering).
- Stooq CSV downloads (rejected: end-of-day only, low daily quota, requires a
  CAPTCHA-obtained key).
- Spoofing a desktop browser user agent (rejected: smolcast sends
  `smolcast/<version>`; verified on 2026-12-30 that Yahoo's `v8/finance/chart`
  returns HTTP 200 to `smolcast/1.0.0-rc.2`).
- Green and red change colors (rejected: `DESIGN.md` reserves color for
  warnings, errors and the accent; `+`/`-` signs in the normal text color keep
  the palette quiet).
- Cryptocurrency quotes from a second provider like Coinbase (rejected: adds a
  second company to the privacy policy).
- Inline `$AAPL` search quotes (rejected: would make network requests before
  the user adds a ticker).

## Rationale

Yahoo Finance's `v8/finance/chart` needs no account or API key, covers global
equities, and answers smolcast's own user agent. Isolating the URL construction
and JSON parsing in `core::tickers` makes switching providers a single-module
change if Yahoo's endpoint changes or throttles. Sharing the existing 2-row
card slot with Weather (up to 3 cards total, navigated with Left/Right when row
0 is selected) keeps the palette's height unchanged. Persisting the last quotes
in `tickers.json` lets offline or rate-limited summons show the last price with
its age without blocking.

## Consequences

- `projectbrief.md` marks stock tickers as implemented as the third exception
  to the network-free core. Plan §18 holds the contract.
- Because Yahoo Finance's endpoint is undocumented and has no stability
  guarantee, failures keep the last cached price with its age and never block
  or delay the palette.
- Removing the last ticker removes the cards, deletes `tickers.json`, and stops
  all price requests.
- The Microsoft Store build shows stock tickers too once the user adds one.
- The privacy page, README, SECURITY.md and `llms.txt` name Yahoo Finance and
  state that it receives the followed symbols and the user's IP address.

---
id: 046
slug: weather-off-until-a-city-is-added
author: archetypically
status: resolved
created: 2026-12-29
updated: 2026-12-29
tags: [network, privacy, weather, design]
---

# Show weather from Open-Meteo, off until the user adds a city

## Decision

The "Weather" command searches for a city and shows its forecast, and a card
with the current weather leads the empty root list while a city is set. There
is no on/off setting: the city is the switch. Without one smolcast makes no
weather request. With one it asks Open-Meteo for a forecast when the palette is
summoned and the last forecast is at least 15 minutes old, and never while the
palette is hidden.

## Context

Issue #44 asked for weather like Switchblade's. The project brief kept the core
network-free apart from the update check (decision 019), and the privacy page
promised one request a day. The user allowed weather and stock tickers as two
more exceptions, off until a city or a ticker is added (2026-12-29).

## Alternatives considered

- Finding the city from the IP address, as Switchblade does (rejected: it sends
  a request, and a location, before the user has asked for anything).
- A second provider when Open-Meteo fails, as Switchblade does with wttr.in
  (rejected: a second company sees the location, and two answers have to be
  merged. The last forecast is kept and says how old it is).
- Searching for cities on each keystroke (rejected: it sends half-typed text,
  and a search by mistake cannot be taken back. Enter sends it).
- An animated sky behind the forecast (rejected: DESIGN.md allows no looping
  motion, and it would keep the palette drawing).
- A `weather` switch in `[settings]` beside the city (rejected: two settings
  for one fact. Removing the city turns weather off and deletes the forecast).
- A worker thread that refreshes in the background (rejected: requests while
  hidden, for a forecast nobody is looking at).

## Rationale

Open-Meteo needs no key and no account, covers the world with one API, and has
the city search as well, so one company sees one thing: the city's coordinates
and the user's IP address. Its free API is for non-commercial use, which its
terms describe as apps without subscriptions or advertising, and its data is
CC BY 4.0. Asking on summon keeps "zero CPU while hidden" and keeps the request
tied to the user's action. A cached forecast shows at once on the next start.

Metric values are always asked for and converted for display, so changing units
needs no request. The unit follows Windows' region until the user picks one.

## Consequences

- `projectbrief.md` lists weather as the second exception to the network-free
  core. Stock tickers (issue #45) are the third, not built yet. Plan §17 holds
  the contract.
- Open-Meteo's licence asks for a link beside its data, so "Weather data by
  Open-Meteo.com" stays on the card, the forecast and the city search.
- Selling smolcast, a subscription or ads would need Open-Meteo's paid plan.
  Its terms name voluntary donations as non-commercial.
- The free limits (10,000 requests a day, 5,000 an hour, 600 a minute) are
  counted by IP address and by application, and Open-Meteo may block an app
  that goes over. smolcast asks at most every 15 minutes, or every 2 minutes
  after a failure, and says so when it is refused.
- The Microsoft Store build shows weather too. Decision 040's "makes no
  request of its own" now holds until a city is added.
- `list::card` and `Launcher::set_card` hold one card over the empty list.
  Tickers can share that row or replace the single command with a list.
- The privacy page, README and `llms.txt` say what is sent and when. Keep them
  in step with §17.

# smolcast collects nothing.

Your stuff stays on your PC. The app makes one request a day, an update check you can switch off. It asks for weather or stock prices only if you add a city or a ticker. This site uses Google Analytics to count visits.

Updated 30 Dec 2026.

- **0** Accounts, trackers, telemetry or crash reports sent
- **1** Request a day: the update check, with an off switch. Weather and tickers are off until you add one
- **0** Analytics on the app (the website uses Google Analytics)

## A few files and a folder, all yours

Everything lives in your own Windows profile. Delete the two `smolcast` folders and it’s gone.

- `%APPDATA%\smolcast\config.toml`: Your settings, scripts, snippets, quicklinks, stock tickers and weather city
- `%APPDATA%\smolcast\favorites.json`: The results you pinned
- `%APPDATA%\smolcast\hidden.json`: The results you hid
- `%LOCALAPPDATA%\smolcast\usage.json`: What you open and when, so results rank well
- `%LOCALAPPDATA%\smolcast\clipboard\`: smolcast’s own clipboard history, encrypted (below)
- `%LOCALAPPDATA%\smolcast\update.json`: When it last checked, and any version you skipped
- `%LOCALAPPDATA%\smolcast\weather.json`: Only with a city: its last forecast. Removing the city deletes it
- `%LOCALAPPDATA%\smolcast\tickers.json`: Only with tickers: their last quotes. Removing the last ticker deletes it
- `%LOCALAPPDATA%\smolcast\crash.log`: Only after a crash: the version, Windows build and error. Kept small, never sent

That crash log is the only log. When something fails, the notice names the operation and an error code, never what you copied or typed.

## What leaves, and when

### The update check

Automatic, once a day

Asks `api.github.com` for smolcast’s latest release. It sends smolcast’s version and nothing about you. GitHub sees your IP, as with any visit ([GitHub’s privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)). Updates install only when you say so.

Off switch: **Check GitHub for a new version once a day** in settings, or `check_for_updates = false`.

### Weather

Off until you add a city

Searching for a city sends what you typed to `open-meteo.com` when you press Enter. Once you add one, opening the palette asks for its forecast if the last one is 15 minutes old. That sends the city’s coordinates and smolcast’s version. smolcast never looks up where you are. Open-Meteo sees your IP and keeps request logs for 90 days ([Open-Meteo’s terms and privacy](https://open-meteo.com/en/terms)).

Off switch: **Remove City** in the Weather view.

### Stock tickers

Off until you add a symbol

Adding a symbol in settings checks it against Yahoo Finance (`query1.finance.yahoo.com`, falling back to `query2.finance.yahoo.com`). Once saved, opening the palette asks Yahoo Finance for each shown symbol’s price when the last quote is over 60 seconds old. That sends the symbols you follow, smolcast’s version and your IP address ([Yahoo’s privacy policy](https://legal.yahoo.com/us/en/yahoo/privacy/index.html)). Nothing runs while the palette is hidden.

Off switch: remove every ticker in **Settings > General > Stock tickers**.

### Only when you ask

You’re in control

- **Web searches and quicklinks** open in your browser when you pick them. That site gets your query.
- **File search** asks the Windows Search index on your PC. No index of its own.
- **Scripts** run the programs you set up, as you.
- **Report a Bug** opens a new GitHub issue in your browser with smolcast’s version and your Windows build. The crash log goes in only if you tick it, and nothing is posted until you submit.

### Clipboard history

Encrypted, on your PC

- Windows clipboard history (`Win`+`V`) on? smolcast just shows it and keeps no copy.
- Otherwise it keeps its own: 100 items by default, encrypted so only your Windows account can read them. `clipboard_persist = false` keeps it in memory; `clipboard_capture = false` keeps nothing; `clipboard_max_age_days` forgets items after that many days.
- Skips anything an app marks as private, the flag password managers can set on what they copy. It can’t spot an unmarked password.

### Snippet expansion

Off by default, in memory only

When you turn on **Expand snippet keywords as you type**, smolcast reads up to 64 characters before the caret in supported apps through Windows UI Automation (never a keyboard hook) to spot a snippet’s keyword. It skips password fields, password managers, terminals, smolcast itself and any app you disable. That text stays in memory only while matching and never reaches a file, the crash log or the network.

Off switch: **Expand snippet keywords as you type** in settings, or `snippet_expansion = false`. Turning it off stops watching at once.

## Google Analytics on this website only

### Google Analytics

This website loads Google Analytics (Google tag, gtag.js), which counts visits and may set cookies and send your IP address and page views to Google. Its advertising features (Google signals and ad personalization) are off. The app never loads it. Everything else on a page comes from this site. Light or dark is remembered in your browser's local storage and never leaves it.

### Hosting and downloads

Cloudflare Pages serves the site, so Cloudflare handles each request, including your IP and user agent ([Cloudflare’s privacy policy](https://www.cloudflare.com/privacypolicy/)). Google Analytics is on; see above. Downloads come from GitHub.

## Changes and contact

Last updated 30 December 2026. Every earlier version is in [the project’s history](https://github.com/Archetypically/smolcast/commits/main/website/public/privacy.html), and since smolcast is open source, you can check all of this against [its code](https://github.com/Archetypically/smolcast).

Questions? Open an issue on [GitHub](https://github.com/Archetypically/smolcast/issues) or reach Evan Lee through [evanlee.engineer](https://evanlee.engineer).

---

The markdown version of https://smolcast.evanlee.engineer/privacy

# Changelog

All notable changes to the iZone CLI project.

**Author:** Rufus Shrestha
**License:** MIT

## [1.10.5] - 2026-12-10

### Removed
- The weather section in `izone status` (added in 1.10.4). Use `izone weather` for the weather.

## [1.10.4] - 2026-12-10

### Added
- `izone status` shows the weather below the solar section: the same as `izone weather` (now, the
  next 6 hours, today and tomorrow). Only when a weather location is set; a short time limit, with
  one line if the weather service doesn't answer.

## [1.10.3] - 2026-12-10

### Fixed
- Controller discovery on computers whose firewall blocks incoming connections (e.g. macOS
  "Block all incoming connections"): replies to the broadcast are dropped there. If the broadcast
  gets no answer, izone now asks each address of the local network directly (paced, with a time
  limit, a second pass if needed); the broadcast is still tried first and is unchanged elsewhere.
  `just up`'s Python fallback does the same.
- Discovery could hang indefinitely on macOS when sending to addresses with no device; sends now
  have a time limit.
- `just uninstall` on macOS: `realpath: illegal option -- m`. The cargo-install check now works
  on macOS and Linux, so izone is removed with `cargo uninstall` as intended.

## [1.10.2] - 2026-12-06

### Added
- `izone status` shows the solar box under the aircon status when an inverter is set (a quick read:
  if the inverter doesn't answer within about 2 seconds, one line says so). `izone pv` / `izone
  solar` are unchanged.

### Fixed
- Changing the target temperature of a zone that isn't in Climate mode (e.g. a closed zone)
  turned it on: the controller switches a zone to Climate whenever its setpoint is set. The web UI
  and `izone zone <name> set-setpoint` now put the zone's mode back afterwards, so the target is
  only saved for when the zone is next in Climate (the CLI says so).

## [1.10.1] - 2026-12-05

### Added
- With metrics on, `izone web` loads the last 30 minutes of readings from the database at startup
  (in the background), so zone trends show at once after a restart instead of after about 5
  minutes. If the database is down, the history starts empty as before.

### Changed
- A steady zone trend (→) is shown with a green arrow.
- Faster Docker rebuilds: the Dockerfile caches cargo's downloaded crates and build output between
  builds (BuildKit cache mounts), so `just up` after a code change recompiles only izone (about
  12 s here, instead of every dependency). `docker builder prune` clears the cache.

## [1.10.0] - 2026-12-05

### Added
- Zone cards in the web UI show each zone's trend under its temperature: ↓ cooling or ↑ warming
  in °C per hour, or → steady (under 0.2 °C an hour), from the last 15 minutes of readings.
  Nothing is shown until there are enough readings (about 5 minutes after `izone web` starts).

### Changed
- "Energy per day" is replaced by two charts, each with 7-day trends: **Energy use per day** (the
  home's total use as one bar, split into from solar and imported from the grid) and **Grid per
  day** (import above the line, export below).
- "Bought" and "Sold" are now "Import from grid" and "Export to grid".
- The **Each zone** section is open by default (still at the end).

## [1.9.1] - 2026-12-05

### Fixed
- **Controller following** and **Time as control zone** had no data on a database that got an
  early version of schema 4 (its `aircon_5m` summary had no control zone). Schema version 5
  rebuilds that summary from the readings when needed and re-applies version 4's setup; it runs
  on every upgrade path.
- Estimated aircon energy showed 0 kWh (and efficiency nothing) when there was no baseline, i.e.
  izone hadn't yet seen the aircon off. It's now unknown, the charts say why, and a day with less
  than an hour of aircon-off time uses the previous 7 days' baseline.
- Daily efficiency points sat at midnight, outside short ranges ("Data outside time range"): each
  day's dot is now at its midday, kept inside the range shown.

## [1.9.0] - 2026-12-05

### Added
- Redesigned dashboards. iZone: "Now" tiles with sparklines (inside, outside, aircon mode,
  setpoint, fan, solar, home use, grid); "Today" (energy, self-sufficiency, solar used at home,
  aircon hours, warmest vs coolest zone and the difference); Comfort (zones now beside all zones
  and outside over time, aircon mode and fan over time, zone damper settings over time);
  Temperatures, Energy and Weather charts. Weather charts look back an hour so short ranges
  still show a line. iZone
  service gains summary tiles (uptime, requests, failed requests, response time, memory, errors).
- Consistent colours: fixed colours for solar, home use, grid and sold; one temperature scale
  (blue cool, grey comfortable 21–24 °C, red warm); UV index colours; green/amber/red only for
  good/warning/bad.
- An **Each zone** section at the end of the iZone dashboard (collapsed; click it to open): one
  chart per zone (temperature and setpoint), three to a row, for every zone with a sensor; new
  zones appear by themselves.
- `contrib/grafana/dashboards.py` generates the dashboards; `just dashboards` runs it.
- An **Efficiency** section: aircon efficiency (°C·h held per estimated kWh, cooling and heating),
  estimated aircon energy per day, energy efficiency (self-sufficiency, solar used at home) and
  the coil temperature difference, each per day with a 7-day trend on the same chart. Cooling or
  heating is read from the supply air (more than 1 °C colder or warmer than the room), so Auto
  mode counts correctly. Schema version 4 (applied automatically): an `aircon_5m` summary and
  `izone_efficiency_daily(from, to, time zone)`.
- **Controller following** and **Time as control zone**: which zone the controller followed over
  time (iZone's control zone, `CtrlZone`; blue while the aircon ran, grey while it was off), and
  each zone's share of the aircon's running time as the control zone, busiest first.
  `izone_control_zone`, `izone_control_share` and `izone_zone_names` in the database.

### Fixed
- Weather was recorded every 20 minutes instead of 10: the collector checked just before the
  10-minute cache expired and skipped a round. It now checks every minute (a cache lookup) and
  fetches as soon as the cache is due.
- `just up` could create new database passwords for an existing metrics database (its folder is
  readable only by the database, so it looked empty), locking izone and Grafana out. `.env` is
  now the source of truth: `just up` and `just fresh` set the database passwords from it on every
  start (inside the container; the passwords never appear on a command line), and create
  Grafana's read-only user if it's missing.

## [1.8.0] - 2026-12-05

### Added
- Grafana dashboards, provisioned from `contrib/grafana/provisioning/dashboards/`: **iZone**
  (temperatures, zones, aircon, solar, energy and aircon hours per day, weather; Grafana's home
  page) and **iZone service** (requests, response times, CPU, memory, commands, errors).
- Summaries for fast charts over years (schema version 3, applied automatically): 5-minute and
  hourly continuous aggregates of the system, zones and solar, and hourly weather, kept up to
  date by TimescaleDB, plus `izone_*_series` and `izone_daily` functions that pick the right one
  for the range shown. Existing readings are summarised on upgrade; raw readings are kept.
- A **Dashboard** button in the web UI (chart icon) that opens Grafana: same host, port 3000 by
  default (`GRAFANA_PORT`); `IZONE_GRAFANA_URL` / `grafana_url` to change it, `off` to hide it.
  `GET /api/dashboard` (open) tells the page where.
- Grafana dashboards can be viewed without signing in (read-only, like the web UI); editing
  needs the admin login. `GRAFANA_ANONYMOUS=false` in `.env` turns this off.
- `izone web` saves its time zone in the database, for "per day" figures. `just up` saves this
  computer's time zone as `TZ` in `.env`.

## [1.7.0] - 2026-12-05

### Added
- Background collector in `izone web`: the controller every 30 s, solar every 10 s, weather
  every 10 minutes, with no web page open. Uses the same caches and one-at-a-time locks as the
  pages; rows are marked `source = collector` (page refreshes: `web`). A controller that stops
  answering is reported once, and again when it recovers.
- Process and container stats every minute in a new `process_stats` table: uptime, CPU time,
  memory, threads, open files, and the cgroup's CPU, memory and memory limit (the container's,
  in Docker). Existing databases get the table automatically (schema version 2).
- A 30-minute in-memory history of system, zone, solar and outside readings with trends
  (least-squares °C/h, needing 3+ readings over 5+ minutes), for the automation; works without
  the database. `GET /api/history` shows the latest values and 15-minute trends.

## [1.6.5] - 2026-12-05

### Changed
- Zone names also match the start of any word in the name, so `izone zone den` finds a zone
  called "Kid's Den" and `din` finds "Lounge/Dining". Order: exact name, start of the name,
  start of a word; several zones matching at the same step is never guessed.
- An unknown zone name is reported as typed (it was shown lowercased).
- When a name matches several zones, or setup finds several places or inverters, a menu lets you
  choose: ↑/↓ to move, type a number to jump to it, Enter to choose, Esc to cancel. In scripts
  the matches are listed instead. (Uses the `crossterm` library to read keys.)
- `CONFIG.md` rewritten for how configuration works now: nothing built in, first-run setup and
  `izone discover`, environment variables, and all config keys (`izone_ip`, `solar_ip`,
  `weather_location`, `metrics_url`). It still described the removed default address and called
  `IZONE_IP` a future enhancement.

## [1.6.4] - 2026-12-05

### Changed
- Zone names come from the controller (read live, a few milliseconds), not a list built into
  the program. Pick a zone by its name (any case; spaces and punctuation ignored; a unique start
  of a name is enough) or its number. Renames made anywhere work straight away, and `izone zone`
  shows every zone the controller has. An unknown name lists the controller's zones.
- Zone names are tidied for display in the CLI and web UI (the stored name isn't changed):
  `_` and `-` become spaces and each word, and each part after a `/`, starts with a capital,
  e.g. `master_bed` -> Master Bed, `spare-room` -> Spare Room, `lounge/dining` ->
  Lounge/Dining. The rest is kept as stored ("TV Room", "Sam's Den").
- `izone zone <zone> temp` reads "Temperature in Spare Room: 24.3°C" (was "Spare Room Room
  Temperature").

### Removed
- The built-in zone name list in `src/constants.rs` (and the need to edit it and rebuild).

## [1.6.3] - 2026-12-05

### Fixed
- Weather location by postcode (e.g. `2000`): looked up with OpenStreetMap in your country
  (Open-Meteo has no Australian postcodes, so it showed places overseas whose postcodes merely
  started with those digits). Only exact postcode matches are shown.

## [1.6.2] - 2026-12-05

### Added
- One-time setup: the first time the CLI runs at a terminal with no controller address set, it
  finds the controller and solar inverter (with a spinner; up to a couple of seconds each) and
  asks for the weather location, then runs the command. If a search finds nothing, it asks for
  the address; every step can be skipped. `izone setup` runs it again any time.

### Changed
- `izone solar` and `izone weather` no longer search or prompt on every run when they aren't set
  up; they say to run `izone setup` (or set the address/location directly).
- `just uninstall` keeps the build output (`target/`), so reinstalling is quick; `just clean`
  still removes it.

## [1.6.1] - 2026-12-05

### Changed
- CLI first run, when no controller or inverter address is set: the search happens before any
  output, with a spinner at a terminal ("Searching for your iZone controller on the network…
  please wait"), then one result line ("✓ Found iZone controller at … (saved to …)") and the
  command's normal output. If nothing answers, it asks for the address (checking it can be
  reached first); `izone solar` lets you pick when several inverters answer. In scripts there's
  no spinner or prompt.
- `izone solar` no longer searches for the controller just to pick the network to scan.
- The web UI runs in Docker (`just up`); `izone web` still runs it in the foreground.

### Removed
- `izone web install-service` and `contrib/izone-web.service` (running the web UI as a local
  systemd service). `izone web uninstall` and `just uninstall` still remove a service installed
  by an older version.

## [1.6.0] - 2026-12-05

### Added
- Metrics: `izone web` records AC system and zone readings, solar readings, weather (with the
  forecast), every change made, every web request, errors and the automation switch in
  PostgreSQL/TimescaleDB, for Grafana. Optional (`IZONE_METRICS_URL` / `metrics_url`); the CLI
  never connects to a database; passwords are never recorded.
- Writes never hold anything up: a background writer saves batches about once a second; if the
  database is down, rows wait in a spool (up to 100 MB) and are sent when it's back.
- With TimescaleDB: time-series tables, compression after 7 days, web request logs kept 90 days.
- Docker Compose runs TimescaleDB (files in `data/postgres`, set with `IZONE_DATA_DIR`) and
  Grafana (port 3000, read-only database user, data source set up from the repo).
- `just`: creates the database passwords in `.env` once; `just grafana`, `just backup-metrics`,
  `just delete-metrics`.
- Finding devices automatically: `izone discover` finds the iZone controller (network broadcast)
  and Fronius inverter (asks each address on the local network for the Solar API version).
  - With no controller address configured, izone finds it once and saves it to
    `~/.config/izone/config.toml`.
  - `izone web` finds the inverter at startup when none is set and uses it if exactly one
    answers; Settings has "Find on network". `izone solar` searches on its first run too.
  - The first `just up` finds the controller and creates all passwords without asking anything,
    and shows the Grafana login once at the end.
- No built-in addresses: the default controller address and the solar inverter
  suggestion are gone. Both are found on the network; if the
  controller can't be found, commands that need it say where to set it, and the web UI starts
  anyway and shows that message. A config file with other settings but no `izone_ip` gets the
  found address added at the top, keeping its other settings.
- `just install`: builds and installs `izone` to `~/.cargo/bin` (`cargo install`) or `~/.local/bin`,
  whichever is on PATH; otherwise offers `/usr/local/bin` and asks before using sudo. Warns if
  another `izone` would run first.
- `just uninstall`: removes everything izone installed (containers, images, volumes, the systemd
  service, `~/.config/izone`, caches, build output, every installed `izone`, asking before any
  sudo), and keeps the metrics (`data/`, and `.env` while metrics exist). It used to be the same
  as `just clean`.
- Web UI: an Automation master switch on the Climate tab (off by default, saved, recorded; it
  never affects data gathering). The rules engine comes later; until then nothing acts on it.

### Fixed
- `just configure` no longer rewrites `.env` from scratch (it would have dropped the database
  passwords), and `just clean` keeps `.env` while metrics data exists.
- The Docker build no longer sends `.env` (or `data/`) to the build context.
- `just clean` removes the containers even when `.env` has no database passwords (Compose
  needs them in the file, not to remove containers).

## [1.5.0] - 2026-12-05

### Changed
- Web UI: only the **Settings** tab is password-protected. Everything else (climate,
  weather, solar, zones, schedules, "Mark as cleaned") is open without signing in.
- Settings asks for the password every time it's opened; leaving the tab locks it again.
  The password is kept in the browser's memory only while Settings is open and checked by
  the server on each Settings request. The first time, Settings asks you to choose one.
- The weather location, the solar inverter address and the password itself are now set in
  Settings. The Climate cards point there when weather or solar isn't set up yet (solar
  still suggests the `solar` tool's default address).
- The Settings tab still shows the weather, solar and password sections when the controller
  can't be reached.
- After any change (a button, a setting), the page re-reads the current tab about a second
  later in the background, so it shows what the controller actually did, including knock-on
  effects. Taps in a row are merged; it waits while a dialog, dropdown or text box is in use.
- Solar updates every 5 s (was every 15 s) and only the solar card is redrawn; weather also
  redraws only its own card. These background updates don't flash the progress bar.
- The regular refresh no longer redraws the page while a dropdown (e.g. the sleep timer) is open.

### Removed
- Signing in, signing out, sessions and the session cookie (and the 7-day session lifetime).

## [1.4.1] - 2026-12-05

### Fixed
- Weather offline: plain messages ("Couldn't reach the weather service; check the internet
  connection") instead of raw network errors, and the card keeps the last forecast for up
  to 3 hours, marked "offline, forecast from …", instead of disappearing.
- Inverter not answering: the solar card keeps the last reading for up to 10 minutes,
  marked "Not updating · last reading …", then explains the problem.
- A weather location set by place name in the config file, not yet looked up, is now
  looked up one request at a time, so being offline can't tie up the web server.
- Web UI: requests time out after 20 s (no endless spinner), and a weather or solar card
  that can't be drawn shows a note instead of breaking the Climate tab.

## [1.4.0] - 2026-12-05

### Added
- Web UI: solar card on the Climate tab with live data from a Fronius inverter (Solar API
  v1, read directly from the inverter): production, home use, grid import/export, battery,
  energy today, self-consumption and autonomy.
- When no inverter is set, the card shows "Solar not configured" with an address box,
  suggesting the `solar` tool's default address. The address is tested before it's
  saved. `solar_ip` in the config file or `IZONE_SOLAR_IP` sets (and locks) it.
- CLI: `izone solar` (`pv`) with `--watch`, `set-address` and `clear-address`. The first
  run in a terminal asks for the address, with that default address as the answer.

## [1.3.0] - 2026-12-05

### Added
- Local weather: current temperature, feels-like, UV index, humidity and wind, the next
  hours, and today/tomorrow (min–max, UV, chance of rain, sunrise/sunset), from Open-Meteo
  (free, no API key).
  - CLI: `izone weather` (`w`), `--hours`, `set-location`, `clear-location`.
  - Web UI: weather card at the top of the Climate tab, with a location picker and a
    temperature trend curve under the next hours (hover an hour to highlight it).
- The weather location is set by hand once (the controller doesn't move): on first run you
  type a suburb or town and pick from the closest matches, ranked with places in your own
  country and time zone first. It's never guessed from the IP address (wrong on a VPN).
  `weather_location` in the config file or `IZONE_WEATHER_LOCATION` sets (and locks) it;
  `"off"` turns weather off.
- `just fresh`: start over in Docker (removes the container and its data volume, then
  rebuilds and starts), after asking to confirm.

### Changed
- Web UI: buttons rise on hover and press in when clicked.

## [1.2.0] - 2026-12-04

### Changed
- Web UI: no built-in default password. On first run (or after `izone web reset-password`)
  the web UI asks the first visitor to choose a password and signs them in. The server log
  warns while no password is set and the server is reachable from the network.
- `izone web reset-password` now removes the password instead of restoring a default.
- `just up` no longer asks for a password or edits `src/web_auth.rs`.
- Web UI sign-in sessions last 7 days again (was 1 year).

### Removed
- `izone web hash-password` and `DEFAULT_PASSWORD_HASH` (and the `just password` task).

## [1.1.5] - 2026-11-05

### Changed
- `izone status` reads warnings with a single request again (no re-checks), so it returns
  immediately. It shows the controller's current value; the web UI still ignores flickering warnings.

## [1.1.4] - 2026-11-04

### Changed
- Web UI sign-in sessions last 1 year (was 7 days). They still end when the server restarts,
  the password changes or is reset, or you sign out.

## [1.1.3] - 2026-11-04

### Changed
- Web UI: signing in (and the forced password change) always opens the Climate home page.
- Web UI: clicking the iZone logo goes to the Climate home page.

## [1.1.2] - 2026-11-04

### Changed
- Airflow locks are respected: when "Airflow lock" (min and max) or "Minimum airflow lock" is on,
  the web UI greys out the locked sliders with a note, the web server rejects the change, and
  `zone <name> set-min-air` / `set-max-air` refuse with the command to unlock first.

## [1.1.1] - 2026-11-04

### Changed
- Web UI: zones are listed alphabetically (left to right), including in the schedule editor.

## [1.1.0] - 2026-11-03

### Added
- `izone web`: web UI (default http://localhost:8080) for system power/mode/fan/setpoint/sleep timer,
  zones (mode, setpoint, airflow, rename), schedules (times, days, AC mode/fan, per-zone settings, clear)
  and installer settings. Works on phones; light/dark/system theme toggle.
- Sign-in: built-in default password stored only as a salted Argon2id hash (`izone web hash-password`);
  forced password change on first sign-in; 5 failed attempts lock an address for 15 minutes
  (20 across all addresses lock everyone); HttpOnly/SameSite=Strict session cookies.
- Changed password stored as an Argon2id hash encrypted with AES-256-GCM; key in macOS Keychain,
  Windows Credential Manager, or a 0600 key file on Linux. No sudo needed.
- `izone web reset-password`, `izone web install-service` (systemd user service, Linux),
  `izone web uninstall` (removes the service, stored password, key and empty folders).
- Dockerfile and docker-compose.yml (non-root, read-only filesystem, data volume); `justfile`
  (`just up` prompts for anything missing; `just clean` removes everything).
- `IZONE_IP` environment variable overrides the config file.
- `izone status` shows warnings and the filter reminder period.

### Changed
- Warnings that flicker on and off (seen on some controllers while the wall controller shows none)
  are not reported as warnings: the web UI requires 30 s of consistent reports; `izone status`
  re-checks and shows "Intermittent" for mixed readings.
- The "Top" fan speed is offered only for 4-speed or variable-speed fans; `izone fan top` warns otherwise.

## [1.0.6] - 2026-11-03

### Fixed
- `fav delete` failed with `{ERROR}` on an already-disabled schedule: the controller rejects
  `SchedEnable` for a schedule that isn't set up, so the disable step is now skipped when not needed
- `fav disable` on an already-disabled schedule reports that instead of sending a command
- `-i` after `status`/`enable`/`disable`/`delete` works again

### Changed
- `fav delete` also clears the schedule's name (to empty) and only sends the steps needed,
  reporting each one; a schedule that's already clear is reported without prompting
- Schedule index can be given positionally, like zones: `izone fav 6 delete`, `izone fav delete 6`,
  `izone fav 3` (conflicting indexes are rejected)
- Rejected commands show the command sent: `the iZone controller rejected the command {...}`

## [1.0.5] - 2026-11-03

### Added
- Zones can be given by controller index as well as name: `izone zone 1 off`,
  `izone fav -i 3 set-zones 1:3:2350 0:2:2300`
- `zone sum` shows an IDX column; `izone zone <name>` shows the zone's index
- `izone fav -i <n> delete` (alias `clear`): disables a schedule and removes its times and days,
  after a `[y/N]` confirmation (`-y` to skip; refuses without a terminal unless `-y`)
- `-v` can be given anywhere in the command

### Changed
- Unknown-zone errors list zones as `index=name`

## [1.0.4] - 2026-11-03

### Changed
- `zone sum` shows a MIN AIR column instead of DAMPER. The controller's damper position
  (`DmpPos`) isn't a live reading on all systems (it reported a fixed 50% for every zone,
  including closed ones), so the summary now shows the min/max airflow settings side by side.

## [1.0.3] - 2026-11-03

### Added
- Read-only default actions when no action is given:
  - `izone zone` → zone summary; `izone zone <name>` → that zone's status
  - `izone fav` → all schedules; `izone fav -i <n>` → that schedule's status
  - `izone mode` → current mode; `izone fan` → current fan speed
- Help is still available via `-h` / `--help` / `izone help <command>`

## [1.0.2] - 2026-11-03

### Fixed
- `fav set-time` no longer clears the schedule's days, and `fav set-days` no longer clears its times
- `fav set-days` sends times the controller reports as unset (255:255, 19:63) as 31:63 instead of passing them through
- `fav set-zones` sends the full 14-zone list (by position) so unlisted zones keep their settings; all entries are validated before anything is sent
- `zone set-max-air` / `set-min-air` used a non-existent `ZoneAirflow` command (controller replied `{ERROR}`); now `ZoneMaxAir` / `ZoneMinAir`
- `{ERROR}` replies from the controller were reported as success; they are now errors
- All 21 commands taking `true`/`false` were unusable (and sent "off" when no value was given)
- Negative calibration values (`-0.5`, `-10`) were rejected as unknown flags
- Zone status read `SensorFault`, `DamperSkip`, `iSense`, `RfSignal` under the wrong names (always 0, so sensor faults never showed)
- Zone calibration is signed; RF signal and battery now show Full/Half/Empty; low-battery warning in `zone sum` now works
- `fav status` showed per-zone modes using AC mode names (e.g. climate control as "Vent")
- Unset schedule times (e.g. `19:63`) now show as `N/A`; unset schedule mode/fan show as `N/A`
- Panics on network errors and invalid input replaced with clear error messages
- `NaN` no longer bypasses range checks
- `set-days` with an unknown day no longer clears all days
- A broken config file no longer silently falls back to the default IP
- Display alignment of `°C` in status and zone summary boxes
- README `set-zones` docs described AC modes instead of zone modes

### Added
- `fav set-time` accepts `N/A` for no start/stop time, and 24-hour `HHMM` (e.g. `2100 2300`)
- Usage examples shown after every usage/validation error and in `--help`
- `-i` can be given before or after the `fav` action
- `fav s` shortcut for `fav status`; `fan top`; `mode 5` / `fan 4` aliases
- Setpoints validated to 0.5°C steps (zone, schedule, system, economy); balance and economy min/max ordering checked
- `izone_ip` accepts a bare IP (adds `http://`) and ignores a trailing `/`
- 5s connect / 15s request timeouts (was 30s hang when unreachable)

## [1.0.0] - 2024-11-27

### Added - Complete iZone API Implementation

#### Models
- Added complete `SystemV2` model with all 68+ fields from API specification
- Added nested structs: `UnitOpt`, `Temperzone`, `GasHeat`, `Ventilation`, `Coolbreeze`
- Full support for all iZone system features

#### Zone Configuration Commands (6 new)
- `zone <name> set-balance-max <pct>` - Set zone balance maximum (0-100%, 5% steps)
- `zone <name> set-balance-min <pct>` - Set zone balance minimum (0-100%, 5% steps)
- `zone <name> set-damper-skip <bool>` - Enable/disable damper skip
- `zone <name> set-sensor-calibration <temp>` - Calibrate zone sensor (-5.0 to +5.0°C)
- `zone <name> set-bypass <bool>` - Enable/disable bypass mode
- `zone <name> set-area <m2>` - Set zone area in square meters

#### System Configuration Commands (15 new)
- `config set-setpoint <temp>` - Set system temperature setpoint
- `config set-sleep-timer <minutes>` - Set sleep timer
- `config set-economy-lock <bool> [--min <temp>] [--max <temp>]` - Economy mode with limits
- `config set-filter-warning <months>` - Filter maintenance reminder
- `config reset-warning <type>` - Reset warnings
- `config set-damper-time <seconds>` - Damper control timing
- `config set-auto-deadband <temp>` - Auto mode temperature deadband
- `config set-airflow-lock <bool>` - Lock airflow adjustment
- `config set-airflow-min-lock <bool>` - Lock minimum airflow only
- `config set-static-pressure <level>` - Static pressure (0-4)
- `config set-open-dampers-when-off <bool>` - Damper behavior when off
- `config set-scrooge-mode <bool>` - Economy mode
- `config set-reverse-dampers <bool>` - Reverse damper operation
- `config set-constant-control-area <bool> [--area <m2>]` - Constant control by area

#### Coolbreeze Commands (17 new)
Complete evaporative cooling system control:
- `coolbreeze set-fan-speed <pct>` - Fan speed control (1-100%)
- `coolbreeze set-rh-setpoint <pct>` - Humidity setpoint (10-90%)
- `coolbreeze set-prewash <bool> [--time <min>]` - Prewash cycle configuration
- `coolbreeze set-drain-after-prewash <bool>` - Drain control
- `coolbreeze set-drain-cycle <bool> [--period <hours>]` - Drain cycle timing
- `coolbreeze set-postwash <bool> [--time <min>]` - Postwash cycle
- `coolbreeze set-drain-before-postwash <bool>` - Drain control
- `coolbreeze set-inverter <bool>` - Inverter mode
- `coolbreeze set-resume-last <bool>` - Resume last state
- `coolbreeze set-fan-max-auto <pct>` - Max fan speed in auto mode
- `coolbreeze set-fan-max <pct>` - Max fan speed manual mode
- `coolbreeze set-exhaust-max <pct>` - Max exhaust speed
- `coolbreeze set-exhaust-enable <bool>` - Exhaust mode
- `coolbreeze set-control-sensor <type>` - Control sensor selection
- `coolbreeze set-temp-calibration <value>` - Temperature calibration
- `coolbreeze set-temp-deadband <value>` - Temperature deadband
- `coolbreeze set-auto-fan-max-time <minutes>` - Auto fan max time

#### Ventilation Commands (8 new)
Air quality monitoring and control:
- `ventilation set-rh-setpoint <pct>` - Humidity setpoint (5-95%)
- `ventilation set-vocs-setpoint <ppb>` - VOCs setpoint (50-2500 ppb)
- `ventilation set-eco2-setpoint <ppm>` - eCO2 setpoint (500-1500 ppm)
- `ventilation set-fan-stage-delay <minutes>` - Fan stage delay (3-240 min)
- `ventilation set-cycle-fan-off <bool>` - Cycle fan off control
- `ventilation set-use-rh-control <bool>` - Enable RH control
- `ventilation set-use-vocs-control <bool>` - Enable VOCs control
- `ventilation set-use-eco2-control <bool>` - Enable eCO2 control

#### Configuration System
- Added TOML-based configuration file support
- Config file priority: XDG config → current dir → home dir → default
- Multiple config location support for flexibility
- Automatic config file discovery
- A default fallback controller address

#### Dependencies
- Added `toml = "0.8"` for configuration file parsing
- Added `dirs = "5.0"` for standard directory paths

#### Documentation
- Comprehensive README.md with usage examples
- Detailed CONFIG.md for configuration setup
- ERROR_MESSAGES.md explaining error handling
- Example config file (izone.toml.example)
- Complete command reference and troubleshooting guide
- MIT License added (LICENSE file)
- Author information updated (Rufus Shrestha)

### Changed

#### Error Handling
- Improved error messages for connection failures
- User-friendly error messages showing IP address being used
- Better guidance for troubleshooting connectivity issues
- Replaced technical JSON parsing errors with actionable messages
- Consistent error message format across all commands

**Before:**
```
Error querying system status: Failed to parse JSON: error decoding response body
```

**After:**
```
Unexpected response from iZone controller at http://192.168.1.50.
Ensure your configuration has the correct iZone IP and the controller is reachable in your network.
Error details: error decoding response body: expected value at line 1 column 1
```

#### API Layer
- Enhanced `make_query_request()` with better error messages
- Enhanced `make_command_request()` with better error messages
- Connection errors now show IP address
- JSON parsing errors provide helpful context

#### Constants
- Changed `IZONE_IP` from const to lazy_static String
- Loads IP from config file or uses default
- Maintains backward compatibility

### Fixed
- JSON parsing errors now handled gracefully instead of panicking
- Connection errors provide clear next steps
- Missing `.expect()` calls replaced with proper error handling

## Summary Statistics

- **Total New Commands**: 46
  - 6 zone configuration commands
  - 15 system configuration commands
  - 17 Coolbreeze commands
  - 8 ventilation commands

- **API Coverage**: 100% of iZone_JSON_datastrings.h specification

- **Files Modified**:
  - `src/constants.rs` - Config system
  - `src/api.rs` - Error handling
  - `src/commands/system.rs` - New commands + error handling
  - `src/commands/zones.rs` - New zone config commands
  - `src/main.rs` - CLI argument parsing
  - `Cargo.toml` - New dependencies

- **Files Added**:
  - `README.md` - Complete usage guide
  - `CONFIG.md` - Configuration guide
  - `ERROR_MESSAGES.md` - Error handling documentation
  - `CHANGELOG.md` - This file
  - `izone.toml.example` - Example config file

## Migration Guide

### For Existing Users

No breaking changes. The tool remains backward compatible:

1. **Without Config File**: Works exactly as before with default IP
2. **With Config File**: Optional - add config for custom IP

### Setting Up Config File

```bash
mkdir -p ~/.config/izone
cat > ~/.config/izone/config.toml << 'EOF'
izone_ip = "http://192.168.1.50"
EOF
```

### Error Messages

Error messages are now more helpful. If you see:
```
Unexpected response from iZone controller at http://X.X.X.X
```

Check:
1. IP address in config file matches your controller
2. Controller is powered on and connected to network
3. Network connectivity to controller IP

Use verbose mode for debugging: `izone -v status`

## Development

- Build: `cargo build --release`
- Location: `target/release/izone`
- Version: `1.0.0`
- Binary size: ~5 MB

## Credits

Built for Airstream iZone air conditioning controllers.
Complete implementation of iZone API v2 specification.

**Authors:** Rufus Shrestha
**License:** MIT License - see LICENSE file for details

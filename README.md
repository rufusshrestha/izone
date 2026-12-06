# iZone CLI Controller

A comprehensive command-line interface for controlling Airstream iZone air conditioning systems. This tool provides complete access to all iZone API features including zone control, system configuration, schedules/favourites, Coolbreeze evaporative cooling, and ventilation systems.

**Author:** Rufus Shrestha
**License:** MIT (See LICENSE.md for Terms and Conditions of usage)
**Version:** 1.0.0

## Table of Contents

- [Features](#features)
- [Installation](#installation)
- [Configuration](#configuration)
- [Usage](#usage)
  - [Basic System Control](#basic-system-control)
  - [Zone Control](#zone-control)
  - [System Modes](#system-modes)
  - [Fan Speed Control](#fan-speed-control)
  - [Schedules / Favourites](#schedules--favourites)
  - [System Configuration](#system-configuration)
  - [Coolbreeze Evaporative Cooling](#coolbreeze-evaporative-cooling)
  - [Ventilation Control](#ventilation-control)
  - [Weather](#weather)
- [Web UI](#web-ui)
  - [Solar](#solar)
  - [Metrics and Grafana](#metrics-and-grafana)
  - [Automation switch](#automation-switch)
- [Examples](#examples)
- [Zone Configuration](#zone-configuration)
- [Troubleshooting](#troubleshooting)

## Features

- **Complete Zone Control**: Individual zone temperature, mode, and airflow management
- **System Control**: Power, mode (Auto/Cool/Heat/Vent/Dry), fan speed
- **Schedules/Favourites**: Full management of 9 programmable schedules
- **Advanced Configuration**: Economy lock, filter warnings, damper control, static pressure
- **Coolbreeze Integration**: Complete control of evaporative cooling systems (17 commands)
- **Ventilation Control**: Air quality management (RH, VOCs, eCO2)
- **Local Weather**: Temperature, UV index, the next hours and the next days (Open-Meteo, no API key)
- **Solar (web UI)**: Live production, home use, grid import/export and battery from a Fronius inverter
- **Zone Configuration**: Balance control, sensor calibration, bypass modes, area settings
- **Formatted Output**: Clean, color-coded box-style output for all commands

## Installation

### From Source

```bash
git clone https://github.com/rufusshrestha/izone.git
cd izone
just install      # or: cargo install --path .
```

`just install` builds a release and installs `izone` to `~/.cargo/bin` (with `cargo install`,
the standard way) or `~/.local/bin`, whichever is on your PATH, without sudo. Only if neither is
on your PATH does it offer `/usr/local/bin`, and asks before using sudo. `just install ~/bin`
installs into a folder of your choice. It warns if another `izone` would still run first.

To remove it again:

```bash
just uninstall    # everything izone installed, except the metrics (asks first)
```

`just uninstall` removes the Docker containers, images and volumes,
`~/.config/izone` (settings and the Settings password), caches and every
installed `izone` command (asking before any sudo; a copy owned by a system package is left for
your package manager). It keeps `data/` (metrics and backups), `.env` while metrics exist (it
holds their passwords), and the build output in `target/`, so `just install` afterwards is quick
(`just clean` removes it).

### Prerequisites

- Rust 1.70+ (for building from source)
- Access to iZone controller on local network

## Configuration

### Config File Setup

The iZone CLI supports configuration files for customizing the controller IP address. The program searches for config files in the following order:

1. `~/.config/izone/config.toml` (recommended - XDG standard)
2. `./izone.toml` (current directory)
3. `~/.izone.toml` (home directory)

There is no built-in controller address. The first time you run izone at a terminal (with no
`izone_ip` in a config file and no `IZONE_IP`), a one-time setup finds your iZone controller and
Fronius inverter on the network and asks for your weather location, then runs your command:

```text
✓ Found iZone controller at http://192.168.1.50 (saved to ~/.config/izone/config.toml)
✓ Found Fronius inverter at 192.168.1.60 (producing 9.0 kW; saved)
Weather location, suburb or town (Enter to skip): Springfield
✓ Weather location: Springfield, Ipswich, Queensland, Australia
```

Each search takes a couple of seconds at most; if nothing answers, it asks for the address, and
every step can be skipped. `izone setup` runs it again any time. In scripts there's no setup or
prompt: the controller is looked for quietly, and commands say where to set it if it isn't found. `izone web` on the same computer uses the same config file; in Docker,
`just up` puts the address in `.env`.

```bash
izone discover          # find the iZone controller and Fronius inverter on your network
izone discover --env    # the same, as IZONE_IP=... / IZONE_SOLAR_IP=... lines
```

#### Creating a Config File

**Option 1: XDG Standard Location (Recommended)**
```bash
mkdir -p ~/.config/izone
cat > ~/.config/izone/config.toml << 'EOF'
# iZone controller IP address
izone_ip = "http://192.168.1.50"
EOF
```

**Option 2: Current Directory**
```bash
cp izone.toml.example izone.toml
# Edit izone.toml with your IP address
```

**Option 3: Home Directory**
```bash
cat > ~/.izone.toml << 'EOF'
izone_ip = "http://192.168.1.100"
EOF
```

#### Config File Format

```toml
# iZone Configuration File
# Set your iZone controller IP address (including http://)
izone_ip = "http://192.168.1.50"

# Optional: weather location. A suburb or town, "<latitude>,<longitude>", or "off".
# Leave it out to pick the location on first run instead (see Weather).
# weather_location = "Sydney, NSW"

# Optional: Fronius inverter address. Leave it out to have it found automatically
# or set it in the web UI.
# solar_ip = "192.168.1.50"
```

### Zone Names

Zone names come from your controller, the same names the wall controller and the web UI show.
There's nothing to configure: pick a zone by its name (any case; spaces and punctuation don't
matter; the start of the name, or of any word in it, is enough if only one zone matches) or by
its number:

```bash
izone zone                      # all zones, with their numbers and names
izone zone master status        # "Master", "master" or "MASTER"
izone zone "spare room" off     # or spareroom, Spare_Room, spare
izone zone den temp             # the start of a word: finds "Kid's Den"
izone zone 3 temp               # by number
izone zone kitchen set-name "Kitchen"   # rename it on the controller (max 15 characters)
```

If what you type matches several zones (e.g. `room` for "Games Room" and "Spare Room"), izone
shows a menu: ↑/↓ to move, type a zone number to jump to it, Enter to choose, Esc to cancel.
(In scripts it lists the matches and stops instead.)

Names are read from the controller each time (a few milliseconds), so a rename made anywhere
works straight away.

## Usage

### Basic System Control

#### Power Control
```bash
# Turn on the AC system
izone on

# Turn off the AC system
izone off
```

#### Status Information
```bash
# Get overall system status (detailed); with a solar inverter set, solar is shown below it
izone status
izone s  # Short alias

# Get controller temperature only
izone controller-temp
izone ct  # Short alias

# Get summary of all zones
izone zone summary
izone z sum  # Short aliases
```

#### Verbose Mode
```bash
# Show full JSON API responses
izone -v status
izone --verbose zone kitchen status
```

### Zone Control

#### Individual Zone Status
```bash
# Get detailed zone status
izone zone kitchen status
izone z kitchen s  # Short aliases

# Get only zone temperature
izone zone living temp
izone z living t  # Short aliases
```

#### Zone Modes
```bash
# Turn zone on (Auto mode)
izone zone kitchen on
izone zone kitchen auto  # Same as 'on'

# Turn zone off (Close damper)
izone zone master off

# Open zone (Manual open - max airflow)
izone zone study open

# Set zone to Override mode
izone zone work override

# Set zone to Constant mode
izone zone guest constant
```

#### Zone Temperature Control
```bash
# Set zone setpoint (accepts decimal values)
izone zone kitchen set-setpoint 22.5
izone z kitchen sp 23.0  # Short aliases

# Examples with different temperatures
izone zone master set-setpoint 20
izone zone living set-setpoint 24.5
```

#### Zone Airflow Control
```bash
# Set maximum airflow (0-100%)
izone zone kitchen set-max-air 90

# Set minimum airflow (0-100%)
izone zone kitchen set-min-air 10

# Example: Set airflow range for a zone
izone zone master set-min-air 15
izone zone master set-max-air 85
```

#### Zone Configuration
```bash
# Set zone name (max 15 characters)
izone zone kitchen set-name "Kitchen"

# Set zone balance max (0-100%, steps of 5%)
izone zone kitchen set-balance-max 95

# Set zone balance min (0-100%, steps of 5%)
izone zone kitchen set-balance-min 5

# Enable/disable damper skip
izone zone study set-damper-skip true
izone zone living set-damper-skip false

# Calibrate zone sensor (-5.0 to +5.0°C)
izone zone master set-sensor-calibration 1.5
izone zone guest set-sensor-calibration -0.5

# Enable/disable bypass mode
izone zone work set-bypass true
izone zone lounge set-bypass false

# Set zone area (square meters)
izone zone kitchen set-area 25
izone zone living set-area 40
```

### System Modes

```bash
# Set system to Auto mode
izone mode auto
izone m auto  # Short alias
izone m a     # Even shorter
izone m 0     # Numeric

# Set to Cool mode
izone mode cool
izone m cool
izone m c
izone m 1

# Set to Heat mode
izone mode heat
izone m heat
izone m h
izone m 2

# Set to Vent mode
izone mode vent
izone m vent
izone m v
izone m 3

# Set to Dry mode
izone mode dry
izone m dry
izone m d
izone m 4
```

### Fan Speed Control

```bash
# Set fan to Auto
izone fan auto
izone f auto  # Short alias
izone f a
izone f 0

# Set fan to Low
izone fan low
izone f low
izone f l
izone f 1

# Set fan to Medium
izone fan medium
izone f med
izone f m
izone f 2

# Set fan to High
izone fan high
izone f high
izone f h
izone f 3
```

### Schedules / Favourites

iZone supports 9 programmable schedules (0-8).

#### View Schedule Status
```bash
# Get summary of all schedules
izone fav status
izone schedule status  # Alternative command name

# Get status of specific schedule
izone fav -i 0 status
izone schedule -i 2 status
```

#### Configure Schedules
```bash
# Set schedule name
izone fav -i 0 set-name "Morning Warmup"
izone fav -i 1 set-name "Work Day"

# Set schedule times (HH:MM or 24-hour HHMM)
izone fav -i 0 set-time 06:00 08:30
izone fav -i 1 set-time 0800 1700   # same as 08:00 17:00

# Use N/A for no start or stop time (e.g., stop-only "Power Off" schedule)
izone fav -i 2 set-time N/A 08:00
izone fav -i 3 set-time 21:00 N/A

# Set days enabled (Mon, Tue, Wed, Thu, Fri, Sat, Sun)
izone fav -i 0 set-days Mon Tue Wed Thu Fri
izone fav -i 1 set-days Mon Wed Fri
izone fav -i 2 set-days Sat Sun

# Set AC mode and fan speed for schedule
izone fav -i 0 set-ac --mode heat --fan medium
izone fav -i 1 set-ac --mode cool --fan auto
izone fav -i 2 set-ac --mode vent

# Enable/disable schedule
izone fav -i 0 enable
izone fav -i 1 disable

# Set zone-specific settings for schedule
# Format: zone_name:mode:setpoint
# mode: 1=open, 2=close, 3=auto (climate), 4=override, 5=constant
# setpoint: °C × 100 in 0.5°C steps (1500-3000), e.g. 2250 = 22.5°C
# Zones you don't list keep their current settings in the schedule.
izone fav -i 0 set-zones kitchen:3:2200 master:3:2000
izone fav -i 1 set-zones living:3:2400 work:2:2300   # work zone closed
```

#### Complete Schedule Example
```bash
# Configure a complete "Morning Warmup" schedule
izone fav -i 0 set-name "Morning Warmup"
izone fav -i 0 set-time 06:00 08:30
izone fav -i 0 set-days Mon Tue Wed Thu Fri
izone fav -i 0 set-ac --mode heat --fan low
izone fav -i 0 set-zones kitchen:3:2100 master:3:2000 living:3:2200
izone fav -i 0 enable
```

### System Configuration

All system configuration commands use the `config` command (alias: `cfg`).

#### Temperature Settings
```bash
# Set system setpoint (15.0-30.0°C)
izone config set-setpoint 22.5
izone cfg set-setpoint 24.0

# Set sleep timer (minutes, 0 to disable)
izone config set-sleep-timer 60
izone config set-sleep-timer 0  # Disable

# Configure economy lock with temperature limits
izone config set-economy-lock true --min 18.0 --max 26.0
izone config set-economy-lock false
```

#### Maintenance
```bash
# Set filter warning period (0=disabled, 3, 6, or 12 months)
izone config set-filter-warning 6
izone config set-filter-warning 0  # Disable

# Reset filter warning
izone config reset-warning filter
```

#### System Timing
```bash
# Set damper control time (seconds, 0=automatic)
izone config set-damper-time 45
izone config set-damper-time 0  # Automatic

# Set auto mode deadband (0.75-5.0°C)
izone config set-auto-deadband 2.0
```

#### Airflow Control
```bash
# Lock/unlock airflow adjustment (both min and max)
izone config set-airflow-lock true   # Lock
izone config set-airflow-lock false  # Unlock

# Lock/unlock minimum airflow adjustment only
izone config set-airflow-min-lock true
izone config set-airflow-min-lock false

# Set static pressure level (0-4: lowest to highest)
izone config set-static-pressure 0  # Lowest
izone config set-static-pressure 2  # Medium
izone config set-static-pressure 4  # Highest
```

#### Advanced Settings
```bash
# Open/close dampers when AC is off
izone config set-open-dampers-when-off true
izone config set-open-dampers-when-off false

# Enable/disable scrooge mode (economy mode)
izone config set-scrooge-mode true
izone config set-scrooge-mode false

# Enable/disable reverse dampers
izone config set-reverse-dampers true
izone config set-reverse-dampers false

# Configure constant control by area
izone config set-constant-control-area true --area 150
izone config set-constant-control-area false
```

### Coolbreeze Evaporative Cooling

Complete control of Coolbreeze evaporative cooling systems. Use `coolbreeze` command (alias: `cb`).

#### Fan Control
```bash
# Set fan speed (1-100%)
izone coolbreeze set-fan-speed 75
izone cb set-fan-speed 50

# Set maximum fan speed in auto mode
izone coolbreeze set-fan-max-auto 85

# Set maximum fan speed in manual mode
izone coolbreeze set-fan-max 95

# Set auto fan max time (0-60 minutes)
izone coolbreeze set-auto-fan-max-time 30
```

#### Humidity Control
```bash
# Set humidity setpoint (10-90%)
izone coolbreeze set-rh-setpoint 65
izone cb set-rh-setpoint 70
```

#### Wash Cycles
```bash
# Configure prewash (enable + optional time in minutes)
izone coolbreeze set-prewash true --time 15
izone coolbreeze set-prewash false

# Enable/disable drain after prewash
izone coolbreeze set-drain-after-prewash true
izone coolbreeze set-drain-after-prewash false

# Configure drain cycle (enable + optional period in hours)
izone coolbreeze set-drain-cycle true --period 24
izone coolbreeze set-drain-cycle false

# Configure postwash (enable + optional time in minutes)
izone coolbreeze set-postwash true --time 20
izone coolbreeze set-postwash false

# Enable/disable drain before postwash
izone coolbreeze set-drain-before-postwash true
```

#### Exhaust Control
```bash
# Set maximum exhaust fan speed (1-100%)
izone coolbreeze set-exhaust-max 80

# Enable/disable exhaust mode
izone coolbreeze set-exhaust-enable true
izone coolbreeze set-exhaust-enable false
```

#### Advanced Settings
```bash
# Enable/disable inverter mode
izone coolbreeze set-inverter true

# Enable/disable resume last state on startup
izone coolbreeze set-resume-last true

# Set control sensor (screen or remote)
izone coolbreeze set-control-sensor screen
izone coolbreeze set-control-sensor remote

# Set temperature calibration (-50 to 50, divide by 10 for °C)
izone coolbreeze set-temp-calibration 15   # +1.5°C
izone coolbreeze set-temp-calibration -10  # -1.0°C

# Set temperature deadband (100-500, divide by 100 for °C)
izone coolbreeze set-temp-deadband 200  # 2.0°C
```

### Ventilation Control

Control ventilation systems for air quality management. Use `ventilation` command (alias: `vent`).

#### Air Quality Setpoints
```bash
# Set humidity setpoint (5-95%)
izone ventilation set-rh-setpoint 60
izone vent set-rh-setpoint 65

# Set VOCs setpoint (50-2500 ppb)
izone ventilation set-vocs-setpoint 500
izone vent set-vocs-setpoint 800

# Set eCO2 setpoint (500-1500 ppm)
izone ventilation set-eco2-setpoint 1000
izone vent set-eco2-setpoint 900
```

#### Fan Control
```bash
# Set fan stage delay (3-240 minutes)
izone ventilation set-fan-stage-delay 10
izone vent set-fan-stage-delay 15

# Enable/disable cycle fan off
izone ventilation set-cycle-fan-off true
izone ventilation set-cycle-fan-off false
```

#### Control Toggles
```bash
# Enable/disable RH (humidity) control
izone ventilation set-use-rh-control true
izone vent set-use-rh-control false

# Enable/disable VOCs control
izone ventilation set-use-vocs-control true
izone vent set-use-vocs-control false

# Enable/disable eCO2 control
izone ventilation set-use-eco2-control true
izone vent set-use-eco2-control false
```

### Weather

Current weather, UV index, the next hours and the next days for where your iZone system is.
The web UI shows the same thing in a card at the top of the Climate tab.

```bash
izone weather                        # now, the next 6 hours, today and tomorrow
izone weather --hours 11             # more hours
izone weather set-location Springfield   # pick from the closest matches
izone weather clear-location         # forget it (you'll be asked again)
izone -v weather                     # raw JSON
```

The location is never guessed from your IP address (that's wrong on a VPN). The first time,
`izone weather` asks for your suburb or town (in the web UI: **Settings → Weather location**)
and offers the closest matches, with places in your own country and time zone first. Add a qualifier to
narrow it down, e.g. `Springfield, QLD`. The choice is saved in
`~/.config/izone/weather-location.json` and shared by the CLI and the web UI on the same computer.

To set it instead of picking (also locks it in the web UI), use `weather_location` in the config
file or the `IZONE_WEATHER_LOCATION` environment variable: a place name,
`"<latitude>,<longitude>"`, or `"off"` to turn weather off.

Weather data comes from [Open-Meteo](https://open-meteo.com/) (free, no account). Only the
place name you search for and the saved coordinates (rounded to about 1 km) are sent to it.
You can also type a postcode (e.g. `2000`): Open-Meteo has none for some countries, including
Australia, so postcodes are looked up with [OpenStreetMap](https://nominatim.org/) in your
country (from the system time zone); only the postcode is sent.

## Web UI

`izone web` runs a web app for everything the CLI does: power, mode, fan, setpoints and
sleep timer, zones, schedules and installer settings. It works on phones and follows your
light/dark mode.

Run it with Docker (see [Docker](#docker)): `just up` starts the web UI, the metrics database
and Grafana, and keeps them running. To try it in the foreground instead (stops with Ctrl+C):

```bash
izone web                      # http://localhost:8080 (this computer only)
izone web --host 0.0.0.0       # reachable from your network / VPN
izone web --port 9000
```

### Solar

The Climate tab shows live data from a Fronius inverter: solar production, home use, grid
import/export, battery (if there is one), energy generated today, self-consumption and
autonomy. izone reads the inverter's Solar API directly (`GetPowerFlowRealtimeData`), so
the separate `solar` tool doesn't need to run. The Solar API must be turned on in the
inverter's settings.

When no inverter is set, `izone web` looks for one on the controller's network when it starts
(asking each address for the Solar API version) and uses it if exactly one answers; the card
shows "Looking for your solar inverter…" meanwhile. `izone solar` does the same on its first run.
**Settings → Solar inverter → Find on network** searches again.

If none is found, the card shows **Solar not configured** and points to **Settings → Solar
inverter**, where you enter the address and press Connect. The address is tested before it's
saved. To set it
in configuration instead (this also locks it in the web UI), use `solar_ip` in the config
file or the `IZONE_SOLAR_IP` environment variable.

The same data is available in the terminal:

```bash
izone solar                          # or the short form: izone pv
izone pv -w                          # keep refreshing (every 5 s; -w 2 for every 2 s)
izone solar set-address 192.168.1.50    # your inverter's address; tested before it's saved
izone solar clear-address
izone -v solar                       # raw JSON
```

With an inverter set, `izone status` also shows the solar box under the aircon status. If the
inverter doesn't answer within a few seconds, a single line says so and the status still works.

### Metrics and Grafana

`izone web` can record everything it sees and does in a PostgreSQL/TimescaleDB database, for
Grafana dashboards now and automation later. The CLI never connects to a database.

- **What's recorded:** AC system and zone readings, solar readings, weather (including the
  forecast as fetched), every change made (path, request, result, time taken), every web request
  (status, time taken), errors (controller, inverter, weather), the automation switch, and
  izone's own CPU and memory use (and its container's, in Docker). Passwords are never recorded.
- **Continuously:** a collector in `izone web` reads the controller every 30 s, solar every 10 s,
  weather every 10 minutes and its own stats every minute, even with no web page open (rows are
  marked `source = collector`; page refreshes add `web` rows). It shares the pages' caches, so it
  never doubles the requests to the controller or inverter.
- **Where:** Docker Compose runs TimescaleDB with its files in `data/postgres` in this folder
  (set `IZONE_DATA_DIR` in `.env` to use another path). `data/` is gitignored. Readings are
  compressed after 7 days and kept; web request logs are kept for 90 days.
- **Grafana** runs at http://localhost:3000 (`just grafana`). Anyone who can reach it can view
  the dashboards without signing in, like the web UI; changing anything needs the admin login
  (user `admin`, password `GRAFANA_ADMIN_PASSWORD` in `.env`). Set `GRAFANA_ANONYMOUS=false` in
  `.env` to require signing in to view too. It reads the database with its own read-only user. Its
  connection and dashboards are set up from `contrib/grafana/provisioning/`.
- **Never in the way:** if the database is down or slow, izone carries on; rows wait in a spool
  (`metrics-spool/` in izone's data folder, up to 100 MB) and are sent when it's back.
- **Optional:** without `IZONE_METRICS_URL` (or `metrics_url` in the config file), nothing is
  recorded. Outside Docker, point it at any PostgreSQL; without TimescaleDB the tables stay
  plain (no compression, no summaries, and the dashboards don't work).

#### Dashboards

Two dashboards come with izone (folder **iZone** in Grafana; the first is Grafana's home page):

- **iZone:**
  - **Now:** inside, outside, aircon mode, setpoint, fan, solar, home use and grid, each with a
    sparkline of the time range.
  - **Today:** energy (solar, home use, import from grid, export to grid), self-sufficiency, how much solar was used
    at home, aircon hours, and the warmest and coolest zones with the difference between them
    (green within 2 °C, amber 2–4 °C, red over 4 °C).
  - **Comfort:** every zone's temperature now, beside all zones and outside over time; the
    aircon's mode and fan over time; which zone the controller was following (iZone's control
    zone), with each zone's share of the running time, so you can see which rooms drove the
    aircon most; each zone's damper setting (Auto, Open, Closed…) over time.
  - **Temperatures:** the controller (temperature, setpoint, supply air); outside and feels-like.
  - **Energy:** solar, home use and grid power; then per day, each with a 7-day trend (dashed):
    - *Energy use per day*: the home's total use as one bar, split into what came straight from
      the solar and what was imported from the grid.
    - *Grid per day*: imported from the grid (above the line) and exported to it (below).
    - *Aircon hours per day*.
  - **Efficiency:** per day, each with its 7-day trend (dashed) on the same chart:
    - *Aircon efficiency* (estimated): how far the aircon held the house from the outside
      temperature, for how long, per kWh (°C·h/kWh; 10 °C below outside for 5 hours on 10 kWh is
      5). Higher is better; cooling and heating are shown separately.
    - *Aircon energy* (estimated): kWh per day for cooling and heating. The aircon's own power
      isn't measured, so it's the home's use above its average while the aircon was off that day.
    - *Energy efficiency*: self-sufficiency and solar used at home, in %.
    - *Coil temperature difference* (measured): how much colder or warmer the vent air is than the
      room while running. If it shrinks over weeks, check the filter.
  - **Weather:** UV index and humidity.
  - **Each zone** (at the end): a chart per zone with its temperature and setpoint.
- **iZone service:** uptime, requests, failed requests, response time, memory and errors at a
  glance; requests per minute by result, response times, CPU and memory over time; the changes
  sent to the aircon, errors, and the automation switch.

Colours mean the same thing everywhere. Solar is orange, home use blue, import from the grid aqua
and export to the grid yellow. Temperatures use one scale: blue is cool, grey comfortable (21–24 °C), red warm.
UV uses the standard UV index colours, and green, amber and red only mean good, warning and bad.

The web UI's **Dashboard** button (chart icon, top right) opens the iZone dashboard. It's shown
when metrics are recorded, and points at port 3000 (`GRAFANA_PORT`) on the same host as the web
UI. Set `IZONE_GRAFANA_URL` (or `grafana_url` in the config file) if Grafana is elsewhere, e.g.
behind a proxy, or to `off` to hide the button.

Any time range draws quickly, even years: the database keeps 5-minute and hourly summaries up to
date, and each chart reads the raw readings, the 5-minute or the hourly summary depending on the
range shown. Raw readings are kept too. "Per day" figures use your time zone (`TZ` in `.env`,
filled in by `just up`). The dashboards are read-only in Grafana. They're generated by
`contrib/grafana/dashboards.py`: change it and run `just dashboards` (Grafana reloads them within a
minute), or use "Save as" in Grafana for your own copy.

```bash
just backup-metrics    # save a backup to data/backups/ (pg_dump)
just delete-metrics    # delete all history (asks you to type DELETE)
```

`just clean` and `just fresh` keep the metrics. Back up `data/postgres` with `just backup-metrics`,
not by copying the folder while the database runs.

### Recent history

`izone web` also keeps the last 30 minutes of readings in memory (it doesn't need the database),
for trends such as "is this zone cooling, and how fast?" that the automation will use.
`/api/history` shows each series' latest value and its 15-minute trend per hour. Each zone card in
the web UI shows its trend under the temperature: **↓ 1.2°/h** cooling, **↑ 0.6°/h** warming,
**→ steady** (under 0.2 °C an hour either way). With metrics on, `izone web` loads the last 30
minutes from the database when it starts, so trends show at once after a restart; without
metrics they appear after about 5 minutes of new readings.

### Automation switch

The Climate tab has an **Automation** on/off switch (off by default, open like the other
controls). It's saved across restarts and every change is recorded; it never affects data
gathering. The automation rules themselves come in a later release, so for now the switch is
stored and recorded but nothing acts on it.

### Settings password

The web UI is open: anyone who can reach it can see the climate, weather and solar and use the
controls (power, mode, fan, temperatures, zones, schedules, "Mark as cleaned"). Only the
**Settings** tab is password-protected, along with the configuration in it (installer
options, weather location, solar inverter, the password itself).

- Opening Settings asks for the password every time. Leaving the tab locks it again straight
  away: the browser keeps the password in memory only while Settings is open and sends it
  with each Settings request, where the server checks it. There are no sessions or cookies.
- There is no built-in password. The first time you open Settings (or after
  `izone web reset-password`) it asks you to choose one (10+ characters).
- Until a password is set, **whoever opens Settings first chooses it**. If you start the web UI
  with `--host 0.0.0.0` (or in Docker), open Settings straight away; the server log warns you
  while no password is set.
- 5 wrong passwords from one address lock that address out of Settings for 15 minutes;
  20 failures across all addresses within 15 minutes lock Settings for everyone. Lockouts reset
  when the server restarts.

The password is stored as an Argon2id hash, encrypted with AES-256-GCM:

| OS | Encrypted password | Encryption key |
|---|---|---|
| macOS | `~/Library/Application Support/izone/web-password.enc` | macOS Keychain (`izone-web`) |
| Linux | `~/.config/izone/web-password.enc` | `~/.local/share/izone/web-password.key` (0600) |
| Windows | `%APPDATA%\izone\web-password.enc` | Windows Credential Manager (`izone-web`) |

```bash
izone web reset-password       # forget the Settings password; Settings asks for a new one
izone web uninstall            # remove the password and key, empty folders (and a service left by an older version)
```

`uninstall` leaves your `config.toml` (the controller address, also used by the CLI) and the
`izone` program itself.

### Remote access

Traffic is plain HTTP. Use a VPN to reach it from outside your network, or put it behind an
HTTPS reverse proxy (e.g. Caddy or nginx) before port-forwarding. Behind a proxy on the same
machine, the client address is taken from `X-Forwarded-For` (used for the Settings lockout).

### Docker

The easiest way is [`just`](https://github.com/casey/just) (`brew install just`):

```bash
just up        # first run: finds the controller, creates the database passwords, starts everything, shows the Grafana login
just fresh     # start over: remove the containers and volumes (password, saved locations), rebuild, start
just grafana   # the dashboard address and login
just logs      # follow the logs
just clean     # remove containers, image, volumes, local web data, target/ (keeps the metrics)
just uninstall # remove everything izone installed, including ~/.config/izone and the izone command (keeps the metrics)
just           # list all tasks
```

Or with Docker Compose directly (`.env` must hold `POSTGRES_PASSWORD`, `GRAFANA_DB_PASSWORD` and
`GRAFANA_ADMIN_PASSWORD`; `just up` creates them):

```bash
IZONE_IP=http://192.168.1.50 docker compose up -d --build
docker compose logs -f
docker compose exec izone-web izone web reset-password -y
docker compose down -v --rmi local           # remove containers, volumes and image (the metrics in data/ stay)
```

The container runs as a non-root user with a read-only filesystem and no capabilities;
the web password and its key are kept in the `izone-data` volume. `IZONE_IP` sets the
controller address (it also works outside Docker and overrides config files). With Docker's
port mapping every client appears to come from the same address, so the 5-attempt lockout
applies to all clients together.

## Examples

### Morning Routine Automation
```bash
#!/bin/bash
# Morning warmup script

# Turn on AC
izone on

# Set to heat mode
izone mode heat

# Configure zones
izone zone kitchen on
izone zone kitchen set-setpoint 22
izone zone master on
izone zone master set-setpoint 20
izone zone living on
izone zone living set-setpoint 21

# Set fan to low for quiet operation
izone fan low

echo "Morning warmup activated!"
```

### Evening Cool Down
```bash
#!/bin/bash
# Evening cool down script

# Set to cool mode
izone mode cool

# Configure living areas
izone zone kitchen set-setpoint 23
izone zone living set-setpoint 22.5

# Turn off bedrooms for now
izone zone master off
izone zone guest off

# Set fan to medium
izone fan medium

echo "Evening cool down activated!"
```

### Energy Saver Mode
```bash
#!/bin/bash
# Enable economy settings for energy saving

# Enable economy lock with wider temperature range
izone config set-economy-lock true --min 19.0 --max 25.0

# Enable scrooge mode
izone config set-scrooge-mode true

# Set lower fan speed
izone fan low

# Reduce zone airflows
izone zone kitchen set-max-air 70
izone zone living set-max-air 70
izone zone master set-max-air 70

echo "Energy saver mode enabled!"
```

### Coolbreeze Summer Setup
```bash
#!/bin/bash
# Configure Coolbreeze for summer operation

# Set humidity control
izone coolbreeze set-rh-setpoint 65

# Configure wash cycles
izone coolbreeze set-prewash true --time 15
izone coolbreeze set-drain-cycle true --period 24
izone coolbreeze set-postwash true --time 20

# Set fan speeds
izone coolbreeze set-fan-max-auto 85
izone coolbreeze set-fan-max 95

# Enable exhaust
izone coolbreeze set-exhaust-enable true
izone coolbreeze set-exhaust-max 80

echo "Coolbreeze summer setup complete!"
```

### Air Quality Monitoring
```bash
#!/bin/bash
# Configure ventilation for optimal air quality

# Set air quality thresholds
izone ventilation set-rh-setpoint 60
izone ventilation set-vocs-setpoint 500
izone ventilation set-eco2-setpoint 900

# Enable all controls
izone ventilation set-use-rh-control true
izone ventilation set-use-vocs-control true
izone ventilation set-use-eco2-control true

# Set fan timing
izone ventilation set-fan-stage-delay 10

echo "Air quality monitoring configured!"
```

## Zone Configuration

Zone names and numbers come from your controller (see [Zone Names](#zone-names)). Zone numbers
are 0-based, as in the iZone API: zone 0 is the first zone. `izone zone` lists them.

## Troubleshooting

### Connection Issues

**Problem**: Cannot connect to iZone controller
```bash
# Check controller IP is correct
curl http://192.168.1.50/iZoneRequestV2

# Verify controller is on same network
ping 192.168.1.50

# Try using verbose mode to see API responses
izone -v status
```

**Solution**:
- Ensure controller IP is correct in config file
- Verify network connectivity
- Check firewall settings

### Config File Not Loading

**Problem**: Config file changes not taking effect

**Solution**:
1. Check config file location:
```bash
# Check if config exists
ls -la ~/.config/izone/config.toml
ls -la ~/.izone.toml
ls -la ./izone.toml
```

2. Verify config file syntax:
```bash
# Config must be valid TOML format
cat ~/.config/izone/config.toml
```

3. Check file permissions:
```bash
chmod 644 ~/.config/izone/config.toml
```

### Zone Names Not Working

**Problem**: "Unknown zone" error

**Solution**:
- The error lists the zones on your controller (number=name); use one of those names or numbers
- Names aren't case-sensitive, but must be unique enough: type more of the name, or the number
- To change a zone's name: `izone zone <zone> set-name "New name"` (or in the web UI)

### Temperature Values

**Problem**: Confusion about temperature format

**Note**:
- User-facing commands use decimal degrees (e.g., 22.5°C)
- API uses integers (2250 = 22.50°C)
- CLI handles conversion automatically
- Setpoint range: 15.0-30.0°C

### Schedule Settings

**Problem**: Zone settings in schedules not working

**Format**: `zone_name:mode:setpoint`
- mode is the **zone** mode, not the AC mode: 1=open, 2=close, 3=auto (climate), 4=override, 5=constant
- setpoint: temperature × 100 in 0.5°C steps, 1500-3000 (e.g., 2250 for 22.5°C)
- use `set-ac --mode` to set the schedule's AC mode (heat/cool/…)

**Example**:
```bash
izone fav -i 0 set-zones kitchen:3:2200 master:3:2100
# Kitchen in climate control at 22.0°C, master at 21.0°C
```

## Command Reference

### Quick Command List

#### System
- `izone on` - Turn on
- `izone off` - Turn off
- `izone status` - Get status (and solar, when an inverter is set)
- `izone controller-temp` - Get temperature

#### Zones
- `izone zone <name> status` - Zone status
- `izone zone <name> on/off` - Zone control
- `izone zone <name> set-setpoint <temp>` - Set temperature
- `izone zone summary` - All zones

#### Modes
- `izone mode auto/cool/heat/vent/dry` - Set mode

#### Fan
- `izone fan auto/low/medium/high` - Set fan

#### Schedules
- `izone fav status` - All schedules
- `izone fav -i <N> status` - Specific schedule
- `izone fav -i <N> enable/disable` - Enable/disable

#### Configuration
- `izone config <subcommand>` - 15 config commands

#### Coolbreeze
- `izone coolbreeze <subcommand>` - 17 coolbreeze commands

#### Ventilation
- `izone ventilation <subcommand>` - 8 ventilation commands

### Help Commands

```bash
# Main help
izone --help

# Command-specific help
izone zone --help
izone config --help
izone coolbreeze --help
izone ventilation --help
izone fav --help
```

## License

MIT License

Copyright (c) 2024 Rufus Shrestha

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Contributing

Contributions are welcome! Please open an issue or submit a pull request.

## Credits

**Authors:** Rufus Shrestha

Built for Airstream iZone air conditioning controllers.

**Acknowledgments:**
- Airstream iZone for the excellent HVAC system
- The Rust community for amazing tools and libraries

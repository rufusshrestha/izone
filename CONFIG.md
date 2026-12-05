# Configuration Guide

**Author:** Rufus Shrestha
**License:** MIT

## Overview

izone needs nothing built in about your home: no controller address, zone names, inverter or
location. The first time you run it at a terminal, a one-time setup finds your iZone controller
and Fronius inverter on the network and asks for your weather location, and saves them:

```bash
izone setup       # run the setup again any time
izone discover    # just look: which controller and inverter answer on this network
```

Zone names come from the controller itself (see the README's *Zone Names*), so there's nothing
to configure for them.

Everything below is optional: use it to set values by hand, or to fix them so the setup and the
web UI leave them alone.

## Where settings come from

For each setting, the first of these that's set wins:

1. **An environment variable** (handy for Docker): `IZONE_IP`, `IZONE_SOLAR_IP`,
   `IZONE_WEATHER_LOCATION`, `IZONE_METRICS_URL`.
2. **The config file in use**, the first one found of:
   1. `~/.config/izone/config.toml` (recommended; the setup saves here)
   2. `./izone.toml` (current directory)
   3. `~/.izone.toml` (home directory)
3. **What the setup or the web UI saved** (inverter and weather location are kept in their own
   files next to the config file).

There are no built-in defaults. If the controller address isn't set and can't be found on the
network, commands that need it say so and tell you where to set it.

## Config file format

TOML, one `key = "value"` per line. All keys are optional:

```toml
# iZone controller address. Found automatically on first run; set it to fix it.
izone_ip = "http://192.168.1.50"

# Fronius inverter address (also locks it in the web UI). Found automatically if left out.
solar_ip = "192.168.1.60"

# Weather location: a suburb or town, a postcode, "<latitude>,<longitude>", or "off".
# Set by the setup (or in the web UI) if left out.
weather_location = "Sydney, NSW"

# Metrics database for `izone web` (Docker Compose sets this). The CLI never uses it.
metrics_url = "postgres://izone:PASSWORD@localhost:5432/izone"

# Where the web UI's Dashboard button opens Grafana, or "off" to hide it. Without it, the button
# points at port 3000 on the same host as the web UI (when metrics are recorded).
grafana_url = "http://grafana.example.net:3000"
```

`izone_ip` accepts `http://` or `https://` addresses and host names (`http://izone.local`);
`http://` is added if left out, and a trailing `/` is ignored.

If a config file exists but is invalid, izone stops with an error naming the file, rather than
guessing (a guess could reach the wrong device):

```toml
controller_ip = "http://192.168.1.50"   # ❌ unknown key: it's izone_ip
izone_ip: "http://192.168.1.50"         # ❌ TOML uses =, not :
```

When the setup finds the controller, it writes `izone_ip` into the config file in use, keeping
any other settings in it (or creates `~/.config/izone/config.toml`).

## Finding your controller's address

Usually you don't need to: `izone setup` / `izone discover` find it with a network broadcast
that iZone bridges answer. If that doesn't work (for example the controller is on another
network or VLAN, where broadcasts don't reach):

- Look in your router's list of connected devices for the iZone bridge.
- Or check the official iZone app.

Then set it with `izone_ip` (or `IZONE_IP`), or type it when the setup asks. A DHCP reservation
in your router keeps the address from changing.

## Environment variables

```bash
IZONE_IP=http://192.168.1.50 izone status        # use this controller for one command
export IZONE_WEATHER_LOCATION="Sydney"       # fix the weather location
```

In Docker, `just up` puts `IZONE_IP` (and the database passwords) in `.env`, which Docker
Compose reads.

## Several controllers

Use a config file per folder (`./izone.toml` wins over `~/.izone.toml`), or `IZONE_IP`:

```bash
cd ~/izone-upstairs && izone status              # ./izone.toml: izone_ip = "http://192.168.1.50"
IZONE_IP=http://192.168.1.51 izone status         # the other one, for one command
```

## Troubleshooting

**The wrong controller is used.** A higher-priority setting wins: check `IZONE_IP` first
(`echo $IZONE_IP`), then the config files in the order above.

**"No iZone controller was found on your network."** Discovery uses a broadcast, which doesn't
cross routers or VLANs. Set `izone_ip` by hand.

**Connection errors with the right address.** Check the controller is on and reachable:

```bash
curl -s -X POST -d '{"iZoneV2Request":{"Type":1,"No":0,"No1":0}}' http://<controller address>/iZoneRequestV2
```

## Summary

- **Nothing to configure** to get started: the first run finds the controller and inverter and
  asks for your location; `izone setup` repeats it.
- **To fix a value:** environment variable, or a key in `~/.config/izone/config.toml`.
- **Keys:** `izone_ip`, `solar_ip`, `weather_location`, `metrics_url`, `grafana_url`.
- **Priority:** environment variable → config file (XDG → current dir → home) → saved by setup.

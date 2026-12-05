#!/usr/bin/env python3
# izone/contrib/grafana/dashboards.py
#
# Generates the Grafana dashboards in provisioning/dashboards/izone/ (iZone and iZone service).
# Edit this, then run `just dashboards` (or `python3 contrib/grafana/dashboards.py`); Grafana picks
# up the new JSON within a minute. Python 3 only, no packages.
#
# Colours: identities are fixed (solar orange, home use blue, import from grid aqua, export to grid yellow); temperature
# is one diverging scale everywhere (blue cool, grey comfortable 21-24 °C, red warm); UV uses the
# WHO categories; green/amber/red only mean good/warning/bad.
import json, os, sys
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "provisioning", "dashboards", "izone")
DS = {"type": "grafana-postgresql-datasource", "uid": "izone-metrics"}

# Identity colours (validated categorical palette, dark-mode steps), fixed per meaning.
SOLAR, HOME, GRID, SOLD = "#d95926", "#3987e5", "#199e70", "#c98500"
BLUE, ORANGE, AQUA, VIOLET = "#3987e5", "#d95926", "#199e70", "#9085e9"
NEUTRAL, NEUTRAL_DARK, MUTED = "#8a8984", "#383835", "#6b6a65"
GOOD, WARNING, SERIOUS, CRITICAL = "#0ca30c", "#fab219", "#ec835a", "#d03b3b"

def steps(*pairs):
    return {"mode": "absolute", "steps": [{"color": c, "value": v} for v, c in pairs]}

# Temperature: diverging blue <-> red around a neutral "comfortable" band (21-24 °C).
TEMP = steps((None, "#86b6ef"), (17, "#3987e5"), (19, "#256abf"), (21, MUTED), (24, "#b04848"), (26, "#d05a5a"), (28, "#e66767"))
# UV index, WHO categories: low, moderate, high, very high, extreme.
UV = steps((None, GOOD), (3, WARNING), (6, SERIOUS), (8, CRITICAL), (11, VIOLET))
SHARE = steps((None, SERIOUS), (40, WARNING), (70, GOOD))   # higher is better
ERRORS = steps((None, GOOD), (1, WARNING), (5, CRITICAL))   # lower is better

STEP = "$__interval_ms / 1000.0"
RANGE = f"$__timeFrom(), $__timeTo(), {STEP}"
# Daily values at the day's midday, kept inside the range shown (a day's midnight is often outside
# a short range, e.g. the last 12 hours).
DAY_POINT = "greatest(least(time + INTERVAL '12 hours', $__timeTo()::timestamptz), $__timeFrom()::timestamptz)"
# Weather comes every 10 minutes: start an hour early so a short range still has a line and a value.
WEATHER_RANGE = f"$__timeFrom()::timestamptz - INTERVAL '1 hour', $__timeTo(), {STEP}"
TODAY = "time_bucket(INTERVAL '1 day', now(), '$tz')"
ZONES_NOW = ("SELECT DISTINCT ON (zone) zone, name, temp, setpoint FROM izone_zone_series(now() - INTERVAL '20 minutes', now(), 600) "
             "WHERE temp IS NOT NULL ORDER BY zone, time DESC")

def target(sql, fmt="time_series", ref="A"):
    return {"refId": ref, "datasource": DS, "editorMode": "code", "rawQuery": True, "format": fmt, "rawSql": sql}

def color_of(name, color, dashed=False, fill=None, width=None):
    props = [{"id": "color", "value": {"mode": "fixed", "fixedColor": color}}]
    if dashed: props.append({"id": "custom.lineStyle", "value": {"fill": "dash", "dash": [8, 6]}})
    if fill is not None: props.append({"id": "custom.fillOpacity", "value": fill})
    if width is not None: props.append({"id": "custom.lineWidth", "value": width})
    return {"matcher": {"id": "byName", "options": name}, "properties": props}

def scheme(name, thresholds):
    """A series coloured along its values by a threshold scale (e.g. temperature)."""
    return {"matcher": {"id": "byName", "options": name}, "properties": [
        {"id": "color", "value": {"mode": "thresholds"}}, {"id": "thresholds", "value": thresholds},
        {"id": "custom.gradientMode", "value": "scheme"}]}

def text_mapping(values):
    """Colours for states given as text (a state timeline colours numbers by threshold instead)."""
    return [{"type": "value", "options": {t: {"color": c, "index": i} for i, (_, t, c) in enumerate(values)}}]

def sql_case(column, values):
    return "CASE " + column + " " + " ".join(f"WHEN {k} THEN '{t}'" for k, t, _ in values) + f" ELSE 'Code ' || {column} END"

def mapping(values):
    return [{"type": "value", "options": {str(k): {"text": t, "color": c, "index": i} for i, (k, t, c) in enumerate(values)}}]

AIRCON_MODES = [(0, "Off", NEUTRAL_DARK), (1, "Cooling", "#3987e5"), (2, "Heating", "#d95926"), (3, "Fan only", NEUTRAL),
                (4, "Drying", "#199e70"), (5, "Auto", VIOLET), (6, "Exhaust", NEUTRAL), (7, "Pump only", NEUTRAL)]
FAN_SPEEDS = [(0, "Off", NEUTRAL_DARK), (1, "Low", "#184f95"), (2, "Medium", "#2a78d6"), (3, "High", "#6da7ec"),
              (4, "Auto", VIOLET), (5, "Top", "#b7d3f6")]
ZONE_MODES = [(1, "Open", AQUA), (2, "Closed", NEUTRAL_DARK), (3, "Auto", BLUE), (4, "Override", SOLD), (5, "Constant", VIOLET)]

class Grid:
    def __init__(self): self.y, self.x, self.h, self.id = 0, 0, 0, 0
    def place(self, w, h):
        if self.x + w > 24: self.y += self.h; self.x, self.h = 0, 0
        pos = {"x": self.x, "y": self.y, "w": w, "h": h}
        self.x += w; self.h = max(self.h, h); self.id += 1
        return pos, self.id
    def row(self, title, collapsed=False):
        if self.x: self.y += self.h; self.x, self.h = 0, 0
        self.id += 1
        p = {"type": "row", "title": title, "collapsed": collapsed, "id": self.id, "gridPos": {"x": 0, "y": self.y, "w": 24, "h": 1}, "panels": []}
        self.y += 1
        return p

def base(g, kind, title, w, h, targets, desc):
    pos, i = g.place(w, h)
    return {"type": kind, "id": i, "title": title, "description": desc, "gridPos": pos, "datasource": DS, "targets": targets}

def timeseries(g, title, targets, unit, w=12, h=8, overrides=(), desc="", color=None, decimals=None, min_=None, max_=None,
               bars=False, legend=True, fill=0, stack=False, thresholds=None):
    p = base(g, "timeseries", title, w, h, targets, desc)
    d = {"unit": unit, "color": color or {"mode": "palette-classic-by-name"},
         "custom": {"drawStyle": "bars" if bars else "line", "lineWidth": 2, "fillOpacity": 85 if bars else fill,
                    "gradientMode": "opacity" if fill else "none", "showPoints": "auto", "lineInterpolation": "smooth",
                    "spanNulls": True, "axisBorderShow": False, "axisSoftMin": None,
                    "stacking": {"mode": "normal" if stack else "none", "group": "A"}}}
    if decimals is not None: d["decimals"] = decimals
    if min_ is not None: d["min"] = min_
    if max_ is not None: d["max"] = max_
    if thresholds: d["thresholds"] = thresholds
    p["fieldConfig"] = {"defaults": d, "overrides": list(overrides)}
    p["options"] = {"legend": {"showLegend": legend, "displayMode": "list", "placement": "bottom", "calcs": []},
                    "tooltip": {"mode": "multi", "sort": "desc"}}
    return p

def stat(g, title, sql, unit, w=3, h=5, decimals=1, thresholds=None, fixed=None, mappings=(), desc="", spark=True,
         color_mode="none", text_mode="value", fmt="time_series", values=False):
    p = base(g, "stat", title, w, h, [target(sql, fmt)], desc)
    color = {"mode": "fixed", "fixedColor": fixed} if fixed else {"mode": "thresholds"}
    d = {"unit": unit, "decimals": decimals, "color": color, "mappings": list(mappings), "noValue": "–",
         "thresholds": thresholds or steps((None, NEUTRAL))}
    p["fieldConfig"] = {"defaults": d, "overrides": []}
    p["options"] = {"reduceOptions": {"calcs": ["lastNotNull"], "fields": "", "values": values}, "colorMode": color_mode,
                    "graphMode": "area" if spark else "none", "textMode": text_mode, "justifyMode": "center",
                    "wideLayout": True, "showPercentChange": False, "orientation": "auto"}
    return p

def gauge(g, title, sql, unit, thresholds, w=4, h=6, desc="", min_=0, max_=100):
    p = base(g, "gauge", title, w, h, [target(sql, "table")], desc)
    p["fieldConfig"] = {"defaults": {"unit": unit, "decimals": 0, "min": min_, "max": max_, "noValue": "–",
                                     "color": {"mode": "thresholds"}, "thresholds": thresholds}, "overrides": []}
    p["options"] = {"reduceOptions": {"calcs": ["lastNotNull"], "fields": "", "values": False},
                    "showThresholdMarkers": True, "showThresholdLabels": False, "minVizHeight": 75, "minVizWidth": 75, "sizing": "auto"}
    return p

def bargauge(g, title, sql, unit, w, h, desc="", thresholds=None, overrides=(), min_=None, max_=None, decimals=1, mode="gradient"):
    p = base(g, "bargauge", title, w, h, [target(sql, "table")], desc)
    d = {"unit": unit, "decimals": decimals, "color": {"mode": "thresholds"} if thresholds else {"mode": "palette-classic"},
         "thresholds": thresholds or steps((None, NEUTRAL)), "noValue": "–"}
    if min_ is not None: d["min"] = min_
    if max_ is not None: d["max"] = max_
    p["fieldConfig"] = {"defaults": d, "overrides": list(overrides)}
    p["options"] = {"orientation": "horizontal", "displayMode": mode, "valueMode": "text", "namePlacement": "left",
                    "showUnfilled": True, "sizing": "auto", "minVizHeight": 16, "maxVizHeight": 34, "minVizWidth": 8,
                    "reduceOptions": {"calcs": ["lastNotNull"], "fields": "", "values": True}, "legend": {"showLegend": False}}
    return p

def timeline(g, title, sql, w, h, desc="", mappings=(), thresholds=None, show_values="auto", legend=True, unit="none", decimals=None):
    p = base(g, "state-timeline", title, w, h, [target(sql)], desc)
    d = {"unit": unit, "mappings": list(mappings), "color": {"mode": "thresholds"},
         "thresholds": thresholds or steps((None, NEUTRAL)), "custom": {"lineWidth": 0, "fillOpacity": 90}}
    if decimals is not None: d["decimals"] = decimals
    p["fieldConfig"] = {"defaults": d, "overrides": []}
    p["options"] = {"mergeValues": True, "showValue": show_values, "alignValue": "center", "rowHeight": 0.85,
                    "legend": {"showLegend": legend, "displayMode": "list", "placement": "bottom"},
                    "tooltip": {"mode": "single", "sort": "none"}}
    return p

def barchart(g, title, sql, unit, overrides, w=12, h=8, desc="", stacking="none"):
    p = base(g, "barchart", title, w, h, [target(sql, "table")], desc)
    p["fieldConfig"] = {"defaults": {"unit": unit, "decimals": 1, "min": 0, "color": {"mode": "palette-classic"},
                                     "custom": {"fillOpacity": 90, "lineWidth": 0, "gradientMode": "none", "axisBorderShow": False}},
                        "overrides": overrides}
    p["options"] = {"xField": "time", "orientation": "vertical", "groupWidth": 0.75, "barWidth": 0.9, "barRadius": 0.15,
                    "showValue": "never", "stacking": stacking, "xTickLabelRotation": 0, "xTickLabelSpacing": 100,
                    "legend": {"showLegend": True, "displayMode": "list", "placement": "bottom", "calcs": ["sum"]},
                    "tooltip": {"mode": "multi", "sort": "none"}}
    return p

def table(g, title, sql, w=12, h=8, desc="", overrides=()):
    p = base(g, "table", title, w, h, [target(sql, "table")], desc)
    p["fieldConfig"] = {"defaults": {"custom": {"align": "auto", "cellOptions": {"type": "auto"}}}, "overrides": list(overrides)}
    p["options"] = {"showHeader": True, "cellHeight": "sm", "footer": {"show": False}}
    return p

def cell_colors(column, values):
    return {"matcher": {"id": "byName", "options": column}, "properties": [
        {"id": "custom.cellOptions", "value": {"type": "color-text"}},
        {"id": "mappings", "value": [{"type": "value", "options": {k: {"color": c, "index": i} for i, (k, c) in enumerate(values)}}]}]}

TZ_VAR = {"name": "tz", "label": "Time zone", "type": "query", "hide": 2, "datasource": DS, "refresh": 1,
          "query": "SELECT coalesce((SELECT value FROM izone_info WHERE key = 'timezone'), 'UTC')", "definition": "",
          "includeAll": False, "multi": False, "current": {}, "options": [], "sort": 0}
ZONE_VAR = {"name": "zone", "label": "Zones", "type": "query", "hide": 2, "datasource": DS, "refresh": 2,
            "query": "SELECT zone AS __value, coalesce(izone_pretty(last(name, bucket)), 'Zone ' || (zone + 1)) AS __text "
                     "FROM zone_5m WHERE bucket > now() - INTERVAL '30 days' AND temp IS NOT NULL GROUP BY zone ORDER BY zone",
            "definition": "", "includeAll": True, "multi": True, "allValue": None,
            "current": {"selected": True, "text": ["All"], "value": ["$__all"]}, "options": [], "sort": 0}

def dashboard(uid, title, desc, panels, variables=(), links=()):
    return {"uid": uid, "title": title, "description": desc, "tags": ["izone"], "timezone": "browser", "editable": False,
            "graphTooltip": 1, "refresh": "30s", "schemaVersion": 39, "version": 1, "time": {"from": "now-24h", "to": "now"},
            "timepicker": {"refresh_intervals": ["10s", "30s", "1m", "5m", "15m"]}, "fiscalYearStartMonth": 0, "liveNow": False,
            "templating": {"list": list(variables)}, "annotations": {"list": []}, "links": list(links), "panels": panels}

def link(title, uid, icon="dashboard"):
    return {"title": title, "type": "link", "url": f"/d/{uid}", "icon": icon, "keepTime": True, "includeVars": False,
            "targetBlank": False, "asDropdown": False, "tags": []}

# ============================================================ iZone
g, P = Grid(), []
# --- Now: one tile each, with the range as a sparkline -------------------------------------------
P.append(stat(g, "Inside", f"SELECT time, temp FROM izone_system_series({RANGE})", "celsius", thresholds=TEMP,
              desc="The controller's temperature. Colour: blue cool, grey comfortable (21–24 °C), red warm."))
P.append(stat(g, "Outside", f"SELECT time, temp FROM izone_weather_series({WEATHER_RANGE})", "celsius", thresholds=TEMP,
              desc="From the weather service, every 10 minutes."))
P.append(stat(g, "Aircon", "SELECT time, CASE WHEN sys_on THEN mode ELSE 0 END AS state FROM system_snapshots "
              "WHERE time > now() - INTERVAL '15 minutes' ORDER BY time DESC LIMIT 1", "none", decimals=0, spark=False,
              mappings=mapping(AIRCON_MODES), color_mode="background", desc="What the aircon is doing now."))
P.append(stat(g, "Setpoint", f"SELECT time, setpoint FROM izone_system_series({RANGE})", "celsius", fixed=ORANGE,
              desc="The temperature the controller is aiming for."))
P.append(stat(g, "Fan", "SELECT time, CASE WHEN sys_on THEN fan ELSE 0 END AS fan FROM system_snapshots "
              "WHERE time > now() - INTERVAL '15 minutes' ORDER BY time DESC LIMIT 1", "none", decimals=0, spark=False,
              mappings=mapping(FAN_SPEEDS), color_mode="background"))
P.append(stat(g, "Solar", f"SELECT time, pv_w FROM izone_solar_series({RANGE})", "watt", decimals=1, fixed=SOLAR,
              desc="What the panels are producing."))
P.append(stat(g, "Home use", f"SELECT time, load_w FROM izone_solar_series({RANGE})", "watt", decimals=1, fixed=HOME,
              desc="What the house is using, aircon included."))
P.append(stat(g, "Grid", f"SELECT time, grid_w FROM izone_solar_series({RANGE})", "watt", decimals=1,
              thresholds=steps((None, GOOD), (0, GRID)),
              desc="Below zero (green): exporting to the grid. Above zero: importing from it."))
# --- Today ----------------------------------------------------------------------------------------
P.append(bargauge(g, "Today", f"SELECT 'Solar' AS name, sum(pv_w) / 12000 AS kwh FROM solar_5m WHERE bucket >= {TODAY} "
                  f"UNION ALL SELECT 'Home use', sum(load_w) / 12000 FROM solar_5m WHERE bucket >= {TODAY} "
                  f"UNION ALL SELECT 'Import from grid', sum(import_w) / 12000 FROM solar_5m WHERE bucket >= {TODAY} "
                  f"UNION ALL SELECT 'Export to grid', sum(export_w) / 12000 FROM solar_5m WHERE bucket >= {TODAY}",
                  "kwatth", w=7, h=6, mode="basic", min_=0,
                  overrides=[color_of("Solar", SOLAR), color_of("Home use", HOME), color_of("Import from grid", GRID), color_of("Export to grid", SOLD)],
                  desc="Energy since midnight, from 5-minute averages."))
P.append(gauge(g, "Self-sufficiency today", f"SELECT 100 * (1 - sum(import_w) / nullif(sum(load_w), 0)) FROM solar_5m WHERE bucket >= {TODAY}",
               "percent", SHARE, desc="Share of the home's energy today that didn't come from the grid."))
P.append(gauge(g, "Solar used at home", f"SELECT 100 * (1 - sum(export_w) / nullif(sum(pv_w), 0)) FROM solar_5m WHERE bucket >= {TODAY}",
               "percent", SHARE, desc="Share of today's solar used in the house rather than exported to the grid."))
P.append(stat(g, "Aircon today", f"SELECT sum(on_fraction) / 12 AS hours FROM system_5m WHERE bucket >= {TODAY}", "h",
              w=3, h=6, spark=False, fmt="table", desc="Hours the aircon has run since midnight."))
# Warmest vs coolest: names in the series names (time_series format splits by "metric"), so the
# overrides can colour the temperatures by the temperature scale and the gap by how even it is.
SPREAD = steps((None, GOOD), (2, WARNING), (4, SERIOUS))
WC = f"WITH z AS ({ZONES_NOW}), w AS (SELECT name, temp FROM z ORDER BY temp DESC LIMIT 1), c AS (SELECT name, temp FROM z ORDER BY temp LIMIT 1) "
p = stat(g, "Warmest vs coolest", WC + "SELECT now() AS time, 'Warmest · ' || w.name AS metric, w.temp AS value FROM w",
         "celsius", w=6, h=6, spark=False, thresholds=TEMP, text_mode="value_and_name", color_mode="value",
         desc="The warmest and coolest zones with a sensor, and how far apart they are: green within 2 °C, amber 2–4 °C, red over 4 °C.")
# One query each, so they show in this order (one query would be sorted by name).
p["targets"] += [target(WC + "SELECT now() AS time, 'Coolest · ' || c.name AS metric, c.temp AS value FROM c", ref="B"),
                 target(WC + "SELECT now() AS time, 'Difference' AS metric, w.temp - c.temp AS value FROM w, c", ref="C")]
p["fieldConfig"]["overrides"] = [{"matcher": {"id": "byName", "options": "Difference"}, "properties": [
    {"id": "thresholds", "value": SPREAD}, {"id": "unit", "value": "celsius"}]}]
p["options"]["orientation"] = "horizontal"
P.append(p)
# --- Comfort --------------------------------------------------------------------------------------
P.append(g.row("Comfort"))
P.append(bargauge(g, "Zones now", f"SELECT name, temp FROM ({ZONES_NOW}) z ORDER BY zone", "celsius", w=7, h=11,
                  thresholds=TEMP, min_=14, max_=32, mode="basic", desc="Each zone with a sensor. Colour: blue cool, grey comfortable, red warm."))
P.append(timeseries(g, "Zones and outside", [
    target(f"SELECT time, name AS metric, temp FROM izone_zone_series({RANGE}) WHERE temp IS NOT NULL ORDER BY 1"),
    target(f"SELECT time, temp AS \"Outside\" FROM izone_weather_series({WEATHER_RANGE})", ref="B")],
    "celsius", w=17, h=11, decimals=1, overrides=[color_of("Outside", NEUTRAL, dashed=True, width=3)],
    desc="Every zone with a working sensor. Outside (dashed) is from the weather service."))
P.append(timeline(g, "Aircon", "SELECT t AS time, " + sql_case("m", AIRCON_MODES) + " AS \"Mode\", " + sql_case("f", FAN_SPEEDS) + " AS \"Fan\" FROM ("
                  "SELECT $__timeGroup(time, $__interval) AS t, last(CASE WHEN sys_on THEN mode ELSE 0 END, time) AS m, "
                  "last(CASE WHEN sys_on THEN fan ELSE 0 END, time) AS f FROM system_snapshots WHERE $__timeFilter(time) GROUP BY 1) s ORDER BY 1",
                  w=24, h=5, mappings=text_mapping(AIRCON_MODES) + text_mapping(FAN_SPEEDS), desc="Mode and fan speed over time."))
# Which zone the controller follows (iZone's control zone): a row per zone, like the dampers.
FOLLOW = [(0, "Followed, aircon on", BLUE), (1, "Followed, aircon off", MUTED), (2, "Not followed", "transparent")]
p = timeline(g, "Controller following", "SELECT t AS time, n AS metric, st AS state FROM ("
             f"SELECT time AS t, zone AS z, name AS n, state AS st FROM izone_control_zone({RANGE})) s ORDER BY 1, z",
             w=16, h=9, mappings=text_mapping(FOLLOW), show_values="never",
             desc="Which zone the controller is following (iZone's control zone). When the zones control the system, iZone "
                  "follows the zone that needs it most. Blue: followed while the aircon ran; grey: followed while it was off.")
p["fieldConfig"]["defaults"]["displayName"] = "${__series.name}"
p["transformations"] = [{"id": "partitionByValues", "options": {"fields": ["metric"], "keepFields": False, "naming": {"asLabels": False}}}]
P.append(p)
p = bargauge(g, "Time as control zone", "SELECT name, share FROM izone_control_share($__timeFrom(), $__timeTo())", "percent",
             w=8, h=9, decimals=0, min_=0, max_=100, mode="basic",
             desc="Each zone's share of the aircon's running time in this range while the controller followed it: "
                  "the rooms that drove the aircon most.")
p["fieldConfig"]["defaults"]["color"] = {"mode": "fixed", "fixedColor": BLUE}
p["options"]["text"] = {"titleSize": 14, "valueSize": 16}
P.append(p)
P.append(timeline(g, "Zone dampers", "SELECT t AS time, n AS metric, " + sql_case("m", ZONE_MODES) + " AS mode FROM ("
                  "SELECT $__timeGroup(time, $__interval) AS t, zone AS z, coalesce(izone_pretty(last(name, time)), 'Zone ' || (zone + 1)) AS n, "
                  "last(mode, time) AS m FROM zone_snapshots WHERE $__timeFilter(time) GROUP BY 1, zone) s ORDER BY 1, z",
                  w=24, h=9, mappings=text_mapping(ZONE_MODES),
                  desc="Each zone's setting: Auto (the controller opens and closes it to reach the zone's setpoint), Open, Closed, Override or Constant."))
# Text states aren't pivoted by zone automatically: split the rows into one series per zone.
P[-1]["fieldConfig"]["defaults"]["displayName"] = "${__series.name}"   # the zone, not "mode <zone>"
P[-1]["transformations"] = [{"id": "partitionByValues", "options": {"fields": ["metric"], "keepFields": False, "naming": {"asLabels": False}}}]
# --- Temperatures ---------------------------------------------------------------------------------
P.append(g.row("Temperatures"))
P.append(timeseries(g, "Controller", [target(f"SELECT time, temp AS \"Inside\", setpoint AS \"Setpoint\", supply AS \"Supply air\" FROM izone_system_series({RANGE})")],
    "celsius", w=12, h=9, decimals=1, color={"mode": "fixed", "fixedColor": BLUE},
    overrides=[scheme("Inside", TEMP), color_of("Setpoint", ORANGE, dashed=True), color_of("Supply air", AQUA)],
    desc="The controller's temperature (coloured by temperature), its setpoint, and the air coming out of the vents."))
P.append(timeseries(g, "Outside", [target(f"SELECT time, temp AS \"Temperature\", feels_like AS \"Feels like\" FROM izone_weather_series({WEATHER_RANGE})")],
    "celsius", w=12, h=9, decimals=1, color={"mode": "fixed", "fixedColor": NEUTRAL},
    overrides=[scheme("Temperature", TEMP), color_of("Feels like", NEUTRAL, dashed=True)],
    desc="Outside temperature, coloured by temperature, and what it feels like (dashed)."))
# --- Energy ---------------------------------------------------------------------------------------
P.append(g.row("Energy"))
P.append(timeseries(g, "Power", [target(f"SELECT time, pv_w AS \"Solar\", load_w AS \"Home use\", grid_w AS \"Grid\" FROM izone_solar_series({RANGE})")],
    "watt", w=24, h=10, decimals=1, color={"mode": "fixed", "fixedColor": NEUTRAL},
    overrides=[color_of("Solar", SOLAR, fill=25), color_of("Home use", HOME), color_of("Grid", GRID, fill=12)],
    desc="Solar production (shaded), what the house uses, and the grid: above zero importing from it, below zero exporting to it."))
P[-1]["fieldConfig"]["defaults"]["custom"]["gradientMode"] = "opacity"
def daily(g, title, sql, unit, bars, trends, desc, w=12, h=9, stack=False, below=(), min_=None):
    """Bars per day (stacked when `stack`) and dashed 7-day trend lines, on one axis. `below`:
    series drawn below the axis (their values stay positive in the tooltip)."""
    overrides = [color_of(label, color) for label, color in bars]
    for label, color in trends:
        o = color_of(label, color, dashed=True, width=3)
        o["properties"] += [{"id": "custom.drawStyle", "value": "line"}, {"id": "custom.fillOpacity", "value": 0},
                            {"id": "custom.showPoints", "value": "never"}, {"id": "custom.stacking", "value": {"mode": "none", "group": "A"}}]
        overrides.append(o)
    for label in below:
        overrides.append({"matcher": {"id": "byName", "options": label}, "properties": [{"id": "custom.transform", "value": "negative-Y"}]})
    p = timeseries(g, title, [target(sql)], unit, w=w, h=h, decimals=1, bars=True, stack=stack, min_=min_,
                   color={"mode": "fixed", "fixedColor": NEUTRAL}, overrides=overrides, desc=desc)
    p["fieldConfig"]["defaults"]["custom"].update({"barAlignment": 0, "barWidthFactor": 0.6})
    p["options"]["tooltip"]["sort"] = "none"
    return p

# Per day with 7-day trends: the week before the range is read too, so the first days' trends are full.
DAILY = ("WITH d AS (SELECT time, load_kwh, greatest(load_kwh - import_kwh, 0) AS from_solar, import_kwh, export_kwh "
         "FROM izone_daily($__timeFrom()::timestamptz - INTERVAL '7 days', $__timeTo(), '$tz')), "
         "t AS (SELECT *, avg(load_kwh) OVER w AS load_t, avg(import_kwh) OVER w AS import_t, avg(export_kwh) OVER w AS export_t "
         "FROM d WINDOW w AS (ORDER BY time RANGE BETWEEN INTERVAL '6 days' PRECEDING AND CURRENT ROW)) ")
DAILY_RANGE = "FROM t WHERE time >= time_bucket(INTERVAL '1 day', $__timeFrom()::timestamptz, '$tz') ORDER BY 1"
P.append(daily(g, "Energy use per day",
    DAILY + f"SELECT {DAY_POINT} AS time, from_solar AS \"From solar\", import_kwh AS \"Import from grid\", "
    f"load_t AS \"Home use (7-day trend)\" {DAILY_RANGE}", "kwatth",
    bars=[("From solar", SOLAR), ("Import from grid", GRID)], trends=[("Home use (7-day trend)", HOME)], stack=True, w=9, min_=0,
    desc="The home's energy use per day: the whole bar is the total, split into what came straight from the solar "
         "and what was imported from the grid. The dashed line is the 7-day trend of the total."))
P.append(daily(g, "Grid per day",
    DAILY + f"SELECT {DAY_POINT} AS time, import_kwh AS \"Import from grid\", export_kwh AS \"Export to grid\", "
    f"import_t AS \"Import (7-day trend)\", export_t AS \"Export (7-day trend)\" {DAILY_RANGE}", "kwatth",
    bars=[("Import from grid", GRID), ("Export to grid", SOLD)], trends=[("Import (7-day trend)", GRID), ("Export (7-day trend)", SOLD)],
    below=("Export to grid", "Export (7-day trend)"), w=9,
    desc="Energy imported from the grid (above the line) and solar exported to it (below), per day, with 7-day trends."))
P.append(barchart(g, "Aircon hours per day", "SELECT time, ac_hours AS \"Hours on\" FROM izone_daily($__timeFrom(), $__timeTo(), '$tz') ORDER BY 1",
    "h", [color_of("Hours on", BLUE)], w=6, h=9))
# --- Efficiency: daily bars, each with its 7-day trend (dashed line, same colour, same axis) -------
EFF = "FROM izone_efficiency_daily($__timeFrom(), $__timeTo(), '$tz')"


NEEDS_BASELINE = "No estimate yet: izone needs to see the aircon off for an hour to learn the home's use without it"

def with_trend(g, title, columns, unit, desc, w=12, h=9, min_=None, max_=None, stack=False, extra=(), no_value=None):
    """columns: (column, trend column or None, label, colour). Each day as a dot (stacked bars when
    `stack`: bars for several series side by side would overlap), its 7-day trend as a dashed line."""
    sel = ", ".join(f'{c} AS "{label}"' + (f', {t} AS "{label} (7-day trend)"' if t else "") for c, t, label, _ in columns)
    overrides = []
    for c, t, label, color in columns:
        o = color_of(label, color)
        if not stack:
            o["properties"] += [{"id": "custom.drawStyle", "value": "points"}, {"id": "custom.pointSize", "value": 10}]
        overrides.append(o)
        if t:
            o = color_of(f"{label} (7-day trend)", color, dashed=True, width=3)
            o["properties"] += [{"id": "custom.drawStyle", "value": "line"}, {"id": "custom.fillOpacity", "value": 0},
                                {"id": "custom.showPoints", "value": "never"},
                                {"id": "custom.stacking", "value": {"mode": "none", "group": "A"}}]
            overrides.append(o)
    # Rows with nothing to draw are left out, so an empty chart shows its message (Grafana shows
    # "no value" only when there are no rows at all).
    shown = [x for c, t, _, _ in columns for x in (c, t) if x and not x.startswith("NULL")]
    p = timeseries(g, title, [target(f"SELECT {DAY_POINT} AS time, {sel} {EFF} WHERE coalesce({', '.join(shown)}) IS NOT NULL ORDER BY 1")], unit, w=w, h=h, decimals=1, min_=min_, max_=max_,
                   bars=True, stack=stack, color={"mode": "fixed", "fixedColor": NEUTRAL}, overrides=list(overrides) + list(extra), desc=desc)
    if no_value:
        p["fieldConfig"]["defaults"]["noValue"] = no_value
    p["fieldConfig"]["defaults"]["custom"]["barAlignment"] = 0
    p["fieldConfig"]["defaults"]["custom"]["barWidthFactor"] = 0.6
    p["options"]["tooltip"]["sort"] = "none"
    return p

P.append(g.row("Efficiency"))
P.append(with_trend(g, "Aircon efficiency", [("cooling_eff", "cooling_eff_trend", "Cooling", BLUE), ("heating_eff", "heating_eff_trend", "Heating", ORANGE)],
    "suffix: °C·h/kWh",
    "Estimated. How many degrees the aircon held the house away from the outside temperature, for how long, per kWh "
    "(e.g. 10 °C below outside for 5 hours on 10 kWh = 5). Higher is better. Aircon energy is the home's use above its "
    "average while the aircon was off that day. Days with under half an hour or 0.5 kWh of running are left out.",
    no_value=NEEDS_BASELINE))
P.append(with_trend(g, "Aircon energy (estimated)", [("cooling_kwh", None, "Cooling", BLUE), ("heating_kwh", None, "Heating", ORANGE),
                                                     ("NULL::float8", "aircon_kwh_trend", "Total", NEUTRAL)],
    "kwatth", "Estimated aircon energy per day: the home's use above its average while the aircon was off that day "
    "(or the previous week's, on days it barely stopped). "
    "The dashed line is the 7-day trend of the total.", min_=0, stack=True, no_value=NEEDS_BASELINE,
    extra=[{"matcher": {"id": "byName", "options": "Total"}, "properties": [{"id": "custom.hideFrom", "value": {"legend": True, "tooltip": True, "viz": True}}]}]))
P.append(with_trend(g, "Energy efficiency", [("self_sufficiency", "self_sufficiency_trend", "Self-sufficiency", BLUE),
                                             ("solar_used", "solar_used_trend", "Solar used at home", ORANGE)],
    "percent", "Self-sufficiency: share of the home's energy that didn't come from the grid. Solar used at home: share of the "
    "solar used in the house rather than exported to the grid. Higher is better for both.", min_=0, max_=100))
P.append(with_trend(g, "Coil temperature difference", [("cooling_delta", "cooling_delta_trend", "Cooling", BLUE),
                                                       ("heating_delta", "heating_delta_trend", "Heating", ORANGE)],
    "celsius", "Measured. How much colder (cooling) or warmer (heating) the air from the vents is than the room while "
    "running. A difference that shrinks over weeks can mean a dirty filter or the system losing performance.", min_=0))

# --- Weather --------------------------------------------------------------------------------------
P.append(g.row("Weather"))
P.append(timeseries(g, "UV index", [target(f"SELECT time, uv AS \"UV\" FROM izone_weather_series({WEATHER_RANGE})")],
    "none", w=12, h=7, decimals=1, min_=0, legend=False, fill=20, overrides=[scheme("UV", UV)],
    desc="Coloured by the UV index categories: green low, yellow moderate, orange high, red very high, violet extreme."))
P.append(timeseries(g, "Humidity", [target(f"SELECT time, humidity AS \"Humidity\" FROM izone_weather_series({WEATHER_RANGE})")],
    "percent", w=12, h=7, decimals=0, min_=0, max_=100, legend=False, fill=20, color={"mode": "fixed", "fixedColor": BLUE}))
# --- Each zone (open) ------------------------------------------------------------------------
zones_row = g.row("Each zone")
zp = timeseries(g, "${zone:text}", [target(f"SELECT time, temp AS \"Temperature\", setpoint AS \"Setpoint\" FROM izone_zone_series({RANGE}) WHERE zone = $zone ORDER BY 1")],
    "celsius", w=8, h=7, color={"mode": "fixed", "fixedColor": NEUTRAL}, fill=15,
    overrides=[scheme("Temperature", TEMP), color_of("Setpoint", NEUTRAL, dashed=True, fill=0)],
    desc="This zone's temperature (coloured by temperature) and its setpoint (dashed).")
zp.update({"repeat": "zone", "repeatDirection": "h", "maxPerRow": 3})
P.append(zones_row)
P.append(zp)
home = dashboard("izone", "iZone", "Climate, zones, solar and energy, recorded by izone web.", P, [TZ_VAR, ZONE_VAR],
                 [link("iZone service", "izone-service", "bolt")])

# ============================================================ iZone service
g, P = Grid(), []
P.append(stat(g, "Uptime", "SELECT time, uptime_seconds FROM process_stats ORDER BY time DESC LIMIT 1", "s", w=4, h=4,
              spark=False, fmt="table", decimals=1, desc="Since izone web last started."))
P.append(stat(g, "Requests", "SELECT count(*) FROM http_requests WHERE $__timeFilter(time)", "short", w=4, h=4, spark=False,
              fmt="table", decimals=0, desc="Web UI and API requests in the time range."))
P.append(stat(g, "Failed requests", "SELECT 100.0 * count(*) FILTER (WHERE status >= 500) / nullif(count(*), 0) FROM http_requests WHERE $__timeFilter(time)",
              "percent", w=4, h=4, spark=False, fmt="table", decimals=1, thresholds=ERRORS, color_mode="value",
              desc="Share of requests that failed (5xx), usually the controller or inverter not answering."))
P.append(stat(g, "Median response", "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY duration_ms) FROM http_requests WHERE $__timeFilter(time)",
              "ms", w=4, h=4, spark=False, fmt="table", decimals=0))
P.append(stat(g, "Memory", "SELECT time, rss_bytes FROM process_stats WHERE $__timeFilter(time) ORDER BY time", "bytes", w=4, h=4,
              fixed=BLUE, decimals=1, desc="izone web's memory in use."))
P.append(stat(g, "Errors", "SELECT count(*) FROM errors WHERE $__timeFilter(time)", "short", w=4, h=4, spark=False, fmt="table",
              decimals=0, thresholds=steps((None, GOOD), (1, WARNING), (20, CRITICAL)), color_mode="value",
              desc="Controller, inverter and weather errors in the time range."))
P.append(timeseries(g, "Requests per minute", [target(
    "SELECT $__timeGroupAlias(time, $__interval), (status / 100) || 'xx' AS metric, count(*) * 60.0 / ($__interval_ms / 1000.0) AS value "
    "FROM http_requests WHERE $__timeFilter(time) GROUP BY 1, 2 ORDER BY 1")],
    "reqpm", decimals=1, min_=0, fill=30, stack=True, color={"mode": "fixed", "fixedColor": NEUTRAL},
    overrides=[color_of("2xx", BLUE), color_of("3xx", AQUA), color_of("4xx", WARNING), color_of("5xx", CRITICAL)],
    desc="Requests by result, stacked: 2xx fine, 4xx refused or not found, 5xx failed (often the controller not answering)."))
P.append(timeseries(g, "Response time", [target(
    "SELECT $__timeGroupAlias(time, $__interval), percentile_cont(0.5) WITHIN GROUP (ORDER BY duration_ms) AS \"Median\", "
    "percentile_cont(0.95) WITHIN GROUP (ORDER BY duration_ms) AS \"95th percentile\" "
    "FROM http_requests WHERE $__timeFilter(time) GROUP BY 1 ORDER BY 1")],
    "ms", min_=0, color={"mode": "fixed", "fixedColor": NEUTRAL},
    overrides=[color_of("Median", BLUE, fill=15), color_of("95th percentile", ORANGE)]))
CPU = ("SELECT $__timeGroupAlias(time, $__interval), avg(izone) AS \"izone\", avg(container) AS \"Container\" FROM ("
       " SELECT time,"
       "  100 * (cpu_seconds - lag(cpu_seconds) OVER w) / nullif(extract(epoch FROM time - lag(time) OVER w), 0) AS izone,"
       "  100 * (container_cpu_seconds - lag(container_cpu_seconds) OVER w) / nullif(extract(epoch FROM time - lag(time) OVER w), 0) AS container"
       " FROM process_stats WHERE time BETWEEN $__timeFrom()::timestamptz - INTERVAL '5 minutes' AND $__timeTo() WINDOW w AS (ORDER BY time)"
       ") c WHERE $__timeFilter(time) AND izone >= 0 AND (container IS NULL OR container >= 0) GROUP BY 1 ORDER BY 1")
P.append(timeseries(g, "CPU", [target(CPU)], "percent", decimals=1, min_=0, color={"mode": "fixed", "fixedColor": NEUTRAL},
    overrides=[color_of("izone", BLUE, fill=15), color_of("Container", ORANGE)],
    desc="100% = one CPU core. Container: everything in izone's container (or its session, outside Docker)."))
P.append(timeseries(g, "Memory", [target(
    "SELECT $__timeGroupAlias(time, $__interval), avg(rss_bytes) AS \"izone\", avg(container_memory_bytes) AS \"Container\", "
    "avg(container_memory_limit_bytes) AS \"Container limit\" FROM process_stats WHERE $__timeFilter(time) GROUP BY 1 ORDER BY 1")],
    "bytes", decimals=0, min_=0, color={"mode": "fixed", "fixedColor": NEUTRAL},
    overrides=[color_of("izone", BLUE, fill=15), color_of("Container", ORANGE), color_of("Container limit", NEUTRAL, dashed=True)]))
P.append(table(g, "Commands", "SELECT time AS \"Time\", source AS \"From\", path AS \"Command\", request::text AS \"Request\", "
    "CASE WHEN ok THEN 'OK' ELSE 'Failed' END AS \"Result\", round(duration_ms) AS \"ms\", error AS \"Error\" "
    "FROM commands WHERE $__timeFilter(time) ORDER BY time DESC LIMIT 100", w=24,
    overrides=[cell_colors("Result", [("OK", GOOD), ("Failed", CRITICAL)])],
    desc="Changes sent to the aircon (from the web UI, and later the automation)."))
P.append(table(g, "Errors", "SELECT time AS \"Time\", source AS \"Where\", message AS \"Message\" FROM errors "
    "WHERE $__timeFilter(time) ORDER BY time DESC LIMIT 100", w=16))
P.append(table(g, "Automation switch", "SELECT time AS \"Time\", CASE WHEN enabled THEN 'On' ELSE 'Off' END AS \"Automation\", source AS \"From\" "
    "FROM automation_changes WHERE $__timeFilter(time) ORDER BY time DESC LIMIT 100", w=8,
    overrides=[cell_colors("Automation", [("On", GOOD), ("Off", NEUTRAL)])]))
service = dashboard("izone-service", "iZone service", "How izone web itself is doing: requests, response times, CPU, memory, commands and errors.",
                    P, links=[link("iZone", "izone", "apps")])

for name, d in (("izone.json", home), ("izone-service.json", service)):
    with open(f"{OUT}/{name}", "w") as f:
        json.dump(d, f, indent=2, ensure_ascii=False); f.write("\n")
print(f"✓ dashboards written to {OUT}")

// izone/src/solar.rs
//
// Live solar data from a Fronius inverter (Solar API v1, GetPowerFlowRealtimeData), read
// directly from the inverter on the local network: the separate `solar` tool isn't needed.
//
// Inverter address, in order:
//   1. IZONE_SOLAR_IP env var, or `solar_ip` in config.toml (locks it in the web UI).
//   2. An address saved from the web UI (tested before it's saved).
// With no address set, `izone web` and `izone solar` look for the inverter on the network.

use std::fs;
use std::path::PathBuf;

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants;

const POWER_FLOW_PATH: &str = "/solar_api/v1/GetPowerFlowRealtimeData.fcgi";

/// One reading. Powers in W, energy in Wh; None where the inverter doesn't report it
/// (e.g. no battery, or the inverter is asleep at night).
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Reading {
    /// Solar production (>= 0).
    pub pv_w: f64,
    /// Home consumption (>= 0).
    pub load_w: Option<f64>,
    /// Grid: positive = importing, negative = exporting.
    pub grid_w: Option<f64>,
    /// Battery: positive = discharging, negative = charging. None = no battery.
    pub battery_w: Option<f64>,
    /// Battery charge, %.
    pub battery_soc: Option<f64>,
    pub energy_today_wh: Option<f64>,
    /// Share of the solar production used at home, %.
    pub self_consumption_pct: Option<f64>,
    /// Share of home use covered without the grid, %.
    pub autonomy_pct: Option<f64>,
    pub timestamp: String,
}

/// The env var / config setting and where it's set.
fn setting() -> Option<(String, String)> {
    constants::solar_ip_setting()
}

/// If the env var / config file sets the address, where (it can't be changed in the web UI).
pub fn locked_by() -> Option<String> {
    setting().map(|(_, from)| from)
}

fn saved_path() -> Option<PathBuf> {
    dirs::config_dir().map(|p| p.join("izone").join("solar.json"))
}

#[derive(Serialize, Deserialize)]
struct Saved {
    address: String,
}

/// The inverter's base URL ("http://192.168.1.50"), or None if not configured.
/// Err if the configured value is invalid.
pub fn address() -> Result<Option<String>, String> {
    if let Some((raw, from)) = setting() {
        return normalise(&raw).map(Some).map_err(|e| format!("{} (set in {})", e, from));
    }
    let Some(path) = saved_path() else { return Ok(None) };
    let Ok(text) = fs::read_to_string(path) else { return Ok(None) };
    let saved: Saved = serde_json::from_str(&text).map_err(|_| "the saved inverter address can't be read; set it again".to_string())?;
    normalise(&saved.address).map(Some)
}

/// Accept "192.168.1.50", "fronius.local", "http://192.168.1.50:8080" (with or without a
/// trailing slash). Only a host and optional port: no path, query, or user name.
pub fn normalise(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("enter the inverter's address (its IP address or host name)".to_string());
    }
    let with_scheme = if raw.contains("://") { raw.to_string() } else { format!("http://{}", raw) };
    let bad = || format!("{:?} isn't an inverter address; use its IP address or host name", raw);
    let url = reqwest::Url::parse(&with_scheme).map_err(|_| bad())?;
    let ok = matches!(url.scheme(), "http" | "https")
        && url.host_str().map_or(false, |h| !h.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    if !ok {
        return Err(bad());
    }
    let host = url.host_str().unwrap_or_default(); // IPv6 comes back with its brackets
    Ok(match url.port() {
        Some(p) => format!("{}://{}:{}", url.scheme(), host, p),
        None => format!("{}://{}", url.scheme(), host),
    })
}

/// A client for the inverter: it's on the local network, so give up quickly.
pub fn client() -> Client {
    Client::builder()
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| Client::new())
}

/// Read the inverter at `base` ("http://192.168.1.50").
pub fn read(client: &Client, base: &str) -> Result<Reading, String> {
    let url = format!("{}{}", base, POWER_FLOW_PATH);
    let host = base.split("://").nth(1).unwrap_or(base);
    let res = client.get(&url).send().map_err(|e| {
        if e.is_timeout() {
            format!("the inverter at {} didn't answer in time", host)
        } else {
            format!("can't reach the inverter at {}", host)
        }
    })?;
    if !res.status().is_success() {
        return Err(format!("{} answered {}; is it a Fronius inverter with the Solar API turned on?", host, res.status()));
    }
    let v: Value = res
        .json()
        .map_err(|_| format!("{} didn't answer like a Fronius inverter; is the Solar API turned on?", host))?;
    parse(&v).map_err(|e| format!("{}: {}", host, e))
}

fn parse(v: &Value) -> Result<Reading, String> {
    let status = &v["Head"]["Status"];
    if let Some(code) = status["Code"].as_i64() {
        if code != 0 {
            let reason = status["Reason"].as_str().filter(|s| !s.is_empty()).unwrap_or("unknown reason");
            return Err(format!("the inverter reported an error ({}: {})", code, reason));
        }
    }
    let data = &v["Body"]["Data"];
    let site = &data["Site"];
    if !site.is_object() {
        return Err("not a Fronius power-flow reply (no Site data); is the Solar API turned on?".into());
    }
    let num = |x: &Value| x.as_f64().filter(|f| f.is_finite());
    let inverters: Vec<&Value> = data["Inverters"].as_object().map(|m| m.values().collect()).unwrap_or_default();
    let sum = |key: &str| -> Option<f64> {
        let vals: Vec<f64> = inverters.iter().filter_map(|i| num(&i[key])).collect();
        (!vals.is_empty()).then(|| vals.iter().sum())
    };
    // P_PV is the panels; without it (some models) the inverters' AC output. Null = asleep (night).
    let pv_w = num(&site["P_PV"]).or_else(|| sum("P")).unwrap_or(0.0).max(0.0);
    let battery_w = num(&site["P_Akku"]);
    let battery_soc = inverters.iter().find_map(|i| num(&i["SOC"]));
    Ok(Reading {
        pv_w,
        load_w: num(&site["P_Load"]).map(f64::abs), // reported as negative (consumption)
        grid_w: num(&site["P_Grid"]),
        battery_w,
        battery_soc: if battery_w.is_some() { battery_soc } else { None },
        energy_today_wh: num(&site["E_Day"]).or_else(|| sum("E_Day")),
        self_consumption_pct: num(&site["rel_SelfConsumption"]),
        autonomy_pct: num(&site["rel_Autonomy"]),
        timestamp: v["Head"]["Timestamp"].as_str().unwrap_or("").to_string(),
    })
}

/// Test the address, then save it. Returns the first reading.
pub fn connect(client: &Client, raw: &str) -> Result<(String, Reading), String> {
    let base = normalise(raw)?;
    let reading = read(client, &base)?;
    let path = saved_path().ok_or("could not find the user config directory")?;
    let text = serde_json::to_string_pretty(&Saved { address: base.clone() }).map_err(|e| e.to_string())?;
    crate::weather::write_private(&path, &text)?;
    Ok((base, reading))
}

/// Forget the saved address. Ok(true) if there was one.
pub fn forget() -> Result<bool, String> {
    let Some(path) = saved_path() else { return Ok(false) };
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("could not delete {}: {}", path.display(), e)),
    }
}

// ----------------------------------------------------------------------------
// CLI: `izone solar`
// ----------------------------------------------------------------------------

/// "4.2 kW" / "850 W" (magnitude only; the label says which way it flows).
fn power(w: f64) -> String {
    let a = w.abs();
    if a < 1000.0 { format!("{:.0} W", a) } else { format!("{:.1} kW", a / 1000.0) }
}

fn print_box(base: &str, r: &Reading) {
    use colored::Colorize;
    const BOX_WIDTH: usize = 45;
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;
    const LABEL_WIDTH: usize = 16;
    let mut lines: Vec<(&str, String)> = vec![(
        "Producing:",
        if r.pv_w > 0.0 { power(r.pv_w).yellow().bold().to_string() } else { "0 W (not producing)".dimmed().to_string() },
    )];
    if let Some(l) = r.load_w {
        lines.push(("Home use:", power(l).cyan().to_string()));
    }
    if let Some(g) = r.grid_w {
        lines.push((
            "Grid:",
            if g < -5.0 {
                format!("{} exporting", power(g)).green().to_string()
            } else if g > 5.0 {
                format!("{} importing", power(g)).red().to_string()
            } else {
                "idle".dimmed().to_string()
            },
        ));
    }
    if let Some(b) = r.battery_w {
        let dir = if b > 5.0 { "discharging" } else if b < -5.0 { "charging" } else { "idle" };
        let soc = r.battery_soc.map(|s| format!(", {:.0}%", s)).unwrap_or_default();
        lines.push(("Battery:", format!("{} {}{}", power(b), dir, soc)));
    }
    if let Some(e) = r.energy_today_wh {
        lines.push(("Energy today:", format!("{:.1} kWh", e / 1000.0).green().to_string()));
    }
    if let Some(p) = r.self_consumption_pct {
        lines.push(("Self-use:", format!("{:.0}%", p)));
    }
    if let Some(p) = r.autonomy_pct {
        lines.push(("Autonomy:", format!("{:.0}%", p)));
    }
    lines.push(("Inverter:", base.split("://").nth(1).unwrap_or(base).dimmed().to_string()));

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^pw$} ║", "SOLAR", pw = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));
    for (label, value) in lines {
        let line = format!("{:width$} {}", label, value, width = LABEL_WIDTH);
        let pad = PADDING_WIDTH + line.chars().count() - crate::helpers::get_visible_length(&line);
        println!("║ {:<pw$} ║", line, pw = pad);
    }
    println!("╚{}╝", "═".repeat(BOX_WIDTH));
}

fn fail(e: &str) -> ! {
    use colored::Colorize;
    eprintln!("{}", format!("Error: {}", e).red());
    std::process::exit(1);
}

/// The configured iZone controller's address, to know which network to search for the inverter
/// (None: search this computer's network). Never searches for the controller itself.
pub fn controller_ip() -> Option<std::net::Ipv4Addr> {
    let url = crate::constants::configured_controller()?;
    let host = url.split("://").nth(1).unwrap_or(&url).split(['/', ':']).next()?.to_string();
    host.parse().ok()
}

/// Test an address and save it, with a spinner. Prints the outcome; returns the base URL.
fn try_connect(raw: &str, found: bool) -> Result<String, String> {
    use colored::Colorize;
    let shown = raw.split("://").nth(1).unwrap_or(raw).trim_end_matches('/').to_string();
    let result = crate::progress::spin(&format!("Connecting to {}…", shown), || connect(&client(), raw));
    match result {
        Ok((base, r)) => {
            eprintln!(
                "{} {} Fronius inverter at {} {}",
                "✓".green(),
                if found { "Found" } else { "Connected to" },
                shown.bold(),
                format!("(producing {}; saved)", power(r.pv_w)).dimmed()
            );
            Ok(base)
        }
        Err(e) => {
            eprintln!("{} {}", "✗".yellow(), sentence(&e));
            Err(e)
        }
    }
}

fn sentence(e: &str) -> String {
    let mut c = e.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Setup step: find the inverter on the network (near the controller's address) and save it if
/// exactly one answers; let the person pick if several do, or type the address (Enter skips).
pub(crate) fn setup_step(near: Option<std::net::Ipv4Addr>) {
    use colored::Colorize;
    if let Some(from) = locked_by() {
        eprintln!("{} Solar inverter: {}", "•".cyan(), format!("set by {}", from).dimmed());
        return;
    }
    let current = address().ok().flatten();
    let found = crate::progress::spin("Searching for your Fronius inverter on the network… please wait", || crate::discover::find_fronius(near));
    let (list, searched) = match found {
        Ok(list) => (list, true),
        Err(e) => {
            eprintln!("{} Couldn't search for the inverter: {}", "✗".yellow(), e);
            (Vec::new(), false)
        }
    };
    if let Some(cur) = &current {
        if let Some(ip) = list.iter().find(|ip| *cur == format!("http://{}", ip)) {
            eprintln!("{} Fronius inverter at {}", "✓".green(), ip.to_string().bold());
            return;
        }
    }
    match list.as_slice() {
        [ip] => {
            if try_connect(&ip.to_string(), true).is_ok() {
                return;
            }
        }
        [] => {
            if searched {
                eprintln!("{} No Fronius inverter answered on your network (is its Solar API turned on?).", "✗".yellow());
            }
            if let Some(cur) = &current {
                eprintln!("  Keeping {}", cur.split("://").nth(1).unwrap_or(cur));
                return;
            }
        }
        many => {
            let labels: Vec<String> = many.iter().map(|ip| ip.to_string()).collect();
            match crate::setup::choose(&format!("Found {} Fronius inverters:", many.len()), &labels) {
                Some(i) => {
                    if try_connect(&labels[i], false).is_ok() {
                        return;
                    }
                }
                None => {
                    eprintln!("{} Solar inverter: skipped. Set it later with `izone setup` or `izone solar set-address`.", "•".cyan());
                    return;
                }
            }
        }
    }
    loop {
        let a = crate::constants::ask("Inverter IP address (Enter to skip): ");
        if a.is_empty() {
            eprintln!("{} Solar inverter: skipped. Set it later with `izone setup` or `izone solar set-address`.", "•".cyan());
            return;
        }
        if try_connect(&a, false).is_ok() {
            return;
        }
    }
}

/// `izone solar [--watch N]`. Not set up: says how (no searching on every run).
pub fn show(watch: Option<u64>) {
    use colored::Colorize;
    let base = match address() {
        Ok(Some(a)) => a,
        Ok(None) if locked_by().is_none() => {
            eprintln!("Solar isn't set up yet. Run `izone setup` to find your inverter, or: izone solar set-address <address>");
            std::process::exit(1);
        }
        Ok(None) => fail("the inverter address isn't set"),
        Err(e) => fail(&e),
    };
    let client = client();
    loop {
        let result = read(&client, &base);
        if watch.is_some() {
            print!("\x1B[2J\x1B[1;1H"); // clear the screen
        }
        match result {
            Ok(r) if unsafe { constants::VERBOSE } => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
            Ok(r) => print_box(&base, &r),
            Err(e) if watch.is_none() => fail(&e),
            Err(e) => eprintln!("{}", format!("Error: {}", e).red()),
        }
        let Some(secs) = watch else { break };
        println!("{}", format!("Refreshing every {}s. Press Ctrl+C to stop.", secs).dimmed());
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
}

/// The solar section of `izone status`: shown only when an inverter is set. A quick read (the
/// status shouldn't wait long for an inverter that's off); if it doesn't answer, one line says so
/// and the status still succeeds.
pub fn status_section() {
    use colored::Colorize;
    let Ok(Some(base)) = address() else { return };
    let quick = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| Client::new());
    match read(&quick, &base) {
        Ok(r) if unsafe { constants::VERBOSE } => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
        Ok(r) => print_box(&base, &r),
        Err(e) => eprintln!("{} {}", "Solar:".yellow(), e),
    }
}

/// `izone solar set-address <address>`: test it, then save it.
pub fn cli_set_address(raw: &str) {
    use colored::Colorize;
    if let Some(from) = locked_by() {
        fail(&format!("the inverter address is set in {}; change it there", from));
    }
    match connect(&client(), raw) {
        Ok((base, r)) => println!(
            "{} Connected to the inverter at {} (producing {}). Address saved.",
            "✓".green(),
            base.split("://").nth(1).unwrap_or(&base),
            power(r.pv_w)
        ),
        Err(e) => fail(&e),
    }
}

/// `izone solar clear-address`
pub fn cli_clear_address() {
    use colored::Colorize;
    if let Some(from) = locked_by() {
        fail(&format!("the inverter address is set in {}; change it there", from));
    }
    match forget() {
        Ok(true) => println!("{} Inverter address removed.", "✓".green()),
        Ok(false) => println!("No inverter address was saved."),
        Err(e) => fail(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(normalise("192.168.1.60").unwrap(), "http://192.168.1.60");
        assert_eq!(normalise(" http://192.168.1.60/ ").unwrap(), "http://192.168.1.60");
        assert_eq!(normalise("fronius.local:8080").unwrap(), "http://fronius.local:8080");
        assert_eq!(normalise("https://10.0.0.5").unwrap(), "https://10.0.0.5");
        assert_eq!(normalise("[fe80::1]").unwrap(), "http://[fe80::1]");
        for bad in ["", "http://192.168.1.60/admin", "192.168.1.60?x=1", "user:pw@192.168.1.60", "ftp://192.168.1.60", "http://", "has space"] {
            assert!(normalise(bad).is_err(), "{:?} should be rejected", bad);
        }
    }

    fn reply(site: Value, inverters: Value) -> Value {
        serde_json::json!({
            "Body": {"Data": {"Inverters": inverters, "Site": site, "Version": "12"}},
            "Head": {"RequestArguments": {}, "Status": {"Code": 0, "Reason": "", "UserMessage": ""}, "Timestamp": "2026-12-05T13:00:00+11:00"}
        })
    }

    #[test]
    fn daytime_exporting() {
        let v = reply(
            serde_json::json!({"Mode": "meter", "Meter_Location": "grid", "P_PV": 4210.5, "P_Load": -1104.2, "P_Grid": -3106.3,
                               "P_Akku": null, "E_Day": 18400.0, "rel_Autonomy": 100.0, "rel_SelfConsumption": 26.2}),
            serde_json::json!({"1": {"DT": 1, "P": 4100, "E_Day": 18400.0, "SOC": null}}),
        );
        let r = parse(&v).unwrap();
        assert_eq!(r.pv_w, 4210.5);
        assert_eq!(r.load_w, Some(1104.2));
        assert_eq!(r.grid_w, Some(-3106.3), "negative = exporting");
        assert_eq!(r.battery_w, None);
        assert_eq!(r.battery_soc, None);
        assert_eq!(r.energy_today_wh, Some(18400.0));
        assert_eq!(r.self_consumption_pct, Some(26.2));
    }

    #[test]
    fn night_and_missing_values() {
        // Asleep at night: PV and inverter power are null; GEN24-style null E_Day on the site.
        let v = reply(
            serde_json::json!({"P_PV": null, "P_Load": -650.0, "P_Grid": 650.0, "P_Akku": null, "E_Day": null,
                               "rel_Autonomy": 0.0, "rel_SelfConsumption": null}),
            serde_json::json!({"1": {"P": null, "E_Day": 21000.0}, "2": {"P": null, "E_Day": 1000.0}}),
        );
        let r = parse(&v).unwrap();
        assert_eq!(r.pv_w, 0.0);
        assert_eq!(r.grid_w, Some(650.0), "positive = importing");
        assert_eq!(r.energy_today_wh, Some(22000.0), "falls back to the inverters' sum");
        assert_eq!(r.self_consumption_pct, None);
    }

    #[test]
    fn battery_and_no_pv_field() {
        let v = reply(
            serde_json::json!({"P_Load": -900.0, "P_Grid": 0.0, "P_Akku": 900.0, "rel_Autonomy": 100.0}),
            serde_json::json!({"1": {"P": 0, "SOC": 64.5}}),
        );
        let r = parse(&v).unwrap();
        assert_eq!(r.pv_w, 0.0, "no P_PV: uses the inverter output");
        assert_eq!(r.battery_w, Some(900.0));
        assert_eq!(r.battery_soc, Some(64.5));
    }

    #[test]
    fn errors() {
        let mut v = reply(serde_json::json!({}), serde_json::json!({}));
        v["Head"]["Status"] = serde_json::json!({"Code": 255, "Reason": "Not implemented"});
        assert!(parse(&v).unwrap_err().contains("Not implemented"));
        assert!(parse(&serde_json::json!({"hello": "world"})).is_err());
    }
}

// izone/src/constants.rs

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use serde::Deserialize;

pub const QUERY_URL_SUFFIX: &str = "/iZoneRequestV2";
pub const COMMAND_URL_SUFFIX: &str = "/iZoneCommandV2";

// Config file structure
#[derive(Deserialize, Debug)]
pub struct Config {
    pub izone_ip: Option<String>,
    /// "auto" (default), "off", "<lat>,<lon>" or a place name. See weather.rs.
    pub weather_location: Option<String>,
    /// Fronius inverter address. See solar.rs.
    pub solar_ip: Option<String>,
    /// PostgreSQL/TimescaleDB connection for `izone web` metrics. See metrics.rs.
    pub metrics_url: Option<String>,
}

/// Config file locations, in priority order.
fn config_paths() -> Vec<PathBuf> {
    vec![
        // 1. ~/.config/izone/config.toml (XDG standard)
        dirs::config_dir().map(|p| p.join("izone").join("config.toml")),
        // 2. ./izone.toml (current directory)
        Some(PathBuf::from("izone.toml")),
        // 3. ~/.izone.toml (home directory)
        dirs::home_dir().map(|p| p.join(".izone.toml")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The metrics database URL: IZONE_METRICS_URL, else `metrics_url` in the config file in use.
/// None = metrics off. Only `izone web` uses it; the CLI never connects to a database.
pub fn metrics_url_setting() -> Option<String> {
    if let Ok(v) = std::env::var("IZONE_METRICS_URL") {
        return (!v.trim().is_empty()).then(|| v.trim().to_string());
    }
    let path = config_paths().into_iter().find(|p| p.exists())?;
    let v = toml::from_str::<Config>(&fs::read_to_string(&path).ok()?).ok()?.metrics_url?;
    (!v.trim().is_empty()).then(|| v.trim().to_string())
}

/// The solar inverter address and where it's set: IZONE_SOLAR_IP, else `solar_ip` in the
/// config file in use. None = not set (an empty value counts as not set).
pub fn solar_ip_setting() -> Option<(String, String)> {
    if let Ok(v) = std::env::var("IZONE_SOLAR_IP") {
        return (!v.trim().is_empty()).then(|| (v, "the IZONE_SOLAR_IP environment variable".into()));
    }
    let path = config_paths().into_iter().find(|p| p.exists())?;
    let v = toml::from_str::<Config>(&fs::read_to_string(&path).ok()?).ok()?.solar_ip?;
    (!v.trim().is_empty()).then(|| (v, path.display().to_string()))
}

/// The weather location setting and where it's set: IZONE_WEATHER_LOCATION, else
/// `weather_location` in the config file in use. None = not set.
pub fn weather_location_setting() -> Option<(String, String)> {
    if let Ok(v) = std::env::var("IZONE_WEATHER_LOCATION") {
        return Some((v, "the IZONE_WEATHER_LOCATION environment variable".into()));
    }
    let path = config_paths().into_iter().find(|p| p.exists())?;
    // load_config() already reports a broken config file; don't fail twice.
    let v = toml::from_str::<Config>(&fs::read_to_string(&path).ok()?).ok()?.weather_location?;
    Some((v, path.display().to_string()))
}

/// What to tell someone when no controller address is known.
const NO_CONTROLLER: &str = "No iZone controller was found on your network. Set its address with \
izone_ip = \"http://<controller address>\" in ~/.config/izone/config.toml, or the IZONE_IP environment variable \
(izone discover looks for it).";

/// The controller's URL: IZONE_IP, else `izone_ip` in the config file in use, else found on the
/// network (and saved, so later runs read the file). There is no built-in default address.
/// An invalid IZONE_IP or config file stops the program: guessing could reach the wrong device.
fn resolve_controller() -> Result<String, String> {
    if let Ok(raw) = std::env::var("IZONE_IP") {
        return Ok(normalise_ip(&raw).unwrap_or_else(|| {
            eprintln!("Error: invalid IZONE_IP environment variable: {:?}", raw);
            eprintln!("Expected e.g.: IZONE_IP=http://<controller address>");
            std::process::exit(1);
        }));
    }
    let existing = config_paths().into_iter().find(|p| p.exists());
    if let Some(path) = &existing {
        let fail = |msg: String| -> ! {
            eprintln!("Error: invalid config file {}: {}", path.display(), msg);
            eprintln!("Expected e.g.: izone_ip = \"http://<controller address>\"");
            std::process::exit(1);
        };
        let contents = fs::read_to_string(path).unwrap_or_else(|e| fail(e.to_string()));
        let config = toml::from_str::<Config>(&contents).unwrap_or_else(|e| fail(e.to_string()));
        if let Some(ip) = config.izone_ip {
            return Ok(normalise_ip(&ip).unwrap_or_else(|| fail(format!("'izone_ip' is empty or invalid: {:?}", ip))));
        }
        // A config file with other settings but no izone_ip: find the controller and add it.
    }
    discover_and_save(existing).ok_or_else(|| NO_CONTROLLER.to_string())
}

/// Find the controller with a network broadcast and save it: added to the top of the config
/// file in use (keeping its other settings), or a new ~/.config/izone/config.toml.
fn discover_and_save(existing: Option<PathBuf>) -> Option<String> {
    let found = crate::discover::discover(std::time::Duration::from_secs(2)).ok()?.into_iter().next()?;
    let url = found.url();
    let line = format!("# Found on the network by izone. Change it if your controller moves.\nizone_ip = \"{}\"\n", url);
    let target = existing.or_else(|| dirs::config_dir().map(|p| p.join("izone").join("config.toml")));
    if let Some(path) = target {
        let old = fs::read_to_string(&path).unwrap_or_default();
        let text = if old.is_empty() { line } else { format!("{}\n{}", line, old) };
        let saved = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::write(&path, text));
        match saved {
            Ok(()) => eprintln!("Found your iZone controller at {} and saved it to {}.", url, path.display()),
            Err(e) => eprintln!("Found your iZone controller at {} (couldn't save it to {}: {}).", url, path.display(), e),
        }
    }
    Some(url)
}

lazy_static::lazy_static! {
    static ref CONTROLLER: Result<String, String> = resolve_controller();
}

/// The controller's URL (worked out once per run), or why there isn't one.
pub fn controller() -> Result<&'static str, String> {
    CONTROLLER.as_deref().map_err(|e| e.clone())
}

/// Accept "192.168.1.50", "http://192.168.1.50" or "http://192.168.1.50/":
/// add http:// if no scheme is given and strip trailing slashes.
fn normalise_ip(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else if trimmed.contains("://") {
        None // unsupported scheme
    } else {
        Some(format!("http://{}", trimmed))
    }
}


// Define zones and their corresponding API indices.
lazy_static::lazy_static! {
    pub static ref ZONES: HashMap<&'static str, u8> = {
        let mut m = HashMap::new();
        m.insert("kitchen", 0);
        m.insert("study", 1);
        m.insert("living", 2);
        m.insert("master", 3);
        m.insert("work", 4);
        m.insert("guest", 5);
        m.insert("kid", 6);
        m.insert("lounge", 7);
        m
    };
}

// Global verbose flag (needs to be pub for external access)
pub static mut VERBOSE: bool = false;
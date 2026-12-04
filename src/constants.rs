// izone/src/constants.rs

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use serde::Deserialize;

// Default IP address (fallback if no config file exists)
pub const DEFAULT_IZONE_IP: &str = "http://192.168.1.50";
pub const QUERY_URL_SUFFIX: &str = "/iZoneRequestV2";
pub const COMMAND_URL_SUFFIX: &str = "/iZoneCommandV2";

// Config file structure
#[derive(Deserialize, Debug)]
pub struct Config {
    pub izone_ip: Option<String>,
    /// "auto" (default), "off", "<lat>,<lon>" or a place name. See weather.rs.
    pub weather_location: Option<String>,
    /// Fronius inverter address, e.g. "192.168.1.60". See solar.rs.
    pub solar_ip: Option<String>,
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

// Load configuration from file
pub fn load_config() -> String {
    // 0. IZONE_IP environment variable (e.g. for Docker); takes priority over config files.
    if let Ok(raw) = std::env::var("IZONE_IP") {
        return normalise_ip(&raw).unwrap_or_else(|| {
            eprintln!("Error: invalid IZONE_IP environment variable: {:?}", raw);
            eprintln!("Expected e.g.: IZONE_IP=http://192.168.1.50");
            std::process::exit(1);
        });
    }
    // Use the first config file found. If it exists but is broken, fail loudly rather than
    // silently falling back to the default IP (which could be someone else's device).
    for path in config_paths() {
        if !path.exists() {
            continue;
        }
        let fail = |msg: String| -> ! {
            eprintln!("Error: invalid config file {}: {}", path.display(), msg);
            eprintln!("Expected e.g.: izone_ip = \"http://192.168.1.50\"");
            std::process::exit(1);
        };
        let contents = fs::read_to_string(&path).unwrap_or_else(|e| fail(e.to_string()));
        let config = toml::from_str::<Config>(&contents).unwrap_or_else(|e| fail(e.to_string()));
        let ip = config.izone_ip.unwrap_or_else(|| fail("missing 'izone_ip' setting".to_string()));
        return normalise_ip(&ip).unwrap_or_else(|| fail(format!("'izone_ip' is empty or invalid: {:?}", ip)));
    }

    // No config file: use default
    DEFAULT_IZONE_IP.to_string()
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

// Lazy static to hold the loaded IP address
lazy_static::lazy_static! {
    pub static ref IZONE_IP: String = load_config();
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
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

/// The address set by IZONE_IP or `izone_ip` in the config file in use (None if neither sets
/// one), and that config file (where a found address is saved). There's no built-in default.
/// An invalid IZONE_IP or config file stops the program: guessing could reach the wrong device.
fn configured() -> (Option<String>, Option<PathBuf>) {
    if let Ok(raw) = std::env::var("IZONE_IP") {
        let url = normalise_ip(&raw).unwrap_or_else(|| {
            eprintln!("Error: invalid IZONE_IP environment variable: {:?}", raw);
            eprintln!("Expected e.g.: IZONE_IP=http://<controller address>");
            std::process::exit(1);
        });
        return (Some(url), None);
    }
    let Some(path) = config_paths().into_iter().find(|p| p.exists()) else { return (None, None) };
    let fail = |msg: String| -> ! {
        eprintln!("Error: invalid config file {}: {}", path.display(), msg);
        eprintln!("Expected e.g.: izone_ip = \"http://<controller address>\"");
        std::process::exit(1);
    };
    let contents = fs::read_to_string(&path).unwrap_or_else(|e| fail(e.to_string()));
    let config = toml::from_str::<Config>(&contents).unwrap_or_else(|e| fail(e.to_string()));
    let url = config.izone_ip.map(|ip| normalise_ip(&ip).unwrap_or_else(|| fail(format!("'izone_ip' is empty or invalid: {:?}", ip))));
    (url, Some(path))
}

/// The configured controller address, without searching the network.
pub fn configured_controller() -> Option<String> {
    configured().0
}

/// Save the controller's address: added to the top of the config file in use (keeping its
/// other settings), or a new ~/.config/izone/config.toml. Returns where it was saved.
fn save_controller(url: &str, existing: Option<PathBuf>, how: &str) -> Result<PathBuf, String> {
    let path = existing
        .or_else(|| dirs::config_dir().map(|p| p.join("izone").join("config.toml")))
        .ok_or("could not find the user config directory")?;
    let line = format!("# {} by izone. Change it if your controller moves.\nizone_ip = \"{}\"\n", how, url);
    let old = fs::read_to_string(&path).unwrap_or_default();
    let text = if old.is_empty() { line } else { format!("{}\n{}", line, old) };
    path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::write(&path, text)).map_err(|e| format!("couldn't save it to {}: {}", path.display(), e))?;
    Ok(path)
}

fn report_found(url: &str, saved: Result<PathBuf, String>) {
    use colored::Colorize;
    match saved {
        Ok(path) => eprintln!("{} Found iZone controller at {} {}", "✓".green(), url.bold(), format!("(saved to {})", crate::progress::tidy_path(&path)).dimmed()),
        Err(e) => eprintln!("{} Found iZone controller at {} ({})", "✓".green(), url.bold(), e),
    }
}

static CONTROLLER: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();

/// The controller's URL (worked out once per run), or why there isn't one. With nothing
/// configured it's looked for on the network without asking (web server, scripts); the CLI
/// calls `ensure_controller_for_cli` first, which can show progress and ask.
pub fn controller() -> Result<&'static str, String> {
    CONTROLLER.get_or_init(resolve_quietly).as_deref().map_err(|e| e.clone())
}

fn resolve_quietly() -> Result<String, String> {
    let (url, existing) = configured();
    if let Some(url) = url {
        return Ok(url);
    }
    let found = crate::discover::discover(std::time::Duration::from_secs(2)).ok().and_then(|v| v.into_iter().next());
    let url = found.ok_or_else(|| NO_CONTROLLER.to_string())?.url();
    report_found(&url, save_controller(&url, existing, "Found on the network"));
    Ok(url)
}

/// For CLI commands that talk to the controller, before they print anything. If no address is
/// configured: at a terminal, search with a spinner and ask for the address if nothing answers;
/// otherwise search quietly. Exits with an explanation if there's still no address.
pub fn ensure_controller_for_cli() {
    use colored::Colorize;
    if CONTROLLER.get().is_none() {
        let (url, existing) = configured();
        let result = match url {
            Some(url) => Ok(url),
            None if crate::progress::interactive() => find_or_ask(existing),
            None => resolve_quietly(),
        };
        let _ = CONTROLLER.set(result);
    }
    if let Err(e) = controller() {
        eprintln!("{}", e.red());
        std::process::exit(1);
    }
}

/// First run at a terminal: search (with a spinner), else ask. Ends with a blank line so the
/// command's own output starts cleanly.
fn find_or_ask(existing: Option<PathBuf>) -> Result<String, String> {
    use colored::Colorize;
    let found = crate::progress::spin("Searching for your iZone controller on the network… please wait", || {
        crate::discover::discover(std::time::Duration::from_secs(2))
    });
    if let Some(f) = found.ok().and_then(|v| v.into_iter().next()) {
        let url = f.url();
        report_found(&url, save_controller(&url, existing, "Found on the network"));
        eprintln!();
        return Ok(url);
    }
    eprintln!("{} No iZone controller answered on your network.", "✗".yellow());
    loop {
        let answer = ask("Enter the controller's IP address (or press Enter to cancel): ");
        if answer.is_empty() {
            return Err(NO_CONTROLLER.to_string());
        }
        let Some(url) = normalise_ip(&answer) else {
            eprintln!("{} That isn't an address. Use the controller's IP address, e.g. from your router's device list.", "✗".yellow());
            continue;
        };
        let reachable = crate::progress::spin(&format!("Checking {}…", url), || reachable(&url));
        if !reachable && ask(&format!("Couldn't reach {}. Save it anyway? [y/N] ", url)).to_lowercase() != "y" {
            continue;
        }
        match save_controller(&url, existing.clone(), "Entered") {
            Ok(path) => eprintln!("{} Saved {} {}", "✓".green(), url.bold(), format!("(in {})", crate::progress::tidy_path(&path)).dimmed()),
            Err(e) => eprintln!("{} Using {} ({})", "✓".green(), url.bold(), e),
        }
        eprintln!();
        return Ok(url);
    }
}

/// Ask on stderr (stdout stays for the command's output) and read a line.
pub fn ask(question: &str) -> String {
    use std::io::Write;
    eprint!("{}", question);
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    answer.trim().to_string()
}

/// Can something at this URL be connected to (port 80 unless given)? A quick check for typos.
fn reachable(url: &str) -> bool {
    use std::net::ToSocketAddrs;
    let host_port = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("");
    let with_port = if host_port.contains(':') { host_port.to_string() } else { format!("{}:80", host_port) };
    with_port
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .map_or(false, |addr| std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(2)).is_ok())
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
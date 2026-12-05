// izone/src/constants.rs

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
    /// Where Grafana is, for the web UI's Dashboard button ("off" hides it). See web.rs.
    pub grafana_url: Option<String>,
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

/// The Grafana address for the web UI's Dashboard button: IZONE_GRAFANA_URL, else `grafana_url`
/// in the config file in use. None = not set (the button then points at port 3000 on the same
/// host as the web UI, when metrics are on). "off" hides the button.
pub fn grafana_url_setting() -> Option<String> {
    if let Ok(v) = std::env::var("IZONE_GRAFANA_URL") {
        return (!v.trim().is_empty()).then(|| v.trim().to_string());
    }
    let path = config_paths().into_iter().find(|p| p.exists())?;
    let v = toml::from_str::<Config>(&fs::read_to_string(&path).ok()?).ok()?.grafana_url?;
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
pub(crate) const NO_CONTROLLER: &str = "No iZone controller was found on your network. Set its address with \
izone_ip = \"http://<controller address>\" in ~/.config/izone/config.toml, or the IZONE_IP environment variable \
(izone discover looks for it).";

/// The address set by IZONE_IP or `izone_ip` in the config file in use (None if neither sets
/// one), and that config file (where a found address is saved). There's no built-in default.
/// An invalid IZONE_IP or config file stops the program: guessing could reach the wrong device.
pub(crate) fn configured() -> (Option<String>, Option<PathBuf>) {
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

/// Save the controller's address in the config file in use: replaces its `izone_ip` line, or is
/// added at the top (keeping the other settings); or a new ~/.config/izone/config.toml.
pub(crate) fn save_controller(url: &str, existing: Option<PathBuf>, how: &str) -> Result<PathBuf, String> {
    let path = existing
        .or_else(|| dirs::config_dir().map(|p| p.join("izone").join("config.toml")))
        .ok_or("could not find the user config directory")?;
    let old = fs::read_to_string(&path).unwrap_or_default();
    let is_setting = |l: &str| l.trim_start().starts_with("izone_ip") && l.contains('=');
    let text = if old.lines().any(is_setting) {
        old.lines().map(|l| if is_setting(l) { format!("izone_ip = \"{}\"", url) } else { l.to_string() }).collect::<Vec<_>>().join("\n") + "\n"
    } else {
        let line = format!("# {} by izone. Change it if your controller moves.\nizone_ip = \"{}\"\n", how, url);
        if old.is_empty() { line } else { format!("{}\n{}", line, old) }
    };
    path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::write(&path, text)).map_err(|e| format!("couldn't save it to {}: {}", path.display(), e))?;
    Ok(path)
}

pub(crate) fn report_found(url: &str, saved: Result<PathBuf, String>) {
    use colored::Colorize;
    match saved {
        Ok(path) => eprintln!("{} Found iZone controller at {} {}", "✓".green(), url.bold(), format!("(saved to {})", crate::progress::tidy_path(&path)).dimmed()),
        Err(e) => eprintln!("{} Found iZone controller at {} ({})", "✓".green(), url.bold(), e),
    }
}

static CONTROLLER: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();

/// Record the controller's URL (or why there isn't one) for this run, e.g. after setup.
pub(crate) fn set_controller(result: Result<String, String>) {
    let _ = CONTROLLER.set(result);
}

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
/// configured: at a terminal, run the first-run setup; otherwise search quietly. Exits with an
/// explanation if there's still no address.
pub fn ensure_controller_for_cli() {
    use colored::Colorize;
    if CONTROLLER.get().is_none() {
        let (url, _) = configured();
        let result = match url {
            Some(url) => Ok(url),
            None if crate::progress::interactive() => {
                crate::setup::run(true);
                return ensure_controller_for_cli(); // setup recorded the outcome
            }
            None => resolve_quietly(),
        };
        let _ = CONTROLLER.set(result);
    }
    if let Err(e) = controller() {
        eprintln!("{}", e.red());
        std::process::exit(1);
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
pub(crate) fn reachable(url: &str) -> bool {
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
pub(crate) fn normalise_ip(raw: &str) -> Option<String> {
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



// Global verbose flag (needs to be pub for external access)
pub static mut VERBOSE: bool = false;
// izone/src/setup.rs
//
// `izone setup`, which also runs by itself the first time the CLI is used at a terminal (no
// controller address configured yet): find the iZone controller and the Fronius inverter on the
// network and ask for the weather location. Everything is saved, so later runs never search.
// Values set by an environment variable or the config file are shown and left alone.

use colored::Colorize;

use crate::constants::{self, ask};
use crate::progress;

/// Run the setup steps. `first_run`: started automatically before the user's command.
pub fn run(first_run: bool) {
    if first_run {
        eprintln!("{}", "Welcome to izone. A quick one-time setup first: your iZone controller, solar inverter and weather location.".bold());
        eprintln!("{}", "(Run `izone setup` any time to change them.)".dimmed());
    } else {
        eprintln!("{}", "izone setup: iZone controller, solar inverter and weather location".bold());
    }
    eprintln!();
    let controller = controller_step();
    constants::set_controller(controller.clone().ok_or_else(|| constants::NO_CONTROLLER.to_string()));
    let near = controller.as_deref().and_then(ipv4_of);
    crate::solar::setup_step(near);
    crate::weather::setup_step(&crate::api::build_client());
    eprintln!();
}

fn ipv4_of(url: &str) -> Option<std::net::Ipv4Addr> {
    url.split("://").nth(1).unwrap_or(url).split(['/', ':']).next()?.parse().ok()
}

/// Find the controller (or keep / ask for its address). Returns its URL, or None if skipped.
fn controller_step() -> Option<String> {
    if std::env::var_os("IZONE_IP").is_some() {
        let url = constants::configured_controller();
        if let Some(u) = &url {
            eprintln!("{} iZone controller: {} {}", "•".cyan(), u.bold(), "(set by IZONE_IP)".dimmed());
        }
        return url;
    }
    let (current, config_file) = constants::configured();
    let found = progress::spin("Searching for your iZone controller on the network… please wait", || {
        crate::discover::discover(std::time::Duration::from_secs(2))
    });
    match (found.ok().and_then(|v| v.into_iter().next()), current) {
        (Some(f), Some(cur)) if f.url() == cur => {
            eprintln!("{} iZone controller at {}", "✓".green(), cur.bold());
            Some(cur)
        }
        (Some(f), _) => {
            let url = f.url();
            constants::report_found(&url, constants::save_controller(&url, config_file, "Found on the network"));
            Some(url)
        }
        (None, Some(cur)) => {
            eprintln!("{} No iZone controller answered; keeping {}", "✗".yellow(), cur.bold());
            Some(cur)
        }
        (None, None) => {
            eprintln!("{} No iZone controller answered on your network.", "✗".yellow());
            ask_controller(config_file)
        }
    }
}

/// Ask for the controller's address (checking it can be reached). None if skipped.
fn ask_controller(config_file: Option<std::path::PathBuf>) -> Option<String> {
    loop {
        let answer = ask("Controller IP address (Enter to skip): ");
        if answer.is_empty() {
            eprintln!("{} iZone controller: skipped. Commands that need it will ask again.", "•".cyan());
            return None;
        }
        let Some(url) = constants::normalise_ip(&answer) else {
            eprintln!("{} That isn't an address. Use the controller's IP address, e.g. from your router's device list.", "✗".yellow());
            continue;
        };
        let reachable = progress::spin(&format!("Checking {}…", url), || constants::reachable(&url));
        if !reachable && ask(&format!("Couldn't reach {}. Save it anyway? [y/N] ", url)).to_lowercase() != "y" {
            continue;
        }
        match constants::save_controller(&url, config_file.clone(), "Entered") {
            Ok(path) => eprintln!("{} Saved iZone controller {} {}", "✓".green(), url.bold(), format!("(in {})", progress::tidy_path(&path)).dimmed()),
            Err(e) => eprintln!("{} Using iZone controller {} ({})", "✓".green(), url.bold(), e),
        }
        return Some(url);
    }
}

/// Pick one of several items by number (Enter = the first). Prompts on stderr.
pub fn choose(count: usize) -> usize {
    loop {
        let a = ask(&format!("Pick 1-{} [1]: ", count));
        match a.parse::<usize>() {
            _ if a.is_empty() => return 0,
            Ok(n) if (1..=count).contains(&n) => return n - 1,
            _ => eprintln!("Enter a number from 1 to {}, or press Enter for 1.", count),
        }
    }
}

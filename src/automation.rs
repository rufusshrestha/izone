// izone/src/automation.rs
//
// The automation master switch. Off by default; saved in izone's config folder so it survives
// restarts; every change is recorded in the metrics. It never affects data gathering.
//
// The rules engine (rules file, parameters in Settings, shadow mode, decision log) comes in a
// later phase; until then the switch is stored and recorded but nothing acts on it.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Whether the rules engine exists yet. When it does, the web UI stops saying "not acting yet".
pub const ACTING: bool = false;

#[derive(Serialize, Deserialize, Default)]
struct State {
    enabled: bool,
}

fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|p| p.join("izone").join("automation.json"))
}

/// Is the master switch on? A missing or unreadable file counts as off.
pub fn enabled() -> bool {
    path()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<State>(&t).ok())
        .map_or(false, |s| s.enabled)
}

/// Turn the master switch on or off.
pub fn set(enabled: bool) -> Result<(), String> {
    let path = path().ok_or("could not find the user config directory")?;
    let text = serde_json::to_string_pretty(&State { enabled }).map_err(|e| e.to_string())?;
    crate::weather::write_private(&path, &text)
}

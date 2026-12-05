// izone/src/web_install.rs
//
// `izone web uninstall`: removes everything `izone web` stores locally. The web UI runs in
// Docker; older versions could also install a systemd user service, which this still removes.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::web_auth;

const UNIT_NAME: &str = "izone-web.service";

fn unit_path() -> Option<PathBuf> {
    dirs::config_dir().map(|p| p.join("systemd").join("user").join(UNIT_NAME))
}

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl").arg("--user").args(args).status().map(|s| s.success()).unwrap_or(false)
}

fn remove_dir_if_empty(dir: Option<PathBuf>, removed: &mut Vec<String>) {
    if let Some(d) = dir {
        if fs::read_dir(&d).map(|mut it| it.next().is_none()).unwrap_or(false) && fs::remove_dir(&d).is_ok() {
            removed.push(format!("empty folder {}", d.display()));
        }
    }
}

/// Remove everything `izone web` stored locally. Returns a list of what was removed.
pub fn uninstall() -> Result<Vec<String>, String> {
    let mut removed = Vec::new();

    // 1. A systemd user service left by an older version (Linux)
    if let Some(path) = unit_path().filter(|p| p.exists()) {
        systemctl(&["disable", "--now", UNIT_NAME]);
        fs::remove_file(&path).map_err(|e| format!("could not delete {}: {}", path.display(), e))?;
        systemctl(&["daemon-reload"]);
        removed.push(format!("systemd service {}", path.display()));
    }

    // 2. Web password (encrypted file) and its encryption key
    let cred = web_auth::credential_path()?;
    let had_cred = cred.exists();
    if web_auth::reset_password()? || had_cred {
        removed.push(format!("web password and its key ({})", web_auth::storage_description()));
    }

    // 3. Folders izone created, if now empty (config.toml is left alone)
    remove_dir_if_empty(dirs::data_local_dir().map(|p| p.join("izone")), &mut removed);
    remove_dir_if_empty(dirs::config_dir().map(|p| p.join("izone")), &mut removed);
    Ok(removed)
}

/// Files `izone web uninstall` deliberately leaves (they're not created by `izone web`).
pub fn kept() -> Vec<String> {
    let mut kept = Vec::new();
    for p in [
        dirs::config_dir().map(|p| p.join("izone").join("config.toml")),
        dirs::home_dir().map(|p| p.join(".izone.toml")),
    ]
    .into_iter()
    .flatten()
    {
        if p.exists() {
            kept.push(format!("{} (your controller address, used by the CLI too)", p.display()));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        kept.push(format!("{} (the izone program itself; delete it to remove izone completely)", exe.display()));
    }
    kept
}

// izone/src/progress.rs
//
// A spinner for the CLI's few slow steps (looking for devices on the network). It's drawn on
// stderr only when that's a terminal, and its line is cleared when the work is done, so the
// result line (and any output after it) starts on a clean line. In scripts it prints nothing.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Run `work` while showing a spinner with `message`.
pub fn spin<T>(message: &str, work: impl FnOnce() -> T) -> T {
    if !std::io::stderr().is_terminal() {
        return work();
    }
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut err = std::io::stderr();
            let _ = write!(err, "\x1b[?25l"); // hide the cursor
            for frame in FRAMES.iter().cycle() {
                if done.load(Ordering::Relaxed) {
                    break;
                }
                let _ = write!(err, "\r\x1b[2K\x1b[36m{}\x1b[0m {}", frame, message);
                let _ = err.flush();
                std::thread::sleep(Duration::from_millis(80));
            }
            let _ = write!(err, "\r\x1b[2K\x1b[?25h"); // clear the line, show the cursor
            let _ = err.flush();
        });
        let result = work();
        done.store(true, Ordering::Relaxed);
        result
    })
}

/// Is this an interactive session (a person at a terminal who can answer a prompt)?
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// "/home/me/.config/izone/config.toml" -> "~/.config/izone/config.toml"
pub fn tidy_path(path: &std::path::Path) -> String {
    let p = path.display().to_string();
    match dirs::home_dir().map(|h| h.display().to_string()) {
        Some(home) if !home.is_empty() && p.starts_with(&home) => format!("~{}", &p[home.len()..]),
        _ => p,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_the_work_result() {
        // Not a terminal under `cargo test`: no spinner, just the result.
        assert_eq!(spin("working", || 6 * 7), 42);
    }

    #[test]
    fn home_is_shortened() {
        if let Some(home) = dirs::home_dir() {
            assert_eq!(tidy_path(&home.join(".config/izone/config.toml")), "~/.config/izone/config.toml");
        }
        assert_eq!(tidy_path(std::path::Path::new("/etc/izone.toml")), "/etc/izone.toml");
    }
}

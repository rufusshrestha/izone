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

/// Let the person choose one item from a menu: ↑/↓ to move, type an item's number to jump to it,
/// Enter to choose, Esc (or Ctrl+C) to cancel. Each item is (number shown and typed, label).
/// Drawn on stderr. Returns the chosen position, or None if cancelled or not at a terminal.
pub fn pick(title: &str, items: &[(String, String)], default: usize) -> Option<usize> {
    use crossterm::event::{read, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    if items.is_empty() || !interactive() {
        return None;
    }
    /// Puts the terminal back to normal however the menu ends.
    struct Raw;
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
            let _ = write!(std::io::stderr(), "\x1b[?25h");
        }
    }
    let mut err = std::io::stderr();
    let width = items.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(1);
    let draw = |err: &mut std::io::Stderr, selected: usize, first: bool| {
        if !first {
            let _ = write!(err, "\x1b[{}A", items.len() + 1); // back to the first item
        }
        for (i, (key, label)) in items.iter().enumerate() {
            if i == selected {
                let _ = write!(err, "\r\x1b[2K\x1b[36m❯ {:>w$}  {}\x1b[0m\r\n", key, label, w = width);
            } else {
                let _ = write!(err, "\r\x1b[2K  {:>w$}  {}\r\n", key, label, w = width);
            }
        }
        let _ = write!(err, "\r\x1b[2K\x1b[2m↑/↓ to move, type a number, Enter to choose, Esc to cancel\x1b[0m");
        let _ = err.flush();
    };
    let _ = writeln!(err, "{}", title);
    let mut selected = default.min(items.len() - 1);
    let _ = write!(err, "\x1b[?25l");
    if enable_raw_mode().is_err() {
        let _ = write!(err, "\x1b[?25h");
        return None;
    }
    let raw = Raw;
    draw(&mut err, selected, true);
    let mut typed = String::new();
    let choice = loop {
        let Ok(Event::Key(key)) = read() else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => selected = (selected + items.len() - 1) % items.len(),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => selected = (selected + 1) % items.len(),
            KeyCode::Home => selected = 0,
            KeyCode::End => selected = items.len() - 1,
            KeyCode::Enter => break Some(selected),
            KeyCode::Esc | KeyCode::Char('q') => break None,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break None,
            KeyCode::Char(d) if d.is_ascii_digit() => {
                // Jump to the item with this number; several digits make a longer number.
                typed.push(d);
                if !items.iter().any(|(k, _)| k.starts_with(typed.as_str())) {
                    typed = d.to_string();
                }
                if let Some(i) = items.iter().position(|(k, _)| *k == typed).or_else(|| items.iter().position(|(k, _)| k.starts_with(typed.as_str()))) {
                    selected = i;
                }
                draw(&mut err, selected, false);
                continue;
            }
            _ => {}
        }
        typed.clear();
        draw(&mut err, selected, false);
    };
    // Replace the menu with nothing; the caller says what was chosen.
    let _ = write!(err, "\r\x1b[2K");
    for _ in 0..items.len() {
        let _ = write!(err, "\x1b[1A\r\x1b[2K");
    }
    let _ = write!(err, "\x1b[1A\r\x1b[2K");
    let _ = err.flush();
    drop(raw);
    choice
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

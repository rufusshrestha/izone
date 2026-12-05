// izone/src/procstats.rs
//
// Process and container stats for the metrics (Linux; elsewhere the fields are empty):
// - the process, from /proc/self: CPU time, memory in use (RSS), threads, open files;
// - the cgroup izone runs in (in Docker: its container), from cgroup v2: CPU time, memory in
//   use and its limit. The cgroup comes from /proc/self/cgroup, never the machine-wide root.
// CPU is reported as cumulative seconds; Grafana turns the increase into a percentage.

use std::fs;
use std::time::Instant;

use serde::Serialize;

/// Kernel clock ticks per second for /proc times (USER_HZ, 100 on Linux).
const TICKS_PER_SECOND: f64 = 100.0;

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Stats {
    pub uptime_seconds: f64,
    pub cpu_seconds: Option<f64>,
    pub rss_bytes: Option<u64>,
    pub threads: Option<u32>,
    pub open_files: Option<u32>,
    pub container_cpu_seconds: Option<f64>,
    pub container_memory_bytes: Option<u64>,
    pub container_memory_limit_bytes: Option<u64>,
}

/// Read the current stats. `started` is when the program started (for its uptime).
pub fn read(started: Instant) -> Stats {
    let stat = fs::read_to_string("/proc/self/stat").ok();
    let (cpu_seconds, threads) = stat.as_deref().map(parse_stat).unwrap_or((None, None));
    Stats {
        uptime_seconds: started.elapsed().as_secs_f64(),
        cpu_seconds,
        rss_bytes: fs::read_to_string("/proc/self/status").ok().as_deref().and_then(parse_rss),
        threads,
        open_files: fs::read_dir("/proc/self/fd").ok().map(|d| d.count() as u32),
        container_cpu_seconds: cgroup_file("cpu.stat").as_deref().and_then(parse_cpu_stat),
        container_memory_bytes: cgroup_file("memory.current").and_then(|s| s.trim().parse().ok()),
        container_memory_limit_bytes: cgroup_file("memory.max").as_deref().and_then(parse_limit),
    }
}

/// A file of the cgroup (v2) this process is in. In a container the cgroup path is "/" and
/// /sys/fs/cgroup is the container's own; elsewhere it's the process's service or session.
fn cgroup_file(name: &str) -> Option<String> {
    let path = cgroup_path(&fs::read_to_string("/proc/self/cgroup").ok()?)?;
    fs::read_to_string(format!("/sys/fs/cgroup{}/{}", path.trim_end_matches('/'), name)).ok()
}

/// The cgroup v2 path from /proc/self/cgroup ("0::/user.slice/..."). None on cgroup v1.
fn cgroup_path(s: &str) -> Option<String> {
    s.lines().find_map(|l| l.strip_prefix("0::")).map(|p| p.trim().to_string()).filter(|p| p.starts_with('/'))
}

/// /proc/self/stat -> (CPU seconds = user + system, threads). The command name (field 2) is in
/// parentheses and may contain spaces, so fields are counted after its closing ")".
fn parse_stat(s: &str) -> (Option<f64>, Option<u32>) {
    let Some(rest) = s.rfind(')').map(|i| &s[i + 1..]) else { return (None, None) };
    let f: Vec<&str> = rest.split_whitespace().collect();
    // After ")": f[0] is field 3 (state), so field n is f[n - 3].
    let ticks = |n: usize| f.get(n - 3).and_then(|v| v.parse::<f64>().ok());
    let cpu = match (ticks(14), ticks(15)) {
        (Some(u), Some(s)) => Some((u + s) / TICKS_PER_SECOND),
        _ => None,
    };
    (cpu, f.get(20 - 3).and_then(|v| v.parse().ok()))
}

/// "VmRSS:     12345 kB" from /proc/self/status -> bytes.
fn parse_rss(s: &str) -> Option<u64> {
    let line = s.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// "usage_usec 123456" from cgroup v2 cpu.stat -> seconds.
fn parse_cpu_stat(s: &str) -> Option<f64> {
    let usec: f64 = s.lines().find_map(|l| l.strip_prefix("usage_usec "))?.trim().parse().ok()?;
    Some(usec / 1_000_000.0)
}

/// cgroup v2 memory.max: a number, or "max" (no limit -> None).
fn parse_limit(s: &str) -> Option<u64> {
    let s = s.trim();
    if s == "max" { None } else { s.parse().ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat() {
        // pid (comm with spaces) state ppid ... utime=field 14, stime=15, num_threads=20
        let line = "1234 (izone web (x)) S 1 1234 1234 0 -1 4194560 500 0 0 0 250 50 0 0 20 0 7 0 100 0 0";
        let (cpu, threads) = parse_stat(line);
        assert_eq!(cpu, Some(3.0), "(250 + 50) ticks / 100");
        assert_eq!(threads, Some(7));
        assert_eq!(parse_stat("garbage"), (None, None));
    }

    #[test]
    fn status_and_cgroup_files() {
        assert_eq!(parse_rss("Name:\tizone\nVmRSS:\t   20480 kB\nThreads:\t7\n"), Some(20480 * 1024));
        assert_eq!(parse_rss("Name:\tizone\n"), None);
        assert_eq!(parse_cpu_stat("usage_usec 2500000\nuser_usec 2000000\n"), Some(2.5));
        assert_eq!(parse_limit("max\n"), None);
        assert_eq!(parse_limit("536870912\n"), Some(536_870_912));
        assert_eq!(cgroup_path("0::/\n").as_deref(), Some("/"), "in a container");
        assert_eq!(cgroup_path("0::/user.slice/user-1000.slice/session-2.scope\n").as_deref(), Some("/user.slice/user-1000.slice/session-2.scope"));
        assert_eq!(cgroup_path("12:memory:/docker/abc\n"), None, "cgroup v1");
    }

    #[test]
    fn reads_this_process() {
        let s = read(Instant::now());
        if cfg!(target_os = "linux") {
            assert!(s.rss_bytes.unwrap_or(0) > 0 && s.threads.unwrap_or(0) >= 1 && s.cpu_seconds.is_some());
        }
    }
}

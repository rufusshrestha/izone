// izone/src/metrics.rs
//
// Metrics for `izone web`: every reading and action is written to PostgreSQL/TimescaleDB, for
// Grafana dashboards and (later) automation. The CLI never uses this.
//
// - Optional: with no IZONE_METRICS_URL / `metrics_url`, nothing is recorded and nothing changes.
// - Never in the way: `record` hands rows to a background writer through a bounded queue and
//   returns at once. The writer saves batches (about once a second) in one transaction.
// - Database down or unreachable: batches go to spool files (JSON lines, capped in size) and are
//   replayed, oldest first, once it's back.
// - The schema is created on first connection. With TimescaleDB, tables become hypertables with
//   compression; on plain PostgreSQL they stay ordinary tables.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use colored::Colorize;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const QUEUE_CAPACITY: usize = 20_000;
const BATCH_MAX: usize = 1_000;
const FLUSH_EVERY: Duration = Duration::from_secs(1);
const SPOOL_MAX_BYTES: u64 = 100 * 1024 * 1024;
const REPLAY_LINES_PER_ROUND: usize = 5_000; // so replaying a backlog never starves new data
const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const SCHEMA_VERSION: i32 = 2;

/// The tables izone writes. Only these names ever reach SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Table {
    SystemSnapshots,
    ZoneSnapshots,
    SolarReadings,
    WeatherSnapshots,
    Commands,
    HttpRequests,
    Errors,
    AutomationChanges,
    ProcessStats,
}

impl Table {
    const ALL: [Table; 9] = [
        Table::SystemSnapshots,
        Table::ZoneSnapshots,
        Table::SolarReadings,
        Table::WeatherSnapshots,
        Table::Commands,
        Table::HttpRequests,
        Table::Errors,
        Table::AutomationChanges,
        Table::ProcessStats,
    ];

    fn name(self) -> &'static str {
        match self {
            Table::SystemSnapshots => "system_snapshots",
            Table::ZoneSnapshots => "zone_snapshots",
            Table::SolarReadings => "solar_readings",
            Table::WeatherSnapshots => "weather_snapshots",
            Table::Commands => "commands",
            Table::HttpRequests => "http_requests",
            Table::Errors => "errors",
            Table::AutomationChanges => "automation_changes",
            Table::ProcessStats => "process_stats",
        }
    }
}

/// One row: column name -> value, including "time" (RFC 3339, UTC).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Record {
    table: Table,
    row: Value,
}

static QUEUE: OnceLock<SyncSender<Record>> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Is anything being recorded?
pub fn enabled() -> bool {
    QUEUE.get().is_some()
}

/// Queue a row (its "time" is set to now). Returns at once; does nothing when metrics are off.
pub fn record(table: Table, mut row: Map<String, Value>) {
    let Some(queue) = QUEUE.get() else { return };
    row.insert("time".into(), Value::String(rfc3339(SystemTime::now())));
    match queue.try_send(Record { table, row: Value::Object(row) }) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => {}
        Err(TrySendError::Full(_)) => {
            let n = DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n % 1000 == 0 {
                eprintln!("{} metrics: queue full, {} row(s) dropped so far", "✗".red(), n);
            }
        }
    }
}

/// Build a row from (column, value) pairs.
#[macro_export]
macro_rules! metrics_row {
    ($($k:literal => $v:expr),* $(,)?) => {{
        let mut m = serde_json::Map::new();
        $( m.insert($k.to_string(), serde_json::json!($v)); )*
        m
    }};
}

/// Start the background writer. Returns a description of the target for the startup log
/// (user@host:port/db, never the password).
pub fn start(url: &str) -> Result<String, String> {
    let mut config: postgres::Config = url.parse().map_err(|_| "the metrics URL isn't a valid PostgreSQL URL (postgres://user:password@host:5432/db)".to_string())?;
    config.connect_timeout(Duration::from_secs(5));
    config.keepalives(true);
    config.application_name("izone");
    let target = describe(&config);
    let (tx, rx) = mpsc::sync_channel(QUEUE_CAPACITY);
    QUEUE.set(tx).map_err(|_| "metrics already started".to_string())?;
    thread::Builder::new()
        .name("metrics".into())
        .spawn(move || Writer::new(config, spool_dir()).run(rx))
        .map_err(|e| format!("could not start the metrics writer: {}", e))?;
    Ok(target)
}

fn describe(c: &postgres::Config) -> String {
    let host = c
        .get_hosts()
        .first()
        .map(|h| match h {
            postgres::config::Host::Tcp(s) => s.clone(),
            #[cfg(unix)]
            postgres::config::Host::Unix(p) => p.display().to_string(),
        })
        .unwrap_or_else(|| "localhost".into());
    let port = c.get_ports().first().copied().unwrap_or(5432);
    format!("{}@{}:{}/{}", c.get_user().unwrap_or("?"), host, port, c.get_dbname().unwrap_or("?"))
}

/// Where unsent rows wait while the database is unreachable (izone's own data folder; in
/// Docker that's the izone-data volume).
fn spool_dir() -> PathBuf {
    std::env::var_os("IZONE_SPOOL_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|p| p.join("izone").join("metrics-spool")))
        .unwrap_or_else(|| PathBuf::from("metrics-spool"))
}

// ----------------------------------------------------------------------------
// Writer thread
// ----------------------------------------------------------------------------

struct Writer {
    config: postgres::Config,
    client: Option<postgres::Client>,
    next_connect: Instant,
    backoff: Duration,
    last_error: Option<String>,
    spool: Spool,
}

impl Writer {
    fn new(config: postgres::Config, spool: PathBuf) -> Writer {
        Writer { config, client: None, next_connect: Instant::now(), backoff: BACKOFF_MIN, last_error: None, spool: Spool::new(spool) }
    }

    fn run(mut self, rx: Receiver<Record>) {
        let mut batch = Vec::with_capacity(BATCH_MAX);
        loop {
            // Gather up to a second's worth of rows.
            let deadline = Instant::now() + FLUSH_EVERY;
            let mut closed = false;
            while batch.len() < BATCH_MAX {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(r) => batch.push(r),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        closed = true;
                        break;
                    }
                }
            }
            self.ensure_connected();
            if !batch.is_empty() {
                self.save(&batch);
                batch.clear();
            }
            if self.client.is_some() {
                self.replay_some();
            }
            if closed {
                return;
            }
        }
    }

    fn ensure_connected(&mut self) {
        if self.client.is_some() || Instant::now() < self.next_connect {
            return;
        }
        match connect(&self.config) {
            Ok((client, note)) => {
                println!("{} metrics: connected to the database{}", "✓".green(), note);
                self.client = Some(client);
                self.backoff = BACKOFF_MIN;
                self.last_error = None;
            }
            Err(e) => self.failed(e),
        }
    }

    /// Note a failure (logged once until it changes) and wait before reconnecting.
    fn failed(&mut self, e: String) {
        if self.last_error.as_deref() != Some(&e) {
            eprintln!("{} metrics: {} (keeping rows in {} until it's back)", "✗".red(), e, self.spool.dir.display());
            self.last_error = Some(e);
        }
        self.client = None;
        self.next_connect = Instant::now() + self.backoff;
        self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
    }

    fn save(&mut self, batch: &[Record]) {
        if let Some(client) = self.client.as_mut() {
            match insert(client, batch) {
                Ok(()) => return,
                Err(e) => self.failed(e),
            }
        }
        self.spool.append(batch);
    }

    fn replay_some(&mut self) {
        let Some(client) = self.client.as_mut() else { return };
        if let Err(e) = self.spool.replay(client, REPLAY_LINES_PER_ROUND) {
            self.failed(e);
        }
    }
}

fn connect(config: &postgres::Config) -> Result<(postgres::Client, String), String> {
    let mut client = config.connect(postgres::NoTls).map_err(|e| format!("can't connect to the database: {}", short(&e)))?;
    let note = migrate(&mut client)?;
    Ok((client, note))
}

/// Database errors without the noise ("db error: ERROR: ..." -> the message).
fn short(e: &postgres::Error) -> String {
    e.as_db_error().map(|d| d.message().to_string()).unwrap_or_else(|| e.to_string())
}

/// Save a batch: one statement per table, all in one transaction.
fn insert(client: &mut postgres::Client, batch: &[Record]) -> Result<(), String> {
    let mut tx = client.transaction().map_err(|e| format!("database write failed: {}", short(&e)))?;
    for table in Table::ALL {
        let rows: Vec<&Value> = batch.iter().filter(|r| r.table == table).map(|r| &r.row).collect();
        if rows.is_empty() {
            continue;
        }
        let json = serde_json::to_string(&rows).map_err(|e| e.to_string())?;
        let sql = format!("INSERT INTO {t} SELECT * FROM jsonb_populate_recordset(NULL::{t}, $1::text::jsonb)", t = table.name());
        tx.execute(sql.as_str(), &[&json]).map_err(|e| format!("database write to {} failed: {}", table.name(), short(&e)))?;
    }
    tx.commit().map_err(|e| format!("database write failed: {}", short(&e)))
}

// ----------------------------------------------------------------------------
// Schema
// ----------------------------------------------------------------------------

const TABLES_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS izone_schema (version integer NOT NULL);
CREATE TABLE IF NOT EXISTS system_snapshots (
    time timestamptz NOT NULL, source text, sys_on boolean, mode smallint, fan smallint,
    setpoint real, temp real, supply real, sleep_timer integer, warnings text, ac_error text, raw jsonb);
CREATE TABLE IF NOT EXISTS zone_snapshots (
    time timestamptz NOT NULL, source text, zone smallint NOT NULL, name text, mode smallint,
    temp real, setpoint real, max_air smallint, min_air smallint, sensor_fault boolean, damper_fault boolean, raw jsonb);
CREATE TABLE IF NOT EXISTS solar_readings (
    time timestamptz NOT NULL, pv_w real, load_w real, grid_w real, battery_w real, battery_soc real,
    energy_today_wh real, self_consumption_pct real, autonomy_pct real);
CREATE TABLE IF NOT EXISTS weather_snapshots (
    time timestamptz NOT NULL, location text, latitude double precision, longitude double precision,
    temp real, feels_like real, humidity real, wind_kmh real, uv real, code smallint, forecast jsonb);
CREATE TABLE IF NOT EXISTS commands (
    time timestamptz NOT NULL, source text, path text, request jsonb, ok boolean, status smallint,
    duration_ms real, error text);
CREATE TABLE IF NOT EXISTS http_requests (
    time timestamptz NOT NULL, method text, path text, status smallint, duration_ms real);
CREATE TABLE IF NOT EXISTS errors (time timestamptz NOT NULL, source text, message text);
CREATE TABLE IF NOT EXISTS automation_changes (time timestamptz NOT NULL, enabled boolean, source text);
CREATE TABLE IF NOT EXISTS process_stats (
    time timestamptz NOT NULL, uptime_seconds double precision, cpu_seconds double precision,
    rss_bytes bigint, threads integer, open_files integer,
    container_cpu_seconds double precision, container_memory_bytes bigint, container_memory_limit_bytes bigint);
CREATE INDEX IF NOT EXISTS zone_snapshots_zone_time ON zone_snapshots (zone, time DESC);
"#;

/// TimescaleDB setup for schema version 1, run once. Readings are compressed after 7 days. Raw
/// readings are kept: a retention limit comes with the summaries (phase 3), so no history is
/// ever dropped before it's summarised. HTTP request logs are kept for 90 days.
const TIMESCALE_SQL: &str = r#"
SELECT create_hypertable('system_snapshots', 'time', if_not_exists => TRUE, migrate_data => TRUE);
SELECT create_hypertable('zone_snapshots', 'time', if_not_exists => TRUE, migrate_data => TRUE);
SELECT create_hypertable('solar_readings', 'time', if_not_exists => TRUE, migrate_data => TRUE);
SELECT create_hypertable('weather_snapshots', 'time', if_not_exists => TRUE, migrate_data => TRUE);
SELECT create_hypertable('commands', 'time', if_not_exists => TRUE, migrate_data => TRUE);
SELECT create_hypertable('http_requests', 'time', if_not_exists => TRUE, migrate_data => TRUE);
SELECT create_hypertable('errors', 'time', if_not_exists => TRUE, migrate_data => TRUE);
SELECT create_hypertable('automation_changes', 'time', if_not_exists => TRUE, migrate_data => TRUE);
ALTER TABLE system_snapshots SET (timescaledb.compress);
ALTER TABLE zone_snapshots SET (timescaledb.compress, timescaledb.compress_segmentby = 'zone');
ALTER TABLE solar_readings SET (timescaledb.compress);
ALTER TABLE weather_snapshots SET (timescaledb.compress);
ALTER TABLE http_requests SET (timescaledb.compress);
SELECT add_compression_policy('system_snapshots', INTERVAL '7 days', if_not_exists => TRUE);
SELECT add_compression_policy('zone_snapshots', INTERVAL '7 days', if_not_exists => TRUE);
SELECT add_compression_policy('solar_readings', INTERVAL '7 days', if_not_exists => TRUE);
SELECT add_compression_policy('weather_snapshots', INTERVAL '7 days', if_not_exists => TRUE);
SELECT add_compression_policy('http_requests', INTERVAL '7 days', if_not_exists => TRUE);
SELECT add_retention_policy('http_requests', INTERVAL '90 days', if_not_exists => TRUE);
"#;

/// TimescaleDB setup added in schema version 2 (process and container stats).
const TIMESCALE_SQL_V2: &str = r#"
SELECT create_hypertable('process_stats', 'time', if_not_exists => TRUE, migrate_data => TRUE);
ALTER TABLE process_stats SET (timescaledb.compress);
SELECT add_compression_policy('process_stats', INTERVAL '7 days', if_not_exists => TRUE);
"#;

/// Grafana's read-only user (created by the database's first-start script) may read every table.
const GRANTS_SQL: &str = r#"
DO $$ BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'grafana_reader') THEN
    GRANT USAGE ON SCHEMA public TO grafana_reader;
    GRANT SELECT ON ALL TABLES IN SCHEMA public TO grafana_reader;
  END IF;
END $$;
"#;

/// Create or update the schema. Returns a note for the log (e.g. TimescaleDB missing).
fn migrate(client: &mut postgres::Client) -> Result<String, String> {
    let fail = |e: postgres::Error| format!("can't set up the metrics tables: {}", short(&e));
    client.batch_execute(TABLES_SQL).map_err(fail)?;
    let version: i32 = client.query_opt("SELECT max(version) FROM izone_schema", &[]).map_err(fail)?.and_then(|r| r.get(0)).unwrap_or(0);
    let mut note = String::new();
    if version < SCHEMA_VERSION {
        // TimescaleDB is optional: without it the tables stay plain (no compression).
        // Each version's setup runs once, in order, so an older database is brought up to date.
        match client.batch_execute("CREATE EXTENSION IF NOT EXISTS timescaledb") {
            Ok(()) => {
                if version < 1 {
                    client.batch_execute(TIMESCALE_SQL).map_err(fail)?;
                }
                if version < 2 {
                    client.batch_execute(TIMESCALE_SQL_V2).map_err(fail)?;
                }
            }
            Err(e) => note = format!(" (TimescaleDB isn't available: {}; using plain tables without compression)", short(&e)),
        }
        client.execute("INSERT INTO izone_schema (version) VALUES ($1)", &[&SCHEMA_VERSION]).map_err(fail)?;
    }
    client.batch_execute(GRANTS_SQL).map_err(fail)?;
    Ok(note)
}

// ----------------------------------------------------------------------------
// Spool: rows waiting for the database
// ----------------------------------------------------------------------------

struct Spool {
    dir: PathBuf,
    full_warned: bool,
}

impl Spool {
    fn new(dir: PathBuf) -> Spool {
        Spool { dir, full_warned: false }
    }

    /// Spool files, oldest first.
    fn files(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(&self.dir)
            .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().map_or(false, |x| x == "jsonl")).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    fn size(&self) -> u64 {
        self.files().iter().filter_map(|p| fs::metadata(p).ok()).map(|m| m.len()).sum()
    }

    fn append(&mut self, batch: &[Record]) {
        if self.size() >= SPOOL_MAX_BYTES {
            if !self.full_warned {
                eprintln!("{} metrics: the spool in {} is full ({} MB); new rows are dropped until the database is back", "✗".red(), self.dir.display(), SPOOL_MAX_BYTES / 1024 / 1024);
                self.full_warned = true;
            }
            DROPPED.fetch_add(batch.len() as u64, Ordering::Relaxed);
            return;
        }
        self.full_warned = false;
        if let Err(e) = self.write(batch) {
            eprintln!("{} metrics: can't write the spool in {}: {}", "✗".red(), self.dir.display(), e);
        }
    }

    fn write(&self, batch: &[Record]) -> std::io::Result<()> {
        create_private_dir(&self.dir)?;
        // One file per hour, named so they sort oldest first.
        let hour = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() / 3600).unwrap_or(0);
        let path = self.dir.join(format!("spool-{:012}.jsonl", hour));
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(path)?;
        let mut text = String::new();
        for r in batch {
            if let Ok(line) = serde_json::to_string(r) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        f.write_all(text.as_bytes())
    }

    /// Send up to `max_lines` spooled rows, oldest first. A file is deleted once it's all sent;
    /// a partly sent file is rewritten with what's left. Unreadable lines are skipped.
    fn replay(&mut self, client: &mut postgres::Client, max_lines: usize) -> Result<(), String> {
        let mut budget = max_lines;
        for path in self.files() {
            if budget == 0 {
                break;
            }
            let Ok(f) = fs::File::open(&path) else { continue };
            let lines: Vec<String> = BufReader::new(f).lines().map_while(Result::ok).collect();
            let take = lines.len().min(budget);
            let records: Vec<Record> = lines[..take].iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
            for chunk in records.chunks(BATCH_MAX) {
                insert(client, chunk)?; // on failure the file is left as it was
            }
            budget -= take;
            if take == lines.len() {
                let _ = fs::remove_file(&path);
            } else {
                let rest = lines[take..].join("\n") + "\n";
                fs::write(&path, rest).map_err(|e| format!("can't update the spool: {}", e))?;
            }
            println!("{} metrics: sent {} spooled row(s) from {}", "✓".green(), take, path.file_name().unwrap_or_default().to_string_lossy());
        }
        Ok(())
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

// ----------------------------------------------------------------------------
// Time
// ----------------------------------------------------------------------------

/// RFC 3339 in UTC with milliseconds, e.g. "2026-12-05T01:02:03.456Z".
fn rfc3339(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970-01-01 -> civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year,
        month,
        day,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        d.subsec_millis()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        let at = |s: u64, ms: u64| rfc3339(UNIX_EPOCH + Duration::from_millis(s * 1000 + ms));
        assert_eq!(at(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(at(951_782_400, 5), "2000-02-29T00:00:00.005Z", "leap day");
        assert_eq!(at(1_796_432_523, 456), "2026-12-05T01:02:03.456Z");
        assert_eq!(at(4_102_444_799, 999), "2099-12-31T23:59:59.999Z");
    }

    #[test]
    fn spool_round_trip_and_cap() {
        let dir = std::env::temp_dir().join(format!("izone-spool-test-{}", std::process::id()));
        let mut s = Spool::new(dir.clone());
        let rec = |n: i64| Record { table: Table::Errors, row: serde_json::json!({"time": "2026-12-05T00:00:00.000Z", "source": "test", "message": n.to_string()}) };
        s.append(&[rec(1), rec(2)]);
        s.append(&[rec(3)]);
        let files = s.files();
        assert_eq!(files.len(), 1);
        let text = fs::read_to_string(&files[0]).unwrap();
        let back: Vec<Record> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(back, vec![rec(1), rec(2), rec(3)]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&files[0]).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn table_names_are_fixed() {
        let names: Vec<&str> = Table::ALL.iter().map(|t| t.name()).collect();
        assert!(names.iter().all(|n| n.chars().all(|c| c.is_ascii_lowercase() || c == '_')));
        let json = serde_json::to_string(&Table::ZoneSnapshots).unwrap();
        assert_eq!(json, "\"zone_snapshots\"");
    }

    #[test]
    fn urls_are_described_without_passwords() {
        let c: postgres::Config = "postgres://izone:s3cret@timescaledb:5432/izone".parse().unwrap();
        assert_eq!(describe(&c), "izone@timescaledb:5432/izone");
    }
}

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
const SCHEMA_VERSION: i32 = 5;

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

/// Recent readings from the metrics database, for `izone web`'s in-memory history at startup (so
/// trends don't wait for new readings). Times are unix seconds.
#[derive(Default, Debug)]
pub struct Recent {
    /// (time, temperature, setpoint, on)
    pub system: Vec<(f64, Option<f64>, Option<f64>, Option<bool>)>,
    /// (time, zone, temperature): zones with a working sensor only, as the live readings.
    pub zones: Vec<(f64, i16, f64)>,
    /// (time, production, home use, grid)
    pub solar: Vec<(f64, Option<f64>, Option<f64>, Option<f64>)>,
    /// (time, outside temperature)
    pub outside: Vec<(f64, f64)>,
}

impl Recent {
    pub fn len(&self) -> usize {
        self.system.len() + self.zones.len() + self.solar.len() + self.outside.len()
    }
}

/// Read the last `seconds` of readings (one short connection, 5-second timeout).
pub fn recent(url: &str, seconds: f64) -> Result<Recent, String> {
    let mut config: postgres::Config = url.parse().map_err(|_| "the metrics URL isn't a valid PostgreSQL URL".to_string())?;
    config.connect_timeout(Duration::from_secs(5));
    config.application_name("izone (history)");
    let mut client = config.connect(postgres::NoTls).map_err(|e| format!("can't connect to the database: {}", short(&e)))?;
    let fail = |e: postgres::Error| format!("can't read recent readings: {}", short(&e));
    let since = "now() - make_interval(secs => $1)";
    let epoch = "extract(epoch FROM time)::float8";
    let mut r = Recent::default();
    for row in client
        .query(&format!("SELECT {epoch}, temp::float8, setpoint::float8, sys_on FROM system_snapshots WHERE time > {since} ORDER BY time"), &[&seconds])
        .map_err(fail)?
    {
        r.system.push((row.get(0), row.get(1), row.get(2), row.get(3)));
    }
    for row in client
        .query(
            &format!(
                "SELECT {epoch}, zone, temp::float8 FROM zone_snapshots WHERE time > {since} AND temp IS NOT NULL \
                 AND NOT coalesce(sensor_fault, false) AND coalesce((raw->>'SensType')::int, 0) <> 255 \
                 AND coalesce((raw->>'ZoneType')::int, 0) <> 1 ORDER BY time"
            ),
            &[&seconds],
        )
        .map_err(fail)?
    {
        r.zones.push((row.get(0), row.get(1), row.get(2)));
    }
    for row in client
        .query(&format!("SELECT {epoch}, pv_w::float8, load_w::float8, grid_w::float8 FROM solar_readings WHERE time > {since} ORDER BY time"), &[&seconds])
        .map_err(fail)?
    {
        r.solar.push((row.get(0), row.get(1), row.get(2), row.get(3)));
    }
    for row in client
        .query(&format!("SELECT {epoch}, temp::float8 FROM weather_snapshots WHERE time > {since} AND temp IS NOT NULL ORDER BY time"), &[&seconds])
        .map_err(fail)?
    {
        r.outside.push((row.get(0), row.get(1)));
    }
    Ok(r)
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
CREATE TABLE IF NOT EXISTS izone_info (key text PRIMARY KEY, value text);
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

/// TimescaleDB setup for schema version 1, run once. Readings are compressed after 7 days and
/// kept (they're small once compressed). HTTP request logs are kept for 90 days.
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

/// TimescaleDB setup added in schema version 3: summaries for the dashboards, so years of history
/// draw quickly. Each is one statement, run on its own (continuous aggregates can't be created or
/// refreshed inside a transaction).
/// - 5-minute and hourly summaries of the system, zones and solar, and hourly weather. They're
///   kept up to date by TimescaleDB and include the latest readings not yet summarised.
/// - Zone temperatures count only zones with a working sensor (as the web UI shows them).
/// - izone_*_series(from, to, step seconds): what the dashboards draw. Each reads the raw
///   readings, the 5-minute or the hourly summary, whichever suits the step.
/// - izone_daily(from, to, time zone): energy and aircon running hours per day.
const TIMESCALE_SQL_V3: &[&str] = &[
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS system_5m WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '5 minutes', time) AS bucket, avg(temp) AS temp, avg(setpoint) AS setpoint,
              avg(supply) AS supply, avg(sys_on::int::float8) AS on_fraction
       FROM system_snapshots GROUP BY 1 WITH NO DATA"#,
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS zone_5m WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '5 minutes', time) AS bucket, zone, last(name, time) AS name,
              avg(CASE WHEN NOT coalesce(sensor_fault, false) AND coalesce((raw->>'SensType')::int, 0) <> 255
                            AND coalesce((raw->>'ZoneType')::int, 0) <> 1 THEN temp END) AS temp,
              avg(setpoint) AS setpoint
       FROM zone_snapshots GROUP BY 1, 2 WITH NO DATA"#,
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS solar_5m WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '5 minutes', time) AS bucket, avg(pv_w) AS pv_w, avg(load_w) AS load_w,
              avg(grid_w) AS grid_w, avg(greatest(grid_w, 0)) AS import_w, avg(greatest(-grid_w, 0)) AS export_w,
              avg(battery_w) AS battery_w, avg(battery_soc) AS battery_soc
       FROM solar_readings GROUP BY 1 WITH NO DATA"#,
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS system_1h WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '1 hour', bucket) AS bucket, avg(temp) AS temp, avg(setpoint) AS setpoint,
              avg(supply) AS supply, avg(on_fraction) AS on_fraction
       FROM system_5m GROUP BY 1 WITH NO DATA"#,
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS zone_1h WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '1 hour', bucket) AS bucket, zone, last(name, bucket) AS name,
              avg(temp) AS temp, avg(setpoint) AS setpoint
       FROM zone_5m GROUP BY 1, 2 WITH NO DATA"#,
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS solar_1h WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '1 hour', bucket) AS bucket, avg(pv_w) AS pv_w, avg(load_w) AS load_w,
              avg(grid_w) AS grid_w, avg(import_w) AS import_w, avg(export_w) AS export_w,
              avg(battery_w) AS battery_w, avg(battery_soc) AS battery_soc
       FROM solar_5m GROUP BY 1 WITH NO DATA"#,
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS weather_1h WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '1 hour', time) AS bucket, avg(temp) AS temp, avg(feels_like) AS feels_like,
              avg(humidity) AS humidity, avg(wind_kmh) AS wind_kmh, avg(uv) AS uv, max(uv) AS uv_max
       FROM weather_snapshots GROUP BY 1 WITH NO DATA"#,
    "SELECT add_continuous_aggregate_policy('system_5m', start_offset => INTERVAL '1 day', end_offset => INTERVAL '5 minutes', schedule_interval => INTERVAL '5 minutes', if_not_exists => TRUE)",
    "SELECT add_continuous_aggregate_policy('zone_5m', start_offset => INTERVAL '1 day', end_offset => INTERVAL '5 minutes', schedule_interval => INTERVAL '5 minutes', if_not_exists => TRUE)",
    "SELECT add_continuous_aggregate_policy('solar_5m', start_offset => INTERVAL '1 day', end_offset => INTERVAL '5 minutes', schedule_interval => INTERVAL '5 minutes', if_not_exists => TRUE)",
    "SELECT add_continuous_aggregate_policy('system_1h', start_offset => INTERVAL '3 days', end_offset => INTERVAL '1 hour', schedule_interval => INTERVAL '30 minutes', if_not_exists => TRUE)",
    "SELECT add_continuous_aggregate_policy('zone_1h', start_offset => INTERVAL '3 days', end_offset => INTERVAL '1 hour', schedule_interval => INTERVAL '30 minutes', if_not_exists => TRUE)",
    "SELECT add_continuous_aggregate_policy('solar_1h', start_offset => INTERVAL '3 days', end_offset => INTERVAL '1 hour', schedule_interval => INTERVAL '30 minutes', if_not_exists => TRUE)",
    "SELECT add_continuous_aggregate_policy('weather_1h', start_offset => INTERVAL '3 days', end_offset => INTERVAL '1 hour', schedule_interval => INTERVAL '30 minutes', if_not_exists => TRUE)",
    // Summarise what's already recorded (a database from before version 3), finest first.
    "CALL refresh_continuous_aggregate('system_5m', NULL, NULL)",
    "CALL refresh_continuous_aggregate('zone_5m', NULL, NULL)",
    "CALL refresh_continuous_aggregate('solar_5m', NULL, NULL)",
    "CALL refresh_continuous_aggregate('system_1h', NULL, NULL)",
    "CALL refresh_continuous_aggregate('zone_1h', NULL, NULL)",
    "CALL refresh_continuous_aggregate('solar_1h', NULL, NULL)",
    "CALL refresh_continuous_aggregate('weather_1h', NULL, NULL)",
    r#"CREATE OR REPLACE FUNCTION izone_system_series(p_from timestamptz, p_to timestamptz, p_step double precision)
       RETURNS TABLE ("time" timestamptz, temp float8, setpoint float8, supply float8, on_pct float8)
       LANGUAGE sql STABLE AS $$
         WITH s AS (SELECT make_interval(secs => greatest(p_step, 30)) AS step)
         SELECT time_bucket(s.step, r.time), avg(r.temp), avg(r.setpoint), avg(r.supply), 100 * avg(r.sys_on::int::float8)
           FROM system_snapshots r, s WHERE p_step < 300 AND r.time >= p_from AND r.time < p_to GROUP BY 1
         UNION ALL
         SELECT time_bucket(s.step, m.bucket), avg(m.temp), avg(m.setpoint), avg(m.supply), 100 * avg(m.on_fraction)
           FROM system_5m m, s WHERE p_step >= 300 AND p_step < 3600 AND m.bucket >= p_from - INTERVAL '5 minutes' AND m.bucket < p_to GROUP BY 1
         UNION ALL
         SELECT time_bucket(s.step, h.bucket), avg(h.temp), avg(h.setpoint), avg(h.supply), 100 * avg(h.on_fraction)
           FROM system_1h h, s WHERE p_step >= 3600 AND h.bucket >= p_from - INTERVAL '1 hour' AND h.bucket < p_to GROUP BY 1
         ORDER BY 1
       $$"#,
    // Zone names tidied for display, as the web UI and CLI show them ("master_bed" -> "Master Bed").
    r#"CREATE OR REPLACE FUNCTION izone_pretty(p text) RETURNS text LANGUAGE sql IMMUTABLE AS $$
         SELECT string_agg(upper(left(w, 1)) || substr(w, 2), '' ORDER BY n)
           FROM regexp_split_to_table(regexp_replace(trim(translate(p, '_-', '  ')), '\s+', ' ', 'g'), '(?<=[ /])')
                WITH ORDINALITY AS t(w, n)
       $$"#,
    r#"CREATE OR REPLACE FUNCTION izone_zone_series(p_from timestamptz, p_to timestamptz, p_step double precision)
       RETURNS TABLE ("time" timestamptz, zone smallint, name text, temp float8, setpoint float8)
       LANGUAGE sql STABLE AS $$
         WITH s AS (SELECT make_interval(secs => greatest(p_step, 30)) AS step)
         SELECT t, z, coalesce(izone_pretty(n), 'Zone ' || (z + 1)), temp, setpoint FROM (
           SELECT time_bucket(s.step, r.time) AS t, r.zone AS z, last(r.name, r.time) AS n,
                  avg(CASE WHEN NOT coalesce(r.sensor_fault, false) AND coalesce((r.raw->>'SensType')::int, 0) <> 255
                                AND coalesce((r.raw->>'ZoneType')::int, 0) <> 1 THEN r.temp END) AS temp, avg(r.setpoint) AS setpoint
             FROM zone_snapshots r, s WHERE p_step < 300 AND r.time >= p_from AND r.time < p_to GROUP BY 1, 2
           UNION ALL
           SELECT time_bucket(s.step, m.bucket), m.zone, last(m.name, m.bucket), avg(m.temp), avg(m.setpoint)
             FROM zone_5m m, s WHERE p_step >= 300 AND p_step < 3600 AND m.bucket >= p_from - INTERVAL '5 minutes' AND m.bucket < p_to GROUP BY 1, 2
           UNION ALL
           SELECT time_bucket(s.step, h.bucket), h.zone, last(h.name, h.bucket), avg(h.temp), avg(h.setpoint)
             FROM zone_1h h, s WHERE p_step >= 3600 AND h.bucket >= p_from - INTERVAL '1 hour' AND h.bucket < p_to GROUP BY 1, 2
         ) x ORDER BY 1, 2
       $$"#,
    r#"CREATE OR REPLACE FUNCTION izone_solar_series(p_from timestamptz, p_to timestamptz, p_step double precision)
       RETURNS TABLE ("time" timestamptz, pv_w float8, load_w float8, grid_w float8, battery_w float8, battery_soc float8)
       LANGUAGE sql STABLE AS $$
         WITH s AS (SELECT make_interval(secs => greatest(p_step, 10)) AS step)
         SELECT time_bucket(s.step, r.time), avg(r.pv_w), avg(r.load_w), avg(r.grid_w), avg(r.battery_w), avg(r.battery_soc)
           FROM solar_readings r, s WHERE p_step < 300 AND r.time >= p_from AND r.time < p_to GROUP BY 1
         UNION ALL
         SELECT time_bucket(s.step, m.bucket), avg(m.pv_w), avg(m.load_w), avg(m.grid_w), avg(m.battery_w), avg(m.battery_soc)
           FROM solar_5m m, s WHERE p_step >= 300 AND p_step < 3600 AND m.bucket >= p_from - INTERVAL '5 minutes' AND m.bucket < p_to GROUP BY 1
         UNION ALL
         SELECT time_bucket(s.step, h.bucket), avg(h.pv_w), avg(h.load_w), avg(h.grid_w), avg(h.battery_w), avg(h.battery_soc)
           FROM solar_1h h, s WHERE p_step >= 3600 AND h.bucket >= p_from - INTERVAL '1 hour' AND h.bucket < p_to GROUP BY 1
         ORDER BY 1
       $$"#,
    r#"CREATE OR REPLACE FUNCTION izone_weather_series(p_from timestamptz, p_to timestamptz, p_step double precision)
       RETURNS TABLE ("time" timestamptz, temp float8, feels_like float8, humidity float8, uv float8)
       LANGUAGE sql STABLE AS $$
         WITH s AS (SELECT make_interval(secs => greatest(p_step, 600)) AS step)
         SELECT time_bucket(s.step, r.time), avg(r.temp), avg(r.feels_like), avg(r.humidity), avg(r.uv)
           FROM weather_snapshots r, s WHERE p_step < 3600 AND r.time >= p_from AND r.time < p_to GROUP BY 1
         UNION ALL
         SELECT time_bucket(s.step, h.bucket), avg(h.temp), avg(h.feels_like), avg(h.humidity), avg(h.uv)
           FROM weather_1h h, s WHERE p_step >= 3600 AND h.bucket >= p_from - INTERVAL '1 hour' AND h.bucket < p_to GROUP BY 1
         ORDER BY 1
       $$"#,
    // Per day in the given time zone. Each 5-minute summary is 1/12 of an hour: W -> Wh.
    r#"CREATE OR REPLACE FUNCTION izone_daily(p_from timestamptz, p_to timestamptz, p_tz text)
       RETURNS TABLE ("time" timestamptz, ac_hours float8, pv_kwh float8, load_kwh float8, import_kwh float8, export_kwh float8)
       LANGUAGE sql STABLE AS $$
         WITH sys AS (
           SELECT time_bucket(INTERVAL '1 day', bucket, p_tz) AS day, sum(on_fraction) / 12 AS ac_hours
             FROM system_5m WHERE bucket >= p_from - INTERVAL '1 day' AND bucket < p_to GROUP BY 1),
         sol AS (
           SELECT time_bucket(INTERVAL '1 day', bucket, p_tz) AS day, sum(pv_w) / 12000 AS pv_kwh, sum(load_w) / 12000 AS load_kwh,
                  sum(import_w) / 12000 AS import_kwh, sum(export_w) / 12000 AS export_kwh
             FROM solar_5m WHERE bucket >= p_from - INTERVAL '1 day' AND bucket < p_to GROUP BY 1)
         SELECT coalesce(sys.day, sol.day), sys.ac_hours, sol.pv_kwh, sol.load_kwh, sol.import_kwh, sol.export_kwh
           FROM sys FULL JOIN sol ON sys.day = sol.day
          WHERE coalesce(sys.day, sol.day) >= time_bucket(INTERVAL '1 day', p_from, p_tz)
          ORDER BY 1
       $$"#,
];

/// TimescaleDB setup added in schema version 4: efficiency.
/// - aircon_5m: per 5 minutes, how much of the time the aircon was cooling or heating, and the
///   coil temperature difference (room vs supply air). Cooling or heating is read from the supply
///   air (more than 1 °C colder or warmer than the room while on), so Auto mode counts correctly.
/// - ctrl_zone: the zone the controller follows (iZone's control zone; it changes when the zones
///   control the system). izone_zone_names() gives each zone's latest display name;
///   izone_control_zone(from, to, step) each zone's state over time (followed or not), and
///   izone_control_share(from, to) each zone's share of the aircon's running time as control zone.
/// - izone_efficiency_daily(from, to, time zone): per day, with 7-day trends.
///   * Aircon energy is estimated: the home's use above its average while the aircon was off
///     that day (at least an hour off), else the previous 7 days' average; unknown (NULL, not 0)
///     until izone has seen the aircon off. The aircon's own power isn't measured.
///   * Efficiency = degree-hours held (outside vs inside, while running) per estimated kWh.
///     Days with under half an hour or 0.5 kWh of running are left out (too little to judge).
///   * Self-sufficiency and solar used at home, in %.
const TIMESCALE_SQL_V4: &[&str] = &[
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS aircon_5m WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
       SELECT time_bucket(INTERVAL '5 minutes', time) AS bucket,
              avg(CASE WHEN sys_on AND supply < temp - 1 THEN 1 ELSE 0 END::float8) AS cooling_fraction,
              avg(CASE WHEN sys_on AND supply > temp + 1 THEN 1 ELSE 0 END::float8) AS heating_fraction,
              avg(CASE WHEN sys_on AND supply < temp - 1 THEN temp - supply END) AS cooling_delta,
              avg(CASE WHEN sys_on AND supply > temp + 1 THEN supply - temp END) AS heating_delta,
              avg(temp) AS inside,
              avg(sys_on::int::float8) AS on_fraction,
              last(CASE WHEN raw->>'CtrlZone' ~ '^[0-9]+$' THEN (raw->>'CtrlZone')::int END, time) AS ctrl_zone
       FROM system_snapshots GROUP BY 1 WITH NO DATA"#,
    "SELECT add_continuous_aggregate_policy('aircon_5m', start_offset => INTERVAL '1 day', end_offset => INTERVAL '5 minutes', schedule_interval => INTERVAL '5 minutes', if_not_exists => TRUE)",
    "CALL refresh_continuous_aggregate('aircon_5m', NULL, NULL)",
    r#"CREATE OR REPLACE FUNCTION izone_zone_names() RETURNS TABLE (zone smallint, name text) LANGUAGE sql STABLE AS $$
         SELECT zone, coalesce(izone_pretty(last(name, bucket)), 'Zone ' || (zone + 1)) FROM zone_5m GROUP BY zone
       $$"#,
    // One row per zone and step: whether the controller followed it, with the aircon on or off.
    r#"CREATE OR REPLACE FUNCTION izone_control_zone(p_from timestamptz, p_to timestamptz, p_step double precision)
       RETURNS TABLE ("time" timestamptz, zone smallint, name text, state text) LANGUAGE sql STABLE AS $$
         WITH x AS (
           SELECT time_bucket(make_interval(secs => greatest(p_step, 300)), bucket) AS t, last(ctrl_zone, bucket) AS c,
                  avg(on_fraction) AS on_f
             FROM aircon_5m WHERE bucket >= p_from - INTERVAL '5 minutes' AND bucket < p_to GROUP BY 1)
         SELECT x.t, n.zone, n.name,
                CASE WHEN x.c IS DISTINCT FROM n.zone THEN 'Not followed'
                     WHEN x.on_f >= 0.5 THEN 'Followed, aircon on' ELSE 'Followed, aircon off' END
           FROM x CROSS JOIN izone_zone_names() n
          ORDER BY 1, 2
       $$"#,
    // Weighted by running time: a zone counts while the aircon is on and following it.
    r#"CREATE OR REPLACE FUNCTION izone_control_share(p_from timestamptz, p_to timestamptz)
       RETURNS TABLE (name text, hours float8, share float8) LANGUAGE sql STABLE AS $$
         WITH r AS (SELECT ctrl_zone AS c, sum(on_fraction) / 12 AS h FROM aircon_5m
                     WHERE bucket >= p_from AND bucket < p_to AND ctrl_zone IS NOT NULL GROUP BY 1)
         SELECT coalesce(n.name, 'Zone ' || (r.c + 1)), r.h, 100 * r.h / nullif(sum(r.h) OVER (), 0)
           FROM r LEFT JOIN izone_zone_names() n ON n.zone = r.c
          WHERE r.h > 0
          ORDER BY r.h DESC
       $$"#,
    r#"CREATE OR REPLACE FUNCTION izone_efficiency_daily(p_from timestamptz, p_to timestamptz, p_tz text)
       RETURNS TABLE ("time" timestamptz, cooling_eff float8, heating_eff float8, cooling_eff_trend float8, heating_eff_trend float8,
                      cooling_kwh float8, heating_kwh float8, aircon_kwh_trend float8,
                      self_sufficiency float8, solar_used float8, self_sufficiency_trend float8, solar_used_trend float8,
                      cooling_delta float8, heating_delta float8, cooling_delta_trend float8, heating_delta_trend float8)
       LANGUAGE sql STABLE AS $$
         WITH b AS (
           SELECT time_bucket(INTERVAL '1 day', a.bucket, p_tz) AS day, a.cooling_fraction AS cf, a.heating_fraction AS hf,
                  a.cooling_delta AS cd, a.heating_delta AS hd, a.inside, s.load_w, s.pv_w, s.import_w, s.export_w, w.temp AS outside
             FROM aircon_5m a
             LEFT JOIN solar_5m s ON s.bucket = a.bucket
             LEFT JOIN weather_1h w ON w.bucket = time_bucket(INTERVAL '1 hour', a.bucket)
            WHERE a.bucket >= p_from - INTERVAL '8 days' AND a.bucket < p_to),
         -- The home without the aircon: its average use while the aircon was off that day (with at
         -- least an hour off), else the average of the previous 7 days' figures, else unknown.
         own AS (SELECT day, CASE WHEN count(*) FILTER (WHERE cf + hf = 0) >= 12 THEN avg(load_w) FILTER (WHERE cf + hf = 0) END AS w
                   FROM b GROUP BY day),
         base AS (SELECT day, coalesce(w, avg(w) OVER (ORDER BY day RANGE BETWEEN INTERVAL '7 days' PRECEDING AND INTERVAL '1 day' PRECEDING)) AS baseline_w
                    FROM own),
         d AS (
           SELECT b.day,
                  sum(cf) / 12 AS cool_h, sum(hf) / 12 AS heat_h,
                  sum(cf * (outside - inside)) / 12 AS cool_lift,
                  sum(hf * (inside - outside)) / 12 AS heat_lift,
                  sum(CASE WHEN outside IS NOT NULL AND base.baseline_w IS NOT NULL THEN cf * greatest(load_w - base.baseline_w, 0) END) / 12000 AS cool_kwh_w,
                  sum(CASE WHEN outside IS NOT NULL AND base.baseline_w IS NOT NULL THEN hf * greatest(load_w - base.baseline_w, 0) END) / 12000 AS heat_kwh_w,
                  sum(CASE WHEN base.baseline_w IS NOT NULL THEN cf * greatest(load_w - base.baseline_w, 0) END) / 12000 AS cool_kwh,
                  sum(CASE WHEN base.baseline_w IS NOT NULL THEN hf * greatest(load_w - base.baseline_w, 0) END) / 12000 AS heat_kwh,
                  avg(cd) AS cd, avg(hd) AS hd,
                  100 * (1 - sum(import_w) / nullif(sum(load_w), 0)) AS ss,
                  100 * (1 - sum(export_w) / nullif(sum(pv_w), 0)) AS su
             FROM b JOIN base USING (day) GROUP BY b.day),
         e AS (
           SELECT day, cool_kwh, heat_kwh, cd, hd, ss, su,
                  CASE WHEN cool_h >= 0.5 AND cool_kwh_w >= 0.5 THEN cool_lift / cool_kwh_w END AS ce,
                  CASE WHEN heat_h >= 0.5 AND heat_kwh_w >= 0.5 THEN heat_lift / heat_kwh_w END AS he
             FROM d)
         -- Trends over the 7 days up to each day (including the week before the range), then the range.
         SELECT * FROM (
           SELECT day, ce, he,
                  avg(ce) OVER w AS ce_t, avg(he) OVER w AS he_t,
                  cool_kwh, heat_kwh, avg(cool_kwh + heat_kwh) OVER w AS kwh_t,
                  ss, su, avg(ss) OVER w AS ss_t, avg(su) OVER w AS su_t,
                  cd, hd, avg(cd) OVER w AS cd_t, avg(hd) OVER w AS hd_t
             FROM e
           WINDOW w AS (ORDER BY day RANGE BETWEEN INTERVAL '6 days' PRECEDING AND CURRENT ROW)
         ) t WHERE t.day >= time_bucket(INTERVAL '1 day', p_from, p_tz)
         ORDER BY 1
       $$"#,
];

/// Schema version 5: a database that got an early version 4 (before the control zone was added)
/// has aircon_5m without ctrl_zone. Rebuild it (it's a summary: recalculated from the readings),
/// then version 4's setup runs again (every statement in it is safe to repeat).
const TIMESCALE_SQL_V5: &str = r#"
DO $$ BEGIN
  IF EXISTS (SELECT 1 FROM timescaledb_information.continuous_aggregates WHERE view_name = 'aircon_5m')
     AND NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 'aircon_5m' AND column_name = 'ctrl_zone') THEN
    DROP MATERIALIZED VIEW aircon_5m;
  END IF;
END $$;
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
                if version < 3 {
                    for sql in TIMESCALE_SQL_V3 {
                        client.batch_execute(sql).map_err(fail)?;
                    }
                }
                if version < 5 {
                    // Versions 4 and 5 together: repair an early aircon_5m, then version 4's setup.
                    client.batch_execute(TIMESCALE_SQL_V5).map_err(fail)?;
                    for sql in TIMESCALE_SQL_V4 {
                        client.batch_execute(sql).map_err(fail)?;
                    }
                }
            }
            Err(e) => note = format!(" (TimescaleDB isn't available: {}; using plain tables without compression)", short(&e)),
        }
        client.execute("INSERT INTO izone_schema (version) VALUES ($1)", &[&SCHEMA_VERSION]).map_err(fail)?;
    }
    client.batch_execute(GRANTS_SQL).map_err(fail)?;
    // The local time zone, for the dashboards' "per day" figures. Only a name the database knows.
    client
        .execute(
            "INSERT INTO izone_info (key, value) SELECT 'timezone', name FROM pg_timezone_names WHERE name = $1 LIMIT 1
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            &[&local_timezone()],
        )
        .map_err(fail)?;
    Ok(note)
}

/// This computer's time zone name (e.g. "Australia/Sydney"): TZ, else where /etc/localtime
/// points, else "UTC".
fn local_timezone() -> String {
    let from_env = std::env::var("TZ").ok().map(|v| v.trim().trim_start_matches(':').to_string()).filter(|v| !v.is_empty());
    let from_link = || {
        let target = fs::read_link("/etc/localtime").ok()?;
        let s = target.to_string_lossy();
        s.split_once("zoneinfo/").map(|(_, name)| name.to_string())
    };
    from_env.or_else(from_link).unwrap_or_else(|| "UTC".into())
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

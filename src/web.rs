// izone/src/web.rs
//
// `izone web`: a small local web server with a JSON API and a single-page UI.
// All device access goes through one mutex so requests reach the controller one at a time.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::net::IpAddr;
use std::process::exit;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use colored::Colorize;
use reqwest::blocking::Client;
use serde_json::{json, Map, Value};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::api::{build_client, make_query_request, try_command_request};
use crate::automation;
use crate::constants;
use crate::metrics::{self, Table};
use crate::metrics_row;
use crate::solar;
use crate::weather;
use crate::web_auth;

const UI_HTML: &str = include_str!("web_ui.html");
const MAX_BODY: u64 = 64 * 1024;
const MAX_SCHEDULES: u8 = 9;
const MAX_ZONES: u8 = 14;
const SLEEP_TIMER_MINUTES: [u64; 8] = [0, 30, 60, 120, 240, 360, 480, 720];
/// Fields never sent to the browser (controller config password and lock code).
const HIDDEN_SYSTEM_FIELDS: [&str; 2] = ["Pass", "LockCode"];

struct Ctx {
    client: Client,
    device: Mutex<()>,
    auth: Mutex<Auth>,
    warnings: Mutex<WarningSamples>,
    weather: Mutex<Option<(Instant, weather::Location, Value)>>,
    weather_fetch: Mutex<()>, // one Open-Meteo request at a time
    solar: Mutex<Option<(Instant, String, Value)>>, // (when, inverter address, reading payload)
    solar_fetch: Mutex<()>,                         // one inverter request at a time
    solar_client: Client,
    solar_scan: Mutex<SolarScan>, // looking for the inverter on the network
    solar_scanning: Mutex<()>,    // one search at a time
    last_activity: Mutex<Instant>,
    history: Mutex<crate::history::History>, // the last 30 minutes, for trends
    started: Instant,
    port: u16,
    loopback: bool,
}

// ----------------------------------------------------------------------------
// Warnings: some controllers flicker `Warnings` (e.g. "filter" <-> "none" every few seconds)
// while the wall controller shows nothing. Only report a warning that holds steady.
// ----------------------------------------------------------------------------

const WARN_WINDOW: Duration = Duration::from_secs(30);
const WARN_MIN_SAMPLES: usize = 5;
const WARN_SAMPLE_EVERY: Duration = Duration::from_secs(5);
const WARN_ACTIVE_FOR: Duration = Duration::from_secs(120); // sample only while the UI is in use

#[derive(Default)]
struct WarningSamples {
    samples: Vec<(Instant, String)>,
}

impl WarningSamples {
    fn record(&mut self, warning: &str) {
        self.record_at(Instant::now(), warning)
    }

    fn record_at(&mut self, now: Instant, warning: &str) {
        self.samples.retain(|(t, _)| now.duration_since(*t) <= WARN_WINDOW * 2);
        self.samples.push((now, warning.to_string()));
    }

    /// The warning if every sample over the last WARN_WINDOW agrees on it, else "none".
    fn steady(&self) -> String {
        self.steady_at(Instant::now())
    }

    fn steady_at(&self, now: Instant) -> String {
        let recent: Vec<&(Instant, String)> = self.samples.iter().filter(|(t, _)| now.duration_since(*t) <= WARN_WINDOW).collect();
        let covers_window = recent.first().map_or(false, |(t, _)| now.duration_since(*t) >= WARN_WINDOW - WARN_SAMPLE_EVERY);
        match recent.first() {
            Some((_, w)) if w != "none" && covers_window && recent.len() >= WARN_MIN_SAMPLES && recent.iter().all(|(_, x)| x == w) => w.clone(),
            _ => "none".to_string(),
        }
    }
}

// ----------------------------------------------------------------------------
// Settings password
//
// Only the Settings tab (and the configuration it holds) is protected. There are no sessions
// or cookies: the browser keeps the password in memory while Settings is open and sends it
// with each Settings request, where it's checked every time. Leaving Settings forgets it.
// ----------------------------------------------------------------------------

const MAX_FAILURES: u32 = 5; // per client address
const GLOBAL_MAX_FAILURES: usize = 20; // across all addresses, within LOCKOUT
const LOCKOUT: Duration = Duration::from_secs(15 * 60);
/// Request header carrying the Settings password (percent-encoded, so any character works).
const PASSWORD_HEADER: &str = "X-Izone-Password";

#[derive(Default)]
struct Failures {
    count: u32,
    locked_until: Option<Instant>,
}

/// The stored password hash, if one has been set.
enum Credential {
    Unset, // first run (or after reset-password): opening Settings asks for a new password
    Custom(String),
    Broken(String), // stored file exists but can't be read
}

struct Auth {
    credential: Credential,
    stamp: Option<SystemTime>,
    failures: HashMap<IpAddr, Failures>,
    recent_failures: Vec<Instant>,
}

/// A rejected Settings request: (HTTP status, message, what the page should ask for).
type Denied = (u16, String, Option<&'static str>);

impl Auth {
    fn load() -> Auth {
        let mut a = Auth { credential: Credential::Unset, stamp: None, failures: HashMap::new(), recent_failures: Vec::new() };
        a.reload();
        a
    }

    fn reload(&mut self) {
        self.stamp = web_auth::credential_stamp();
        self.credential = match web_auth::load_password_hash() {
            Ok(Some(h)) => Credential::Custom(h),
            Ok(None) => Credential::Unset,
            Err(e) => Credential::Broken(e),
        };
    }

    /// Pick up changes made outside this process (e.g. `izone web reset-password`).
    fn refresh(&mut self) {
        if web_auth::credential_stamp() != self.stamp {
            self.reload();
        }
    }

    fn is_unset(&self) -> bool {
        matches!(self.credential, Credential::Unset)
    }

    /// Seconds until this address (or everyone) may try again, if locked out.
    fn locked_for(&mut self, ip: IpAddr) -> Option<u64> {
        let now = Instant::now();
        self.recent_failures.retain(|t| now.duration_since(*t) < LOCKOUT);
        let mut wait = None;
        if self.recent_failures.len() >= GLOBAL_MAX_FAILURES {
            let oldest = self.recent_failures[0];
            wait = Some((oldest + LOCKOUT).saturating_duration_since(now).as_secs() + 1);
        }
        if let Some(f) = self.failures.get_mut(&ip) {
            match f.locked_until {
                Some(until) if until > now => {
                    let w = until.duration_since(now).as_secs() + 1;
                    wait = Some(wait.map_or(w, |x: u64| x.max(w)));
                }
                Some(_) => *f = Failures::default(), // lock expired: start over
                None => {}
            }
        }
        wait
    }

    /// Record a failed attempt; returns attempts left before lockout (0 = now locked).
    fn record_failure(&mut self, ip: IpAddr) -> u32 {
        let now = Instant::now();
        self.recent_failures.push(now);
        if self.failures.len() > 10_000 {
            self.failures.retain(|_, f| f.locked_until.map_or(false, |u| u > now));
        }
        let f = self.failures.entry(ip).or_default();
        f.count += 1;
        if f.count >= MAX_FAILURES {
            f.locked_until = Some(now + LOCKOUT);
            0
        } else {
            MAX_FAILURES - f.count
        }
    }
}

/// Check the Settings password sent with a request. The (slow, deliberately) hash check runs
/// without holding the lock, so other requests aren't kept waiting.
fn check_password(ctx: &Ctx, ip: IpAddr, password: Option<&str>) -> Result<(), Denied> {
    let hash = {
        let mut auth = ctx.auth.lock().unwrap_or_else(|p| p.into_inner());
        auth.refresh();
        let hash = match &auth.credential {
            Credential::Unset => return Err((401, "Choose a password for Settings first.".into(), Some("setup"))),
            Credential::Broken(e) => return Err((500, e.clone(), None)),
            Credential::Custom(h) => h.clone(),
        };
        if let Some(wait) = auth.locked_for(ip) {
            println!("{} Settings password from {} refused (locked out)", "✗".red(), ip);
            return Err((429, lockout_message(wait), Some("login")));
        }
        hash
    };
    let Some(password) = password.filter(|p| !p.is_empty()) else {
        return Err((401, "Enter the Settings password.".into(), Some("login")));
    };
    if web_auth::verify_password(password, &hash) {
        ctx.auth.lock().unwrap_or_else(|p| p.into_inner()).failures.remove(&ip);
        return Ok(());
    }
    let left = ctx.auth.lock().unwrap_or_else(|p| p.into_inner()).record_failure(ip);
    println!("{} wrong Settings password from {} ({} attempt(s) left)", "✗".red(), ip, left);
    if left == 0 {
        Err((429, lockout_message(LOCKOUT.as_secs()), Some("login")))
    } else {
        Err((401, format!("Wrong password. {} attempt{} left before a 15-minute lockout.", left, if left == 1 { "" } else { "s" }), Some("login")))
    }
}

/// The password from the request header (percent-decoded). None if missing or malformed.
fn header_password(req: &Request) -> Option<String> {
    percent_decode(&header(req, PASSWORD_HEADER)?)
}

/// Decode %XX escapes (as made by encodeURIComponent). None if malformed or not UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Requests that need the Settings password: the Settings tab and the configuration in it.
fn is_protected(method: &Method, path: &str) -> bool {
    matches!(
        (method, path),
        (Method::Get, "/api/settings")
            | (Method::Post, "/api/settings")
            | (Method::Post, "/api/weather/search")
            | (Method::Post, "/api/weather/location")
            | (Method::Post, "/api/solar/config")
            | (Method::Post, "/api/solar/discover")
    )
}

type ApiResult = Result<Value, (u16, String)>;

fn bad(msg: impl Into<String>) -> (u16, String) {
    (400, msg.into())
}
fn device_err(msg: impl Into<String>) -> (u16, String) {
    (502, msg.into())
}

pub fn run(host: &str, port: u16) {
    let auth = Auth::load();
    let metrics_note = match constants::metrics_url_setting() {
        None => "off (set IZONE_METRICS_URL to record)".to_string(),
        Some(url) => match metrics::start(&url) {
            Ok(target) => format!("recording to {}", target),
            Err(e) => format!("{}", format!("off: {}", e).red()),
        },
    };
    let addr = format!("{}:{}", host, port);
    let server = match Server::http(&addr) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("{}", format!("Error: could not start the web server on {}: {}", addr, e).red());
            eprintln!("Try another port, e.g. izone web --port 8081");
            exit(1);
        }
    };
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    let shown_host = if host == "127.0.0.1" { "localhost" } else { host };
    println!("iZone web UI running at {}", format!("http://{}:{}/", shown_host, port).green().bold());
    match constants::controller() {
        Ok(url) => println!("Controller: {}", url),
        Err(e) => println!("{}", format!("Controller: not found. {}", e).red()),
    }
    match &auth.credential {
        Credential::Unset => println!("Settings password: {} (you'll choose one the first time you open Settings)", "not set yet".yellow()),
        Credential::Custom(_) => println!("Settings password: set, stored in {}", web_auth::storage_description()),
        Credential::Broken(e) => println!("{}", format!("Warning: {}", e).red()),
    }
    if auth.is_unset() && !loopback {
        println!(
            "{}",
            "Warning: no Settings password is set and this address is reachable from your network. Whoever opens Settings first chooses it: open Settings now."
                .yellow()
                .bold()
        );
    }
    if !loopback {
        println!(
            "{}",
            "Note: listening on a non-local address. Traffic is plain HTTP: use a VPN, or an HTTPS reverse proxy before exposing it to the internet."
                .yellow()
        );
    }
    println!("Metrics: {}", metrics_note);
    println!(
        "Automation: {}",
        match (automation::enabled(), automation::ACTING) {
            (true, true) => "on".to_string(),
            (true, false) => "on (not acting yet: the rules engine comes in a later release)".to_string(),
            (false, _) => "off".to_string(),
        }
    );
    println!("Press Ctrl+C to stop.");

    let ctx = Arc::new(Ctx {
        client: build_client(),
        device: Mutex::new(()),
        auth: Mutex::new(auth),
        warnings: Mutex::new(WarningSamples::default()),
        weather: Mutex::new(None),
        weather_fetch: Mutex::new(()),
        solar: Mutex::new(None),
        solar_fetch: Mutex::new(()),
        solar_client: solar::client(),
        history: Mutex::new(crate::history::History::default()),
        started: Instant::now(),
        solar_scan: Mutex::new(SolarScan::default()),
        solar_scanning: Mutex::new(()),
        last_activity: Mutex::new(Instant::now() - WARN_ACTIVE_FOR),
        port,
        loopback,
    });
    // No inverter set: look for one on the controller's network, and use it if exactly one answers.
    if matches!(solar::address(), Ok(None)) && solar::locked_by().is_none() {
        let ctx = Arc::clone(&ctx);
        thread::spawn(move || {
            if let Ok(found) = scan_for_inverters(&ctx) {
                if let [ip] = found.as_slice() {
                    match solar::connect(&ctx.solar_client, &ip.to_string()) {
                        Ok(_) => println!("{} found a Fronius inverter at {} and saved it", "✓".green(), ip),
                        Err(e) => eprintln!("{} found a Fronius inverter at {} but couldn't use it: {}", "✗".red(), ip, e),
                    }
                } else if found.len() > 1 {
                    println!("Found {} Fronius inverters; choose one in Settings", found.len());
                }
            }
        });
    }
    // With metrics on, fill the 30-minute history from the database, so trends show at once after
    // a restart instead of after ~5 minutes of new readings. In the background: never delays
    // startup, and a database that's down just means the history starts empty.
    if let Some(url) = constants::metrics_url_setting().filter(|_| metrics::enabled()) {
        let ctx = Arc::clone(&ctx);
        thread::spawn(move || match metrics::recent(&url, crate::history::KEEP_SECONDS) {
            Ok(r) => {
                let n = r.len();
                load_history(&ctx, r);
                if n > 0 {
                    println!("{} trends: loaded {} readings from the last 30 minutes", "✓".green(), n);
                }
            }
            Err(e) => eprintln!("{} trends: {} (they'll start from new readings)", "✗".red(), e),
        });
    }
    // Background collector: keeps readings coming (metrics and the 30-minute history) with no
    // page open. It shares the caches and one-at-a-time locks the pages use.
    {
        let ctx = Arc::clone(&ctx);
        thread::spawn(move || collector(&ctx));
    }
    // Background warning sampler: only while someone is using the UI.
    {
        let ctx = Arc::clone(&ctx);
        thread::spawn(move || loop {
            thread::sleep(WARN_SAMPLE_EVERY);
            let active = ctx.last_activity.lock().map(|t| t.elapsed() < WARN_ACTIVE_FOR).unwrap_or(false);
            if active {
                let _guard = ctx.device.lock().unwrap_or_else(|p| p.into_inner());
                let _ = system(&ctx);
            }
        });
    }
    let mut workers = Vec::new();
    for _ in 0..4 {
        let server = Arc::clone(&server);
        let ctx = Arc::clone(&ctx);
        workers.push(thread::spawn(move || loop {
            match server.recv() {
                Ok(req) => handle(&ctx, req),
                Err(e) => eprintln!("web: failed to receive request: {}", e),
            }
        }));
    }
    for w in workers {
        let _ = w.join();
    }
}

fn header(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn hdr(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid header")
}

// ----------------------------------------------------------------------------
// Metrics for each request: every response is recorded here, in one place. Each worker thread
// handles one request at a time, so the request being answered is kept per thread.
// ----------------------------------------------------------------------------

struct Current {
    method: String,
    path: String,
    body: Value,
    started: Instant,
}

thread_local! {
    static CURRENT: std::cell::RefCell<Option<Current>> = const { std::cell::RefCell::new(None) };
}

fn begin_request(method: &Method, path: &str) {
    CURRENT.with(|c| *c.borrow_mut() = Some(Current { method: method.to_string(), path: path.to_string(), body: Value::Null, started: Instant::now() }));
}

fn note_request_body(body: &Value) {
    CURRENT.with(|c| {
        if let Some(cur) = c.borrow_mut().as_mut() {
            cur.body = body.clone();
        }
    });
}

/// Record the response: the request itself, plus a command for changes (never the password
/// endpoints) and an error for controller failures.
fn note_response(status: u16, body: Option<&Value>) {
    let Some(c) = CURRENT.with(|c| c.borrow_mut().take()) else { return };
    if !metrics::enabled() {
        return;
    }
    let ms = c.started.elapsed().as_secs_f64() * 1000.0;
    let path: String = c.path.chars().take(120).collect();
    metrics::record(Table::HttpRequests, metrics_row! {"method" => c.method, "path" => path, "status" => status, "duration_ms" => ms});
    let error = body.and_then(|b| b.get("error")).and_then(Value::as_str);
    if c.method == "POST" && path.starts_with("/api/") && !path.starts_with("/api/auth/") && path != "/api/weather/search" {
        metrics::record(
            Table::Commands,
            metrics_row! {"source" => "web", "path" => path, "request" => c.body, "ok" => (200..300).contains(&status),
                          "status" => status, "duration_ms" => ms, "error" => error},
        );
    }
    if status == 502 {
        let message = error.unwrap_or("controller error").lines().next().unwrap_or("");
        metrics::record(Table::Errors, metrics_row! {"source" => "controller", "message" => message});
    }
}

fn respond_json(req: Request, status: u16, body: Value) {
    note_response(status, Some(&body));
    let resp = Response::from_string(body.to_string())
        .with_status_code(status)
        .with_header(hdr("Content-Type", "application/json; charset=utf-8"))
        .with_header(hdr("Cache-Control", "no-store"))
        .with_header(hdr("X-Content-Type-Options", "nosniff"));
    let _ = req.respond(resp);
}

fn respond_html(req: Request) {
    note_response(200, None);
    let resp = Response::from_string(UI_HTML)
        .with_header(hdr("Content-Type", "text/html; charset=utf-8"))
        .with_header(hdr("Cache-Control", "no-store"))
        .with_header(hdr("X-Content-Type-Options", "nosniff"))
        .with_header(hdr("X-Frame-Options", "DENY"))
        .with_header(hdr("Referrer-Policy", "no-referrer"))
        .with_header(hdr(
            "Content-Security-Policy",
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ));
    let _ = req.respond(resp);
}

/// Reject requests whose Host header isn't ours (protects against DNS rebinding).
fn host_allowed(ctx: &Ctx, req: &Request) -> bool {
    if !ctx.loopback {
        return true;
    }
    let Some(host) = header(req, "Host") else { return false };
    let host = host.to_lowercase();
    let allowed = ["localhost", "127.0.0.1", "[::1]"];
    allowed.iter().any(|h| host == *h || host == format!("{}:{}", h, ctx.port))
}

fn handle(ctx: &Ctx, mut req: Request) {
    begin_request(req.method(), req.url().split('?').next().unwrap_or("/"));
    if !host_allowed(ctx, &req) {
        return respond_json(req, 403, json!({"ok": false, "error": "Forbidden host"}));
    }
    let method = req.method().clone();
    let path = req.url().split('?').next().unwrap_or("/").to_string();

    if method == Method::Get && (path == "/" || path == "/index.html") {
        return respond_html(req);
    }
    if !path.starts_with("/api/") {
        return respond_json(req, 404, json!({"ok": false, "error": "Not found"}));
    }

    let mut body = Value::Null;
    if method == Method::Post {
        // A custom header can't be sent cross-site without a CORS preflight (which we never allow),
        // so this blocks other websites from sending commands through the user's browser.
        if header(&req, "X-Izone-Web").as_deref() != Some("1") {
            return respond_json(req, 403, json!({"ok": false, "error": "Missing X-Izone-Web header"}));
        }
        let mut text = String::new();
        if req.as_reader().take(MAX_BODY).read_to_string(&mut text).is_err() {
            return respond_json(req, 400, json!({"ok": false, "error": "Could not read request body"}));
        }
        if !text.trim().is_empty() {
            body = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => return respond_json(req, 400, json!({"ok": false, "error": format!("Invalid JSON: {}", e)})),
            };
        }
        note_request_body(&body);
    }

    // ---- Settings password (everything else is open) ----
    let ip = client_ip(&req);
    let password = header_password(&req);
    match (&method, path.as_str()) {
        (Method::Get, "/api/auth/status") => return auth_status(ctx, req),
        (Method::Post, "/api/auth/setup") => return auth_setup(ctx, req, ip, &body),
        (Method::Post, "/api/auth/check") => {
            return match check_password(ctx, ip, password.as_deref()) {
                Ok(()) => respond_json(req, 200, json!({"ok": true, "data": null})),
                Err(d) => deny(req, d),
            };
        }
        (Method::Post, "/api/auth/password") => return auth_change(ctx, req, ip, password.as_deref(), &body),
        _ => {}
    }
    if is_protected(&method, &path) {
        if let Err(d) = check_password(ctx, ip, password.as_deref()) {
            return deny(req, d);
        }
    }
    *ctx.last_activity.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();

    // Weather doesn't touch the controller, so it doesn't wait for (or hold) the device lock.
    match (&method, path.as_str()) {
        (Method::Get, "/api/weather") => return respond_json(req, 200, json!({"ok": true, "data": get_weather(ctx)})),
        (Method::Post, "/api/weather/search") => {
            let q = body.get("q").and_then(Value::as_str).unwrap_or("");
            return match weather::search(&ctx.client, q) {
                Ok(c) => respond_json(req, 200, json!({"ok": true, "data": c})),
                Err(e) => respond_json(req, 400, json!({"ok": false, "error": sentence(&e)})),
            };
        }
        (Method::Get, "/api/solar") => return respond_json(req, 200, json!({"ok": true, "data": get_solar(ctx)})),
        (Method::Get, "/api/automation") => return respond_json(req, 200, json!({"ok": true, "data": automation_state()})),
        (Method::Get, "/api/history") => return respond_json(req, 200, json!({"ok": true, "data": get_history(ctx)})),
        (Method::Get, "/api/dashboard") => {
            let port = std::env::var("IZONE_GRAFANA_PORT").ok().and_then(|p| p.trim().parse().ok()).unwrap_or(GRAFANA_PORT);
            return respond_json(req, 200, json!({"ok": true, "data": dashboard_link(constants::grafana_url_setting(), metrics::enabled(), port)}));
        }
        (Method::Post, "/api/automation") => {
            let Some(on) = body.get("enabled").and_then(Value::as_bool) else {
                return respond_json(req, 400, json!({"ok": false, "error": "enabled (true or false) is required"}));
            };
            return match automation::set(on) {
                Ok(()) => {
                    metrics::record(Table::AutomationChanges, metrics_row! {"enabled" => on, "source" => "web"});
                    println!("{} automation turned {}", "✓".green(), if on { "on" } else { "off" });
                    respond_json(req, 200, json!({"ok": true, "data": automation_state()}))
                }
                Err(e) => respond_json(req, 500, json!({"ok": false, "error": format!("Could not save the automation switch: {}", e)})),
            };
        }
        (Method::Post, "/api/solar/discover") => {
            return match scan_for_inverters(ctx) {
                Ok(found) => respond_json(req, 200, json!({"ok": true, "data": {"found": found.iter().map(|ip| ip.to_string()).collect::<Vec<_>>()}})),
                Err(e) => respond_json(req, 409, json!({"ok": false, "error": sentence(&e)})),
            };
        }
        (Method::Post, "/api/solar/config") => {
            return match post_solar_config(ctx, &body) {
                Ok(data) => {
                    println!("{} {} solar inverter address changed", "✓".green(), path);
                    respond_json(req, 200, json!({"ok": true, "data": data}))
                }
                Err((status, e)) => respond_json(req, status, json!({"ok": false, "error": e})),
            };
        }
        (Method::Post, "/api/weather/location") => {
            return match post_weather_location(ctx, &body) {
                Ok(data) => {
                    println!("{} {} weather location changed", "✓".green(), path);
                    respond_json(req, 200, json!({"ok": true, "data": data}))
                }
                Err((status, e)) => respond_json(req, status, json!({"ok": false, "error": e})),
            };
        }
        _ => {}
    }

    let segments: Vec<&str> = path.trim_start_matches("/api/").trim_end_matches('/').split('/').collect();
    let result: ApiResult = {
        // One request at a time to the controller.
        let _guard = ctx.device.lock().unwrap_or_else(|p| p.into_inner());
        match (&method, segments.as_slice()) {
            (Method::Get, ["system"]) => get_system(ctx),
            (Method::Get, ["zones"]) => get_zones(ctx),
            (Method::Get, ["schedules"]) => get_schedules(ctx),
            (Method::Get, ["settings"]) => get_settings(ctx),
            (Method::Post, ["system"]) => post_system(ctx, &body),
            (Method::Post, ["zones", i]) => parse_index(i, MAX_ZONES).and_then(|i| post_zone(ctx, i, &body)),
            (Method::Post, ["schedules", i]) => parse_index(i, MAX_SCHEDULES).and_then(|i| post_schedule(ctx, i, &body)),
            (Method::Post, ["schedules", i, "clear"]) => parse_index(i, MAX_SCHEDULES).and_then(|i| clear_schedule(ctx, i)),
            (Method::Post, ["settings"]) => post_setting(ctx, &body),
            // "Mark as cleaned" on the Climate tab: an everyday action, so no password.
            (Method::Post, ["filter-cleaned"]) => post_setting(ctx, &json!({"key": "ResetWarning", "value": "filter"})),
            _ => Err((404, "Not found".to_string())),
        }
    };

    if method == Method::Post {
        match &result {
            Ok(_) => println!("{} {} {}", "✓".green(), path, body),
            Err((_, e)) => println!("{} {} {} -> {}", "✗".red(), path, body, e.lines().next().unwrap_or("")),
        }
    }
    match result {
        Ok(data) => respond_json(req, 200, json!({"ok": true, "data": data})),
        Err((status, error)) => respond_json(req, status, json!({"ok": false, "error": error})),
    }
}

// ----------------------------------------------------------------------------
// Settings password endpoints
// ----------------------------------------------------------------------------

/// Client address. X-Forwarded-For is only trusted from a reverse proxy on this machine.
fn client_ip(req: &Request) -> IpAddr {
    let peer = req.remote_addr().map(|a| a.ip()).unwrap_or(IpAddr::from([0, 0, 0, 0]));
    if peer.is_loopback() {
        if let Some(fwd) = header(req, "X-Forwarded-For") {
            if let Some(ip) = fwd.split(',').next().and_then(|s| s.trim().parse().ok()) {
                return ip;
            }
        }
    }
    peer
}

fn password_field<'a>(b: &'a Value, key: &str) -> Option<&'a str> {
    b.get(key).and_then(Value::as_str).filter(|s| s.len() <= 1024)
}

fn lockout_message(secs: u64) -> String {
    let mins = (secs + 59) / 60;
    format!("Too many wrong passwords. Try again in {} minute{}.", mins, if mins == 1 { "" } else { "s" })
}

fn deny(req: Request, (status, error, ask): Denied) {
    respond_json(req, status, json!({"ok": false, "error": error, "auth": ask}))
}

/// {setup_required}: whether opening Settings should ask for a new password.
fn auth_status(ctx: &Ctx, req: Request) {
    let mut auth = ctx.auth.lock().unwrap_or_else(|p| p.into_inner());
    auth.refresh();
    let setup_required = auth.is_unset();
    drop(auth);
    respond_json(req, 200, json!({"ok": true, "data": {"setup_required": setup_required}}))
}

/// First run: choose the Settings password. Only allowed while none is stored.
fn auth_setup(ctx: &Ctx, req: Request, ip: IpAddr, body: &Value) {
    let Some(new) = password_field(body, "new") else {
        return respond_json(req, 400, json!({"ok": false, "error": "New password is required"}));
    };
    if let Err(e) = web_auth::check_new_password(new) {
        return respond_json(req, 400, json!({"ok": false, "error": e}));
    }
    // Hold the lock from the check to the save, so two first visitors can't both set it.
    let mut auth = ctx.auth.lock().unwrap_or_else(|p| p.into_inner());
    auth.refresh();
    if !auth.is_unset() {
        drop(auth);
        println!("{} Settings password setup from {} refused (already set)", "✗".red(), ip);
        return respond_json(req, 409, json!({"ok": false, "error": "A password has already been set. Enter it to open Settings.", "auth": "login"}));
    }
    let saved = web_auth::hash_password(new).and_then(|h| web_auth::save_password_hash(&h));
    if let Err(e) = saved {
        drop(auth);
        eprintln!("{} could not save the Settings password: {}", "✗".red(), e);
        return respond_json(req, 500, json!({"ok": false, "error": format!("Could not save the password: {}", e)}));
    }
    auth.reload();
    drop(auth);
    println!("{} Settings password set from {}", "✓".green(), ip);
    respond_json(req, 200, json!({"ok": true, "data": null}))
}

/// Change the Settings password: the current one in the header, {new} in the body.
fn auth_change(ctx: &Ctx, req: Request, ip: IpAddr, current: Option<&str>, body: &Value) {
    let Some(new) = password_field(body, "new") else {
        return respond_json(req, 400, json!({"ok": false, "error": "New password is required"}));
    };
    if let Err(d) = check_password(ctx, ip, current) {
        return deny(req, d);
    }
    if Some(new) == current {
        return respond_json(req, 400, json!({"ok": false, "error": "The new password must be different"}));
    }
    if let Err(e) = web_auth::check_new_password(new) {
        return respond_json(req, 400, json!({"ok": false, "error": e}));
    }
    let mut auth = ctx.auth.lock().unwrap_or_else(|p| p.into_inner());
    if let Err(e) = web_auth::hash_password(new).and_then(|h| web_auth::save_password_hash(&h)) {
        drop(auth);
        eprintln!("{} could not save the new Settings password: {}", "✗".red(), e);
        return respond_json(req, 500, json!({"ok": false, "error": format!("Could not save the new password: {}", e)}));
    }
    auth.reload();
    drop(auth);
    println!("{} Settings password changed from {}", "✓".green(), ip);
    respond_json(req, 200, json!({"ok": true, "data": null}))
}

fn parse_index(s: &str, max: u8) -> Result<u8, (u16, String)> {
    match s.parse::<u8>() {
        Ok(i) if i < max => Ok(i),
        _ => Err(bad(format!("Index must be 0-{}", max - 1))),
    }
}

// ----------------------------------------------------------------------------
// Device access
// ----------------------------------------------------------------------------

fn query(ctx: &Ctx, kind: u8, no: u8, key: &str) -> Result<Value, (u16, String)> {
    let v = make_query_request(&ctx.client, json!({"iZoneV2Request": {"Type": kind, "No": no, "No1": 0}}))
        .map_err(device_err)?;
    v.get(key).cloned().ok_or_else(|| device_err(format!("Unexpected controller response (no {})", key)))
}

/// Send commands in order; stop at the first failure and say what was already applied.
fn send_all(ctx: &Ctx, commands: &[Value]) -> Result<(), (u16, String)> {
    for (n, cmd) in commands.iter().enumerate() {
        if let Err(e) = try_command_request(&ctx.client, cmd.clone()) {
            let note = if n > 0 { format!(" ({} earlier change(s) were applied)", n) } else { String::new() };
            return Err(device_err(format!("{}{}", e, note)));
        }
    }
    Ok(())
}

fn system(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let mut sys = query(ctx, 1, 0, "SystemV2")?;
    let raw_warning = sys.get("Warnings").and_then(Value::as_str).unwrap_or("none").to_string();
    let steady = {
        let mut w = ctx.warnings.lock().unwrap_or_else(|p| p.into_inner());
        w.record(&raw_warning);
        w.steady()
    };
    if let Some(obj) = sys.as_object_mut() {
        for f in HIDDEN_SYSTEM_FIELDS {
            obj.remove(f);
        }
        // What the UI shows: only a warning that held steady over the sampling window.
        obj.insert("WarningSteady".to_string(), json!(steady));
    }
    Ok(sys)
}

fn num(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn zone_count(sys: &Value) -> u8 {
    (num(sys, "NoOfZones").clamp(0, MAX_ZONES as i64)) as u8
}

// ----------------------------------------------------------------------------
// Weather (Open-Meteo; see weather.rs)
// ----------------------------------------------------------------------------

const WEATHER_TTL: Duration = Duration::from_secs(10 * 60);
const WEATHER_RETRY: Duration = Duration::from_secs(60); // after an error (or while stale)
const WEATHER_STALE_MAX: u64 = 3 * 3600; // keep showing the last forecast this long when offline

fn unix_now() -> u64 {
    SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Always "succeeds": problems are reported in the payload so the card can explain them.
/// {weather, fetched_at, stale, error, needs_location, loading, locked_by, off}
/// stale = the weather service can't be reached, so this is the last forecast (from fetched_at).
///
/// Never makes a request while holding a lock other requests need, and only one request to
/// the weather service at a time: a slow or unreachable service must not tie up the web
/// server's few worker threads (or the AC controls).
fn get_weather(ctx: &Ctx) -> Value {
    let locked_by = weather::location_locked_by();
    let problem = |e: weather::WeatherError| {
        if !e.needs_location && !weather::turned_off() {
            eprintln!("{} weather: {}", "✗".red(), e.message);
        }
        json!({"weather": null, "fetched_at": null, "stale": false, "error": sentence(&e.message), "needs_location": e.needs_location,
               "loading": false, "locked_by": locked_by, "off": weather::turned_off()})
    };
    let loading = || {
        json!({"weather": null, "fetched_at": null, "stale": false, "error": "Loading the weather…", "needs_location": false,
               "loading": true, "locked_by": locked_by, "off": false})
    };
    let cached = |ctx: &Ctx, location: &weather::Location| -> Option<(bool, Value)> {
        let cache = ctx.weather.lock().unwrap_or_else(|p| p.into_inner());
        let (at, loc, v) = cache.as_ref()?;
        if loc != location {
            return None;
        }
        let ttl = if v["weather"].is_null() || v["stale"] == true { WEATHER_RETRY } else { WEATHER_TTL };
        Some((at.elapsed() < ttl, v.clone()))
    };
    // Where, without going online when possible (a saved file or a cached lookup). Re-read
    // every time, so a location changed with `izone weather set-location` shows up at once.
    let known = match weather::location_offline() {
        Some(Ok(l)) => Some(l),
        Some(Err(e)) => return problem(e),
        None => None, // a config place name not looked up yet: done below, one at a time
    };
    if let Some(l) = &known {
        if let Some((true, v)) = cached(ctx, l) {
            return v;
        }
    }
    // One request at a time. Everyone else gets the previous result (or "loading") right away.
    let _fetching = match ctx.weather_fetch.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            return known
                .and_then(|l| cached(ctx, &l))
                .map(|(_, v)| v)
                .filter(|v| !v["weather"].is_null())
                .unwrap_or_else(loading);
        }
    };
    let location = match known {
        Some(l) => l,
        None => match weather::location(&ctx.client) {
            Ok(l) => l,
            Err(e) => return problem(e),
        },
    };
    let previous = match cached(ctx, &location) {
        Some((true, v)) => return v, // filled in while we waited for our turn
        Some((false, v)) => Some(v),
        None => None,
    };
    let v = match weather::forecast(&ctx.client, location.clone()) {
        Ok(w) => {
            ctx.history.lock().unwrap_or_else(|p| p.into_inner()).outside.push(crate::history::now(), w.current.temp);
            if metrics::enabled() {
                let c = &w.current;
                metrics::record(
                    Table::WeatherSnapshots,
                    metrics_row! {"location" => w.location.name, "latitude" => w.location.latitude, "longitude" => w.location.longitude,
                                  "temp" => c.temp, "feels_like" => c.feels_like, "humidity" => c.humidity, "wind_kmh" => c.wind_kmh,
                                  "uv" => c.uv, "code" => c.code, "forecast" => json!({"hourly": w.hourly, "daily": w.daily})},
                );
            }
            json!({"weather": w, "fetched_at": unix_now(), "stale": false, "error": null, "needs_location": false,
                   "loading": false, "locked_by": locked_by, "off": false})
        }
        Err(e) => {
            metrics::record(Table::Errors, metrics_row! {"source" => "weather", "message" => e.message});
            // Offline: keep showing the last forecast for a while, marked as such, not nothing.
            let recent = |p: &Value| !p["weather"].is_null() && unix_now().saturating_sub(p["fetched_at"].as_u64().unwrap_or(0)) < WEATHER_STALE_MAX;
            match previous.filter(recent) {
                Some(mut p) => {
                    eprintln!("{} weather: {} (showing the last forecast)", "✗".red(), e.message);
                    p["stale"] = json!(true);
                    p["error"] = json!(sentence(&e.message));
                    p
                }
                None => problem(e),
            }
        }
    };
    *ctx.weather.lock().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), location, v.clone()));
    v
}

/// {latitude, longitude, name} (a match picked from /api/weather/search), or {clear: true}.
fn post_weather_location(ctx: &Ctx, body: &Value) -> ApiResult {
    if let Some(from) = weather::location_locked_by() {
        return Err((409, format!("The weather location is set in {}. Change it there.", from)));
    }
    if body.get("clear").and_then(Value::as_bool) == Some(true) {
        weather::clear_saved().map_err(|e| (500, sentence(&e)))?;
    } else if let (Some(lat), Some(lon)) = (body.get("latitude").and_then(Value::as_f64), body.get("longitude").and_then(Value::as_f64)) {
        let name = body.get("name").and_then(Value::as_str).unwrap_or("");
        weather::save_choice(lat, lon, name).map_err(|e| bad(sentence(&e)))?;
    } else {
        return Err(bad("Send latitude, longitude and name, or clear"));
    }
    *ctx.weather.lock().unwrap_or_else(|p| p.into_inner()) = None;
    Ok(get_weather(ctx))
}

// ----------------------------------------------------------------------------
// Solar (Fronius inverter; see solar.rs)
// ----------------------------------------------------------------------------

/// Looking for inverters on the network: in progress, and what the last search found.
#[derive(Default)]
struct SolarScan {
    running: bool,
    found: Vec<String>,
    searched: bool,
}

/// Search the controller's /24 network for Fronius inverters (one search at a time; a few seconds).
fn scan_for_inverters(ctx: &Ctx) -> Result<Vec<std::net::Ipv4Addr>, String> {
    let Ok(_one) = ctx.solar_scanning.try_lock() else { return Err("a search is already running".into()) };
    ctx.solar_scan.lock().unwrap_or_else(|p| p.into_inner()).running = true;
    let result = crate::discover::find_fronius(solar::controller_ip());
    let mut scan = ctx.solar_scan.lock().unwrap_or_else(|p| p.into_inner());
    scan.running = false;
    scan.searched = true;
    scan.found = result.as_ref().map(|v| v.iter().map(|ip| ip.to_string()).collect()).unwrap_or_default();
    drop(scan);
    *ctx.solar.lock().unwrap_or_else(|p| p.into_inner()) = None;
    result
}

const SOLAR_TTL: Duration = Duration::from_secs(4); // the page asks every 5 s
const SOLAR_STALE_MAX: u64 = 10 * 60; // keep showing the last reading this long if the inverter stops answering

/// Always "succeeds": {configured, address, locked_by, hint, reading, read_at, stale, error, loading}.
/// stale = the inverter isn't answering, so this is its last reading (from read_at).
/// Like the weather, never waits on the inverter while holding a lock others need.
fn get_solar(ctx: &Ctx) -> Value {
    let locked_by = solar::locked_by();
    let scan = {
        let s = ctx.solar_scan.lock().unwrap_or_else(|p| p.into_inner());
        json!({"running": s.running, "searched": s.searched, "found": s.found})
    };
    let base = |address: Option<&str>| {
        json!({"configured": address.is_some(), "address": address.map(|a| a.split("://").nth(1).unwrap_or(a)),
               "locked_by": locked_by, "scan": scan, "reading": null, "read_at": null, "stale": false,
               "error": null, "loading": false})
    };
    let address = match solar::address() {
        Ok(Some(a)) => a,
        Ok(None) => return base(None),
        Err(e) => {
            let mut v = base(None);
            v["error"] = json!(sentence(&e));
            return v;
        }
    };
    let cached = |ctx: &Ctx| -> Option<(bool, Value)> {
        let cache = ctx.solar.lock().unwrap_or_else(|p| p.into_inner());
        let (at, a, v) = cache.as_ref()?;
        (*a == address).then(|| (at.elapsed() < SOLAR_TTL, v.clone()))
    };
    if let Some((true, v)) = cached(ctx) {
        return v;
    }
    let _fetching = match ctx.solar_fetch.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            return cached(ctx).map(|(_, v)| v).unwrap_or_else(|| {
                let mut v = base(Some(&address));
                v["loading"] = json!(true);
                v
            });
        }
    };
    if let Some((true, v)) = cached(ctx) {
        return v;
    }
    let previous = cached(ctx).map(|(_, v)| v);
    let mut v = base(Some(&address));
    match solar::read(&ctx.solar_client, &address) {
        Ok(r) => {
            if let Ok(Value::Object(row)) = serde_json::to_value(&r) {
                metrics::record(Table::SolarReadings, row);
            }
            {
                let now = crate::history::now();
                let mut h = ctx.history.lock().unwrap_or_else(|p| p.into_inner());
                h.pv.push(now, r.pv_w);
                if let Some(l) = r.load_w {
                    h.load.push(now, l);
                }
                if let Some(g) = r.grid_w {
                    h.grid.push(now, g);
                }
            }
            v["reading"] = json!(r);
            v["read_at"] = json!(unix_now());
        }
        Err(e) => {
            metrics::record(Table::Errors, metrics_row! {"source" => "solar", "message" => e});
            // Inverter not answering (e.g. it's off): keep the last reading for a few minutes,
            // marked as not updating, rather than dropping the card straight away.
            let recent = |p: &Value| !p["reading"].is_null() && unix_now().saturating_sub(p["read_at"].as_u64().unwrap_or(0)) < SOLAR_STALE_MAX;
            if let Some(p) = previous.filter(recent) {
                v["reading"] = p["reading"].clone();
                v["read_at"] = p["read_at"].clone();
                v["stale"] = json!(true);
            }
            v["error"] = json!(sentence(&e));
        }
    }
    *ctx.solar.lock().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), address, v.clone()));
    v
}

/// {address: "<inverter address>"} (tested before saving) or {clear: true}.
fn post_solar_config(ctx: &Ctx, body: &Value) -> ApiResult {
    if let Some(from) = solar::locked_by() {
        return Err((409, format!("The inverter address is set in {}. Change it there.", from)));
    }
    if body.get("clear").and_then(Value::as_bool) == Some(true) {
        solar::forget().map_err(|e| (500, sentence(&e)))?;
    } else if let Some(a) = body.get("address").and_then(Value::as_str).filter(|a| a.len() <= 200) {
        solar::connect(&ctx.solar_client, a).map_err(|e| bad(sentence(&e)))?;
    } else {
        return Err(bad("Send the inverter address, or clear"));
    }
    *ctx.solar.lock().unwrap_or_else(|p| p.into_inner()) = None;
    Ok(get_solar(ctx))
}

/// weather.rs errors read like CLI messages ("could not ..."); capitalise them for the UI.
fn sentence(e: &str) -> String {
    let mut c = e.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn get_system(ctx: &Ctx) -> ApiResult {
    let sys = system(ctx)?;
    record_system(ctx, &sys, "web");
    Ok(sys)
}

fn get_zones(ctx: &Ctx) -> ApiResult {
    let sys = system(ctx)?;
    let mut zones = Vec::new();
    for i in 0..zone_count(&sys) {
        zones.push(query(ctx, 2, i, "ZonesV2")?);
    }
    for z in &zones {
        record_zone(ctx, z, "web");
    }
    Ok(Value::Array(zones))
}

/// Controller temperatures are x100.
fn celsius(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).map(|t| t / 100.0)
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).map_or(false, |x| x.as_bool().unwrap_or_else(|| x.as_i64().unwrap_or(0) != 0))
}

/// A fresh system reading: into the history (for trends) and the metrics.
fn record_system(ctx: &Ctx, sys: &Value, source: &str) {
    {
        let now = crate::history::now();
        let mut h = ctx.history.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(t) = celsius(sys, "Temp") {
            h.system_temp.push(now, t);
        }
        if let Some(t) = celsius(sys, "Setpoint") {
            h.system_setpoint.push(now, t);
        }
        h.system_on.push(now, if num(sys, "SysOn") == 1 { 1.0 } else { 0.0 });
    }
    if !metrics::enabled() {
        return;
    }
    metrics::record(
        Table::SystemSnapshots,
        metrics_row! {"source" => source, "sys_on" => num(sys, "SysOn") == 1, "mode" => sys.get("SysMode"), "fan" => sys.get("SysFan"),
                      "setpoint" => celsius(sys, "Setpoint"), "temp" => celsius(sys, "Temp"), "supply" => celsius(sys, "Supply"),
                      "sleep_timer" => sys.get("SleepTimer"), "warnings" => sys.get("Warnings"), "ac_error" => sys.get("ACError"), "raw" => sys},
    );
}

/// Merge readings from the metrics database into the in-memory history (see `metrics::recent`).
fn load_history(ctx: &Ctx, r: metrics::Recent) {
    let mut h = ctx.history.lock().unwrap_or_else(|p| p.into_inner());
    h.system_temp.merge(r.system.iter().filter_map(|(t, v, _, _)| v.map(|v| (*t, v))));
    h.system_setpoint.merge(r.system.iter().filter_map(|(t, _, v, _)| v.map(|v| (*t, v))));
    h.system_on.merge(r.system.iter().filter_map(|(t, _, _, on)| on.map(|on| (*t, if on { 1.0 } else { 0.0 }))));
    let mut zones: BTreeMap<u8, Vec<(f64, f64)>> = BTreeMap::new();
    for (t, z, v) in &r.zones {
        if let Ok(z) = u8::try_from(*z) {
            zones.entry(z).or_default().push((*t, *v));
        }
    }
    for (z, points) in zones {
        h.zone_temp.entry(z).or_default().merge(points);
    }
    h.pv.merge(r.solar.iter().filter_map(|(t, v, _, _)| v.map(|v| (*t, v))));
    h.load.merge(r.solar.iter().filter_map(|(t, _, v, _)| v.map(|v| (*t, v))));
    h.grid.merge(r.solar.iter().filter_map(|(t, _, _, v)| v.map(|v| (*t, v))));
    h.outside.merge(r.outside);
}

/// Does this zone have a working temperature sensor (so its temperature means something)?
fn has_sensor(z: &Value) -> bool {
    num(z, "SensType") != 255 && num(z, "ZoneType") != 1 && !flag(z, "SensorFault")
}

/// A fresh zone reading: into the history (zones with a sensor) and the metrics.
fn record_zone(ctx: &Ctx, z: &Value, source: &str) {
    if let (Some(i), Some(t), true) = (z.get("Index").and_then(Value::as_u64), celsius(z, "Temp"), has_sensor(z)) {
        let mut h = ctx.history.lock().unwrap_or_else(|p| p.into_inner());
        h.zone_temp.entry(i as u8).or_default().push(crate::history::now(), t);
    }
    if !metrics::enabled() {
        return;
    }
    metrics::record(
        Table::ZoneSnapshots,
        metrics_row! {"source" => source, "zone" => z.get("Index"), "name" => z.get("Name"), "mode" => z.get("Mode"),
                      "temp" => celsius(z, "Temp"), "setpoint" => celsius(z, "Setpoint"), "max_air" => z.get("MaxAir"),
                      "min_air" => z.get("MinAir"), "sensor_fault" => flag(z, "SensorFault"), "damper_fault" => flag(z, "DmpFlt"), "raw" => z},
    );
}

// ----------------------------------------------------------------------------
// Background collector
// ----------------------------------------------------------------------------

const COLLECT_CONTROLLER_EVERY: Duration = Duration::from_secs(30);
const COLLECT_SOLAR_EVERY: Duration = Duration::from_secs(10);
/// Weather is fetched when its 10-minute cache expires. Checking only every 10 minutes would land
/// just before expiry and skip a round (20 minutes between readings), so check every minute:
/// it's a cache lookup, and fetches only when the cache is due.
const COLLECT_WEATHER_EVERY: Duration = Duration::from_secs(60);
const COLLECT_PROCESS_EVERY: Duration = Duration::from_secs(60);

fn collector(ctx: &Ctx) {
    let start = Instant::now();
    // Stagger the first rounds a little so startup isn't one burst of requests.
    let (mut controller, mut solar, mut weather, mut process) = (start, start + Duration::from_secs(2), start + Duration::from_secs(4), start);
    let mut controller_error: Option<String> = None;
    loop {
        let now = Instant::now();
        if now >= controller {
            controller = now + COLLECT_CONTROLLER_EVERY;
            match collect_controller(ctx) {
                Ok(()) => {
                    if controller_error.take().is_some() {
                        println!("{} collector: the controller is answering again", "✓".green());
                    }
                }
                Err(e) => {
                    // Say it (and record it) when it starts failing or the reason changes, not every 30 s.
                    if controller_error.as_deref() != Some(&e) {
                        eprintln!("{} collector: {}", "✗".red(), e.lines().next().unwrap_or(""));
                        metrics::record(Table::Errors, metrics_row! {"source" => "controller", "message" => e.lines().next().unwrap_or("")});
                        controller_error = Some(e);
                    }
                }
            }
        }
        if now >= solar {
            solar = now + COLLECT_SOLAR_EVERY;
            let _ = get_solar(ctx); // records when it actually reads the inverter
        }
        if now >= weather {
            weather = now + COLLECT_WEATHER_EVERY;
            let _ = get_weather(ctx); // records when it actually fetches
        }
        if now >= process {
            process = now + COLLECT_PROCESS_EVERY;
            if metrics::enabled() {
                if let Ok(Value::Object(row)) = serde_json::to_value(crate::procstats::read(ctx.started)) {
                    metrics::record(Table::ProcessStats, row);
                }
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Read the system and every zone (under the controller lock, like a page refresh).
fn collect_controller(ctx: &Ctx) -> Result<(), String> {
    let _guard = ctx.device.lock().unwrap_or_else(|p| p.into_inner());
    let sys = system(ctx).map_err(|(_, e)| e)?;
    record_system(ctx, &sys, "collector");
    for i in 0..zone_count(&sys) {
        let z = query(ctx, 2, i, "ZonesV2").map_err(|(_, e)| e)?;
        record_zone(ctx, &z, "collector");
    }
    Ok(())
}

/// GET /api/history: the latest reading and 15-minute trend (per hour) of each series.
fn get_history(ctx: &Ctx) -> Value {
    use crate::history::Series;
    const WINDOW: f64 = 15.0 * 60.0;
    let h = ctx.history.lock().unwrap_or_else(|p| p.into_inner());
    let summary = |s: &Series| json!({"latest": s.latest(), "trend_per_hour": s.trend_per_hour(WINDOW), "readings": s.len()});
    let zones: Map<String, Value> = h.zone_temp.iter().map(|(i, s)| (i.to_string(), summary(s))).collect();
    json!({
        "window_minutes": 15,
        "system": {"temp": summary(&h.system_temp), "setpoint": summary(&h.system_setpoint), "on": summary(&h.system_on)},
        "zones": zones,
        "solar": {"pv_w": summary(&h.pv), "load_w": summary(&h.load), "grid_w": summary(&h.grid)},
        "outside": summary(&h.outside),
    })
}

/// Grafana's usual port; with no `grafana_url`, the Dashboard button points here on the same
/// host as the web UI (IZONE_GRAFANA_PORT changes it; Docker Compose sets it from GRAFANA_PORT).
const GRAFANA_PORT: u16 = 3000;
/// The dashboard the button opens (its uid in contrib/grafana/provisioning/dashboards/izone).
const GRAFANA_DASHBOARD_PATH: &str = "/d/izone";

/// The web UI's Dashboard button. With a Grafana address set, it opens that ("off" hides the
/// button). Without one it's shown only when metrics are recorded, and the page builds the
/// link from its own host name and `port` (the server can't know which name the browser uses).
fn dashboard_link(setting: Option<String>, recording: bool, port: u16) -> Value {
    match setting.as_deref().map(str::trim) {
        Some(off) if off.eq_ignore_ascii_case("off") => json!({"show": false, "url": null, "port": port, "path": GRAFANA_DASHBOARD_PATH}),
        Some(base) => {
            let base = if base.contains("://") { base.to_string() } else { format!("http://{}", base) };
            json!({"show": true, "url": format!("{}{}", base.trim_end_matches('/'), GRAFANA_DASHBOARD_PATH), "port": port, "path": GRAFANA_DASHBOARD_PATH})
        }
        None => json!({"show": recording, "url": null, "port": port, "path": GRAFANA_DASHBOARD_PATH}),
    }
}

fn automation_state() -> Value {
    json!({"enabled": automation::enabled(), "acting": automation::ACTING, "recording": metrics::enabled()})
}

fn get_schedules(ctx: &Ctx) -> ApiResult {
    let mut list = Vec::new();
    for i in 0..MAX_SCHEDULES {
        list.push(query(ctx, 3, i, "SchedulesV2")?);
    }
    Ok(Value::Array(list))
}

// ----------------------------------------------------------------------------
// Validation helpers (same rules as the CLI)
// ----------------------------------------------------------------------------

/// °C (e.g. 22.5) -> raw x100, 15.0-30.0 in 0.5 steps.
fn temp_raw(v: &Value, what: &str) -> Result<u32, (u16, String)> {
    let t = v.as_f64().ok_or_else(|| bad(format!("{} must be a number", what)))?;
    let raw = (t * 100.0).round();
    if !t.is_finite() || !(1500.0..=3000.0).contains(&raw) || (raw as u32) % 50 != 0 {
        return Err(bad(format!("{} must be 15.0-30.0°C in 0.5°C steps", what)));
    }
    Ok(raw as u32)
}

fn as_bool(v: &Value, what: &str) -> Result<bool, (u16, String)> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) if n.as_i64() == Some(0) => Ok(false),
        Value::Number(n) if n.as_i64() == Some(1) => Ok(true),
        _ => Err(bad(format!("{} must be true or false", what))),
    }
}

fn as_int(v: &Value, what: &str) -> Result<i64, (u16, String)> {
    v.as_i64().ok_or_else(|| bad(format!("{} must be a whole number", what)))
}

fn sys_mode(name: &str) -> Result<u8, (u16, String)> {
    match name.to_lowercase().as_str() {
        "cool" => Ok(1),
        "heat" => Ok(2),
        "vent" => Ok(3),
        "dry" => Ok(4),
        "auto" => Ok(5),
        _ => Err(bad("mode must be one of: cool, heat, vent, dry, auto")),
    }
}

fn sys_fan(name: &str, allow_nongasheat: bool) -> Result<u8, (u16, String)> {
    match name.to_lowercase().as_str() {
        "low" => Ok(1),
        "medium" => Ok(2),
        "high" => Ok(3),
        "auto" => Ok(4),
        "top" => Ok(5),
        "nongasheat" if allow_nongasheat => Ok(99),
        _ => Err(bad("fan must be one of: low, medium, high, auto, top")),
    }
}

/// ZoneMode for Climate ("auto"): the controller holds the zone at its setpoint.
const ZONE_MODE_CLIMATE: u64 = 3;

fn zone_mode(name: &str) -> Result<u8, (u16, String)> {
    match name.to_lowercase().as_str() {
        "open" => Ok(1),
        "close" | "closed" | "off" => Ok(2),
        "auto" | "climate" => Ok(3),
        "override" => Ok(4),
        "constant" => Ok(5),
        _ => Err(bad("zone mode must be one of: auto, open, close, override, constant")),
    }
}

fn name_value(v: &Value, what: &str) -> Result<String, (u16, String)> {
    let s = v.as_str().ok_or_else(|| bad(format!("{} must be text", what)))?.trim().to_string();
    if s.is_empty() {
        return Err(bad(format!("{} cannot be empty", what)));
    }
    if s.len() > 15 {
        return Err(bad(format!("{} cannot exceed 15 characters", what)));
    }
    Ok(s)
}

fn percent_step5(v: &Value, what: &str) -> Result<u8, (u16, String)> {
    let p = as_int(v, what)?;
    if !(0..=100).contains(&p) || p % 5 != 0 {
        return Err(bad(format!("{} must be 0-100 in steps of 5", what)));
    }
    Ok(p as u8)
}

/// "HH:MM" -> (h, m); null -> not set (31, 63).
fn sched_time(v: &Value, what: &str) -> Result<(u8, u8), (u16, String)> {
    if v.is_null() {
        return Ok((31, 63));
    }
    let s = v.as_str().ok_or_else(|| bad(format!("{} must be HH:MM or null", what)))?;
    let parsed = s.split_once(':').and_then(|(h, m)| {
        if m.len() != 2 {
            return None;
        }
        Some((h.parse::<u8>().ok()?, m.parse::<u8>().ok()?))
    });
    match parsed {
        Some((h, m)) if h <= 23 && m <= 59 => Ok((h, m)),
        _ => Err(bad(format!("{} must be a valid time HH:MM", what))),
    }
}

fn valid_time(h: Option<i64>, m: Option<i64>) -> (i64, i64) {
    match (h, m) {
        (Some(h), Some(m)) if (0..=23).contains(&h) && (0..=59).contains(&m) => (h, m),
        _ => (31, 63),
    }
}

// ----------------------------------------------------------------------------
// Writes
// ----------------------------------------------------------------------------

fn post_system(ctx: &Ctx, b: &Value) -> ApiResult {
    let mut cmds = Vec::new();
    let mut turn_on_for_timer = false;
    if let Some(v) = b.get("power") {
        cmds.push(json!({"SysOn": as_bool(v, "power")? as u8}));
    }
    if let Some(v) = b.get("mode") {
        cmds.push(json!({"SysMode": sys_mode(v.as_str().unwrap_or(""))?}));
    }
    if let Some(v) = b.get("fan") {
        cmds.push(json!({"SysFan": sys_fan(v.as_str().unwrap_or(""), false)?}));
    }
    if let Some(v) = b.get("setpoint") {
        cmds.push(json!({"SysSetpoint": temp_raw(v, "Setpoint")?}));
    }
    if let Some(v) = b.get("sleep_timer") {
        let m = v.as_u64().filter(|m| SLEEP_TIMER_MINUTES.contains(m)).ok_or_else(|| {
            bad("sleep_timer must be one of 0, 30, 60, 120, 240, 360, 480, 720 minutes")
        })?;
        // Like the CLI: a timer only makes sense with the AC on.
        turn_on_for_timer = m > 0;
        cmds.push(json!({"SysSleepTimer": m}));
    }
    if cmds.is_empty() {
        return Err(bad("Nothing to change"));
    }
    if turn_on_for_timer && b.get("power").is_none() && num(&system(ctx)?, "SysOn") == 0 {
        cmds.insert(0, json!({"SysOn": 1}));
    }
    send_all(ctx, &cmds)?;
    get_system(ctx)
}

fn post_zone(ctx: &Ctx, index: u8, b: &Value) -> ApiResult {
    let sys = system(ctx)?;
    if index >= zone_count(&sys) {
        return Err(bad(format!("Zone index must be 0-{}", zone_count(&sys).saturating_sub(1))));
    }
    let mut cmds = Vec::new();
    if let Some(v) = b.get("name") {
        cmds.push(json!({"ZoneName": {"Index": index, "Name": name_value(v, "Zone name")?}}));
    }
    if let Some(v) = b.get("mode") {
        cmds.push(json!({"ZoneMode": {"Index": index, "Mode": zone_mode(v.as_str().unwrap_or(""))?}}));
    }
    if let Some(v) = b.get("setpoint") {
        let raw = temp_raw(v, "Setpoint")?;
        if num(&sys, "EcoLock") == 1 {
            let (lo, hi) = (num(&sys, "EcoMin"), num(&sys, "EcoMax"));
            if (raw as i64) < lo || (raw as i64) > hi {
                return Err(bad(format!(
                    "Economy lock is on: setpoint must be {:.1}-{:.1}°C",
                    lo as f64 / 100.0,
                    hi as f64 / 100.0
                )));
            }
        }
        cmds.push(json!({"ZoneSetpoint": {"Index": index, "Setpoint": raw}}));
    }
    if num(&sys, "AirflowLock") == 1 && (b.get("max_air").is_some() || b.get("min_air").is_some()) {
        return Err(bad("Airflow adjustment is locked. Turn off \"Airflow lock\" in Settings first."));
    }
    if num(&sys, "AirflowMinLock") == 1 && b.get("min_air").is_some() {
        return Err(bad("Minimum airflow adjustment is locked. Turn off \"Minimum airflow lock\" in Settings first."));
    }
    let max = b.get("max_air").map(|v| percent_step5(v, "Max air")).transpose()?;
    let min = b.get("min_air").map(|v| percent_step5(v, "Min air")).transpose()?;
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(bad("Min air cannot be above max air"));
        }
    }
    if let Some(m) = max {
        cmds.push(json!({"ZoneMaxAir": {"Index": index, "MaxAir": m}}));
    }
    if let Some(m) = min {
        cmds.push(json!({"ZoneMinAir": {"Index": index, "MinAir": m}}));
    }
    if cmds.is_empty() {
        return Err(bad("Nothing to change"));
    }
    // The controller switches a zone to Climate whenever its setpoint is set. Changing only the
    // setpoint of a zone that isn't in Climate (e.g. closed) should just save it for later, so
    // the zone's mode is put back afterwards.
    let restore_mode = if b.get("setpoint").is_some() && b.get("mode").is_none() {
        query(ctx, 2, index, "ZonesV2")?.get("Mode").and_then(Value::as_u64).filter(|m| *m != ZONE_MODE_CLIMATE)
    } else {
        None
    };
    for cmd in &cmds {
        send_all(ctx, std::slice::from_ref(cmd))?;
        if cmd.get("ZoneSetpoint").is_some() {
            // The CLI sends setpoints twice; the controller sometimes ignores the first.
            thread::sleep(Duration::from_millis(100));
            send_all(ctx, std::slice::from_ref(cmd))?;
        }
    }
    if let Some(mode) = restore_mode {
        thread::sleep(Duration::from_millis(100));
        send_all(ctx, &[json!({"ZoneMode": {"Index": index, "Mode": mode}})])?;
    }
    query(ctx, 2, index, "ZonesV2")
}

fn day_flags(sched: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    for d in ["M", "Tu", "W", "Th", "F", "Sa", "Su"] {
        let on = sched.get("DaysEnabled").and_then(|x| x.get(d)).and_then(Value::as_i64).unwrap_or(0);
        m.insert(d.to_string(), json!(if on == 1 { 1 } else { 0 }));
    }
    m
}

fn post_schedule(ctx: &Ctx, index: u8, b: &Value) -> ApiResult {
    let current = query(ctx, 3, index, "SchedulesV2")?;
    let mut cmds = Vec::new();

    if let Some(v) = b.get("name") {
        cmds.push(json!({"SchedName": {"Index": index, "Name": name_value(v, "Schedule name")?}}));
    }

    // Times and days share one command (SchedSettings), so merge with the current values.
    if b.get("start").is_some() || b.get("stop").is_some() || b.get("days").is_some() {
        let cur_start = valid_time(current.get("StartH").and_then(Value::as_i64), current.get("StartM").and_then(Value::as_i64));
        let cur_stop = valid_time(current.get("StopH").and_then(Value::as_i64), current.get("StopM").and_then(Value::as_i64));
        let (sh, sm) = match b.get("start") {
            Some(v) => { let (h, m) = sched_time(v, "Start time")?; (h as i64, m as i64) }
            None => cur_start,
        };
        let (eh, em) = match b.get("stop") {
            Some(v) => { let (h, m) = sched_time(v, "Stop time")?; (h as i64, m as i64) }
            None => cur_stop,
        };
        let days = match b.get("days") {
            Some(v) => {
                let list = v.as_array().ok_or_else(|| bad("days must be a list, e.g. [\"Mon\", \"Tue\"]"))?;
                let mut m = Map::new();
                for d in ["M", "Tu", "W", "Th", "F", "Sa", "Su"] {
                    m.insert(d.to_string(), json!(0));
                }
                for d in list {
                    let key = match d.as_str().unwrap_or("").to_lowercase().as_str() {
                        "mon" => "M", "tue" => "Tu", "wed" => "W", "thu" => "Th",
                        "fri" => "F", "sat" => "Sa", "sun" => "Su",
                        other => return Err(bad(format!("Unknown day '{}'. Use Mon Tue Wed Thu Fri Sat Sun", other))),
                    };
                    m.insert(key.to_string(), json!(1));
                }
                m
            }
            None => day_flags(&current),
        };
        cmds.push(json!({"SchedSettings": {
            "Index": index, "StartH": sh, "StartM": sm, "StopH": eh, "StopM": em, "DaysEnabled": days
        }}));
    }

    if let Some(v) = b.get("mode") {
        cmds.push(json!({"SchedAcMode": {"Index": index, "Mode": sys_mode(v.as_str().unwrap_or(""))?}}));
    }
    if let Some(v) = b.get("fan") {
        cmds.push(json!({"SchedAcFan": {"Index": index, "Fan": sys_fan(v.as_str().unwrap_or(""), true)?}}));
    }

    // Zones: full positional array, starting from the current one.
    if let Some(v) = b.get("zones") {
        let mut zones: Vec<(i64, i64)> = current
            .get("Zones")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|z| (num(z, "Mode"), num(z, "Setpoint"))).collect())
            .unwrap_or_default();
        if zones.is_empty() {
            return Err(device_err("Schedule returned no zone settings to update"));
        }
        let list = v.as_array().ok_or_else(|| bad("zones must be a list"))?;
        for z in list {
            let i = z.get("index").and_then(Value::as_u64).ok_or_else(|| bad("Each zone needs an index"))? as usize;
            if i >= zones.len() {
                return Err(bad(format!("Zone index {} is out of range", i)));
            }
            let mode = zone_mode(z.get("mode").and_then(Value::as_str).unwrap_or(""))?;
            let sp = temp_raw(z.get("setpoint").unwrap_or(&Value::Null), "Zone setpoint")?;
            zones[i] = (mode as i64, sp as i64);
        }
        let arr: Vec<Value> = zones.iter().map(|(m, s)| json!({"Mode": m, "Setpoint": s})).collect();
        cmds.push(json!({"SchedZones": {"Index": index, "Zones": arr}}));
    }

    // Enable/disable last (after times are set); skip if unchanged, since the controller
    // rejects SchedEnable for a schedule that isn't set up.
    if let Some(v) = b.get("enabled") {
        let want = as_bool(v, "enabled")?;
        if want != (num(&current, "Enabled") == 1) {
            cmds.push(json!({"SchedEnable": {"Index": index, "Enabled": want as u8}}));
        }
    }

    if cmds.is_empty() {
        return query(ctx, 3, index, "SchedulesV2");
    }
    send_all(ctx, &cmds)?;
    query(ctx, 3, index, "SchedulesV2")
}

fn clear_schedule(ctx: &Ctx, index: u8) -> ApiResult {
    let current = query(ctx, 3, index, "SchedulesV2")?;
    let mut cmds = Vec::new();
    if num(&current, "Enabled") == 1 {
        cmds.push(json!({"SchedEnable": {"Index": index, "Enabled": 0}}));
    }
    let start = valid_time(current.get("StartH").and_then(Value::as_i64), current.get("StartM").and_then(Value::as_i64));
    let stop = valid_time(current.get("StopH").and_then(Value::as_i64), current.get("StopM").and_then(Value::as_i64));
    let any_day = day_flags(&current).values().any(|v| v.as_i64() == Some(1));
    if start != (31, 63) || stop != (31, 63) || any_day {
        cmds.push(json!({"SchedSettings": {
            "Index": index, "StartH": 31, "StartM": 63, "StopH": 31, "StopM": 63,
            "DaysEnabled": {"M": 0, "Tu": 0, "W": 0, "Th": 0, "F": 0, "Sa": 0, "Su": 0}
        }}));
    }
    if current.get("Name").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false) {
        cmds.push(json!({"SchedName": {"Index": index, "Name": ""}}));
    }
    send_all(ctx, &cmds)?;
    query(ctx, 3, index, "SchedulesV2")
}

// ----------------------------------------------------------------------------
// Settings: one table drives both validation (here) and the UI's forms.
// ----------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Number { min: i64, max: i64, step: i64 },
    Select(&'static [(i64, &'static str)]),
    Action(&'static str),
}

struct Setting {
    key: &'static str,      // iZone command key
    status: &'static str,   // where the current value is in SystemV2 ("A" or "A.B")
    section: &'static str,
    label: &'static str,
    help: &'static str,
    kind: Kind,
    scale: f64,             // displayed value = raw / scale
    unit: &'static str,
}

const S_COMFORT: &str = "Comfort & economy";
const S_AIRFLOW: &str = "Airflow & dampers";
const S_MAINT: &str = "Maintenance";
const S_VENT: &str = "Ventilation";
const S_CB: &str = "Coolbreeze";

const fn n(min: i64, max: i64, step: i64) -> Kind {
    Kind::Number { min, max, step }
}

const SETTINGS: &[Setting] = &[
    Setting { key: "EconomyLock", status: "EcoLock", section: S_COMFORT, label: "Economy lock", help: "Limit all setpoints to the range below", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "EconomyMin", status: "EcoMin", section: S_COMFORT, label: "Economy minimum", help: "Lowest setpoint allowed while economy lock is on", kind: n(1500, 3000, 50), scale: 100.0, unit: "°C" },
    Setting { key: "EconomyMax", status: "EcoMax", section: S_COMFORT, label: "Economy maximum", help: "Highest setpoint allowed while economy lock is on", kind: n(1500, 3000, 50), scale: 100.0, unit: "°C" },
    Setting { key: "AutoModeDeadB", status: "AutoModeDeadB", section: S_COMFORT, label: "Auto mode deadband", help: "How far from the setpoint before Auto switches between heating and cooling", kind: n(75, 500, 5), scale: 100.0, unit: "°C" },
    Setting { key: "ScroogeMode", status: "Scrooge", section: S_COMFORT, label: "Scrooge mode", help: "Energy-saving mode", kind: Kind::Bool, scale: 1.0, unit: "" },

    Setting { key: "AirflowLock", status: "AirflowLock", section: S_AIRFLOW, label: "Airflow lock", help: "Prevent changes to zone min and max airflow", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "AirflowMinLock", status: "AirflowMinLock", section: S_AIRFLOW, label: "Minimum airflow lock", help: "Prevent changes to zone minimum airflow only", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "DamperTime", status: "DamperTime", section: S_AIRFLOW, label: "Damper time", help: "Damper motor run time; 0 = automatic", kind: n(0, 255, 1), scale: 1.0, unit: "s" },
    Setting { key: "OpenDampersWhenOff", status: "OpenDampersWhenOff", section: S_AIRFLOW, label: "Open dampers when off", help: "Open all dampers when the AC is turned off", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "ReverseDampers", status: "ReverseDampers", section: S_AIRFLOW, label: "Reverse dampers", help: "For dampers wired in reverse", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "StaticP", status: "StaticP", section: S_AIRFLOW, label: "Static pressure", help: "Midea-type units: 0 lowest to 4 highest", kind: n(0, 4, 1), scale: 1.0, unit: "" },
    Setting { key: "CnstCtrlAreaEn", status: "CnstCtrlAreaEn", section: S_AIRFLOW, label: "Constant control by area", help: "Size constant zones by floor area", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CnstCtrlArea", status: "CnstCtrlArea", section: S_AIRFLOW, label: "Constant control area", help: "Area to be covered by the constant zone", kind: n(1, 1000, 1), scale: 1.0, unit: "m²" },

    Setting { key: "FilterWarn", status: "FilterWarn", section: S_MAINT, label: "Filter reminder", help: "Remind to clean the filter", kind: Kind::Select(&[(0, "Off"), (3, "Every 3 months"), (6, "Every 6 months"), (12, "Every 12 months")]), scale: 1.0, unit: "" },
    Setting { key: "ResetWarning", status: "Warnings", section: S_MAINT, label: "Filter warning", help: "Clear the filter warning after cleaning", kind: Kind::Action("filter"), scale: 1.0, unit: "" },

    Setting { key: "VentilationRfSetpoint", status: "Ventilation.RhSetpoint", section: S_VENT, label: "Humidity setpoint", help: "", kind: n(5, 95, 1), scale: 1.0, unit: "%" },
    Setting { key: "VentilationVocsSetpoint", status: "Ventilation.VocsSetpoint", section: S_VENT, label: "VOC setpoint", help: "", kind: n(50, 2500, 10), scale: 1.0, unit: "ppb" },
    Setting { key: "VentilationEco2Setpoint", status: "Ventilation.Eco2Setpoint", section: S_VENT, label: "eCO₂ setpoint", help: "", kind: n(500, 1500, 10), scale: 1.0, unit: "ppm" },
    Setting { key: "VentilationFanStageDelay", status: "Ventilation.FanStageDelay", section: S_VENT, label: "Fan stage delay", help: "", kind: n(3, 240, 1), scale: 1.0, unit: "min" },
    Setting { key: "VentilationCycleFanOff", status: "Ventilation.CycleFanOff", section: S_VENT, label: "Cycle fan off", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "VentilationUseRhControl", status: "Ventilation.UseRhControl", section: S_VENT, label: "Humidity control", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "VentilationUseVcosControl", status: "Ventilation.UseVcosControl", section: S_VENT, label: "VOC control", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "VentilationUseEco2Control", status: "Ventilation.UseEco2Control", section: S_VENT, label: "eCO₂ control", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },

    Setting { key: "CoolbreezeFanSpeed", status: "Coolbreeze.FanSpeed", section: S_CB, label: "Fan speed", help: "", kind: n(1, 100, 1), scale: 1.0, unit: "%" },
    Setting { key: "CoolbreezeRhSetpoint", status: "Coolbreeze.RhSet", section: S_CB, label: "Humidity setpoint", help: "", kind: n(10, 90, 1), scale: 1.0, unit: "%" },
    Setting { key: "CoolbreezePrewEn", status: "Coolbreeze.PrewEn", section: S_CB, label: "Pre-wash", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezePrewTime", status: "Coolbreeze.PrewTime", section: S_CB, label: "Pre-wash time", help: "", kind: n(1, 60, 1), scale: 1.0, unit: "min" },
    Setting { key: "CoolbreezeDrAfPrewEn", status: "Coolbreeze.DrAfPrewEn", section: S_CB, label: "Drain after pre-wash", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezeDrCycEn", status: "Coolbreeze.DrCycEn", section: S_CB, label: "Drain cycle", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezeDrCycPer", status: "Coolbreeze.DrCycPer", section: S_CB, label: "Drain cycle period", help: "", kind: n(60, 3000, 60), scale: 60.0, unit: "h" },
    Setting { key: "CoolbreezePostwEn", status: "Coolbreeze.PostwEn", section: S_CB, label: "Post-wash", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezeDrBfPostwEn", status: "Coolbreeze.DrBfPostwEn", section: S_CB, label: "Drain before post-wash", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezePostwT", status: "Coolbreeze.PostwT", section: S_CB, label: "Post-wash time", help: "", kind: n(5, 30, 1), scale: 1.0, unit: "min" },
    Setting { key: "CoolbreezeInverter", status: "Coolbreeze.Inverter", section: S_CB, label: "Inverter", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezeResumeLast", status: "Coolbreeze.ResumeLast", section: S_CB, label: "Resume last state", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezeFanMaxAuto", status: "Coolbreeze.FanMaxAuto", section: S_CB, label: "Max fan (auto)", help: "", kind: n(1, 100, 1), scale: 1.0, unit: "%" },
    Setting { key: "CoolbreezeFanMax", status: "Coolbreeze.FanMax", section: S_CB, label: "Max fan (manual)", help: "", kind: n(1, 100, 1), scale: 1.0, unit: "%" },
    Setting { key: "CoolbreezeExhMax", status: "Coolbreeze.ExhMax", section: S_CB, label: "Max fan (exhaust)", help: "", kind: n(1, 100, 1), scale: 1.0, unit: "%" },
    Setting { key: "CoolbreezeExhEn", status: "Coolbreeze.ExhEn", section: S_CB, label: "Exhaust mode", help: "", kind: Kind::Bool, scale: 1.0, unit: "" },
    Setting { key: "CoolbreezeCtrlSens", status: "Coolbreeze.CtrlSens", section: S_CB, label: "Control sensor", help: "", kind: Kind::Select(&[(0, "Screen"), (1, "Remote")]), scale: 1.0, unit: "" },
    Setting { key: "CoolbreezeCalibTemp", status: "Coolbreeze.CalibTemp", section: S_CB, label: "Temperature calibration", help: "", kind: n(-50, 50, 1), scale: 10.0, unit: "°C" },
    Setting { key: "CoolbreezeDeadTemp", status: "Coolbreeze.DeadTemp", section: S_CB, label: "Temperature deadband", help: "", kind: n(100, 500, 10), scale: 100.0, unit: "°C" },
    Setting { key: "CoolbreezeAutoFanMaxTime", status: "Coolbreeze.AutoFanMaxTime", section: S_CB, label: "Auto fan max-speed time", help: "", kind: n(0, 60, 1), scale: 1.0, unit: "min" },
];

fn status_value(sys: &Value, path: &str) -> Value {
    path.split('.').fold(sys.clone(), |v, k| v.get(k).cloned().unwrap_or(Value::Null))
}

/// Ventilation settings only for ventilation systems (universal controller type 11);
/// Coolbreeze only when the controller reports a Coolbreeze unit.
fn section_visible(sys: &Value, section: &str) -> bool {
    match section {
        S_VENT => sys.get("GasHeat").and_then(|g| g.get("Type")).and_then(Value::as_i64) == Some(11),
        S_CB => sys.get("Coolbreeze").is_some(),
        _ => true,
    }
}

fn get_settings(ctx: &Ctx) -> ApiResult {
    let sys = system(ctx)?;
    let mut sections: Vec<(String, Vec<Value>)> = Vec::new();
    for s in SETTINGS.iter().filter(|s| section_visible(&sys, s.section)) {
        let kind = match s.kind {
            Kind::Bool => json!({"type": "bool"}),
            Kind::Number { min, max, step } => json!({"type": "number", "min": min, "max": max, "step": step}),
            Kind::Select(opts) => json!({"type": "select", "options": opts.iter().map(|(v, l)| json!({"value": v, "label": l})).collect::<Vec<_>>()}),
            Kind::Action(_) => json!({"type": "action"}),
        };
        let item = json!({
            "key": s.key, "label": s.label, "help": s.help, "kind": kind,
            "scale": s.scale, "unit": s.unit,
            "value": if s.key == "ResetWarning" { status_value(&sys, "WarningSteady") } else { status_value(&sys, s.status) },
        });
        match sections.iter_mut().find(|(t, _)| t == s.section) {
            Some((_, items)) => items.push(item),
            None => sections.push((s.section.to_string(), vec![item])),
        }
    }
    Ok(Value::Array(sections.into_iter().map(|(t, items)| json!({"title": t, "items": items})).collect()))
}

fn post_setting(ctx: &Ctx, b: &Value) -> ApiResult {
    let key = b.get("key").and_then(Value::as_str).ok_or_else(|| bad("key is required"))?;
    let s = SETTINGS.iter().find(|s| s.key == key).ok_or_else(|| bad(format!("Unknown setting '{}'", key)))?;
    let v = b.get("value").unwrap_or(&Value::Null);
    let value: Value = match s.kind {
        Kind::Bool => json!(as_bool(v, s.label)? as u8),
        Kind::Number { min, max, step } => {
            let x = as_int(v, s.label)?;
            if x < min || x > max || (x - min) % step != 0 {
                let f = |r: i64| {
                    let d = r as f64 / s.scale;
                    if s.scale == 1.0 { format!("{}", r) } else { format!("{}", d) }
                };
                let step_txt = if s.scale == 1.0 { format!("{}", step) } else { format!("{}", step as f64 / s.scale) };
                return Err(bad(format!("{} must be {}-{}{} in steps of {}", s.label, f(min), f(max), s.unit, step_txt)));
            }
            json!(x)
        }
        Kind::Select(opts) => {
            let x = as_int(v, s.label)?;
            if !opts.iter().any(|(o, _)| *o == x) {
                return Err(bad(format!("{} has no option {}", s.label, x)));
            }
            json!(x)
        }
        Kind::Action(arg) => json!(arg),
    };
    // Keep economy min <= max.
    if key == "EconomyMin" || key == "EconomyMax" {
        let sys = system(ctx)?;
        let x = value.as_i64().unwrap_or(0);
        if key == "EconomyMin" && x > num(&sys, "EcoMax") {
            return Err(bad("Economy minimum cannot be above the maximum"));
        }
        if key == "EconomyMax" && x < num(&sys, "EcoMin") {
            return Err(bad("Economy maximum cannot be below the minimum"));
        }
    }
    let mut cmd = Map::new();
    cmd.insert(key.to_string(), value);
    // Note: some controllers keep flickering `Warnings` after a reset, so a reset can't be
    // confirmed here; the UI says "sent". Start the steady-warning window afresh.
    send_all(ctx, &[Value::Object(cmd)])?;
    if key == "ResetWarning" {
        ctx.warnings.lock().unwrap_or_else(|p| p.into_inner()).samples.clear();
    }
    get_settings(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_password_header() {
        assert_eq!(percent_decode("correct%20horse%20battery").as_deref(), Some("correct horse battery"));
        assert_eq!(percent_decode("p%C3%A4ss%F0%9F%94%91w0rd").as_deref(), Some("päss🔑w0rd"), "UTF-8 from encodeURIComponent");
        assert_eq!(percent_decode("plain").as_deref(), Some("plain"));
        assert_eq!(percent_decode("bad%2"), None);
        assert_eq!(percent_decode("bad%zz"), None);
        assert_eq!(percent_decode("%FF%FE"), None, "not UTF-8");
    }

    #[test]
    fn only_settings_are_protected() {
        for (m, p) in [(Method::Get, "/api/settings"), (Method::Post, "/api/settings"), (Method::Post, "/api/weather/search"),
                       (Method::Post, "/api/weather/location"), (Method::Post, "/api/solar/config"), (Method::Post, "/api/solar/discover")] {
            assert!(is_protected(&m, p), "{} {} should need the password", m, p);
        }
        for (m, p) in [(Method::Get, "/api/dashboard"), (Method::Get, "/api/system"), (Method::Post, "/api/system"), (Method::Get, "/api/zones"), (Method::Post, "/api/zones/1"),
                       (Method::Get, "/api/schedules"), (Method::Post, "/api/schedules/0"), (Method::Post, "/api/filter-cleaned"),
                       (Method::Get, "/api/weather"), (Method::Get, "/api/solar")] {
            assert!(!is_protected(&m, p), "{} {} should be open", m, p);
        }
    }

    /// Feed (seconds, warning) samples and return the steady warning at the last sample's time.
    fn steady_after(samples: &[(u64, &str)]) -> String {
        let t0 = Instant::now();
        let mut w = WarningSamples::default();
        for (s, v) in samples {
            w.record_at(t0 + Duration::from_secs(*s), v);
        }
        w.steady_at(t0 + Duration::from_secs(samples.last().unwrap().0))
    }

    #[test]
    fn flicker_is_not_a_warning() {
        // Pattern seen on a real controller: filter/none alternating every few seconds.
        let s: Vec<(u64, &str)> = (0..=60).step_by(5).map(|t| (t, if (t / 5) % 3 == 0 { "none" } else { "filter" })).collect();
        assert_eq!(steady_after(&s), "none");
    }

    #[test]
    fn steady_warning_is_reported() {
        let s: Vec<(u64, &str)> = (0..=35).step_by(5).map(|t| (t, "filter")).collect();
        assert_eq!(steady_after(&s), "filter");
    }

    #[test]
    fn needs_a_full_window_before_reporting() {
        // 15 s of "filter" (like the longest flicker stretch) is not enough.
        let s: Vec<(u64, &str)> = (0..=15).step_by(5).map(|t| (t, "filter")).collect();
        assert_eq!(steady_after(&s), "none");
        // A single "none" inside the window cancels it.
        let mut s: Vec<(u64, &str)> = (0..=35).step_by(5).map(|t| (t, "filter")).collect();
        s[4].1 = "none";
        assert_eq!(steady_after(&s), "none");
    }

    #[test]
    fn no_warning_and_empty() {
        let s: Vec<(u64, &str)> = (0..=35).step_by(5).map(|t| (t, "none")).collect();
        assert_eq!(steady_after(&s), "none");
        assert_eq!(WarningSamples::default().steady(), "none");
    }

    #[test]
    fn dashboard_button() {
        let off = dashboard_link(None, false, 3000);
        assert_eq!(off["show"], false, "no metrics, no address: hidden");
        let same_host = dashboard_link(None, true, 3001);
        assert_eq!((same_host["show"].clone(), same_host["url"].clone(), same_host["port"].clone()), (json!(true), Value::Null, json!(3001)));
        assert_eq!(dashboard_link(Some("https://grafana.example.net/".into()), false, 3000)["url"], "https://grafana.example.net/d/izone");
        assert_eq!(dashboard_link(Some("myserver:3000".into()), false, 3000)["url"], "http://myserver:3000/d/izone");
        assert_eq!(dashboard_link(Some(" Off ".into()), true, 3000)["show"], false);
    }
}

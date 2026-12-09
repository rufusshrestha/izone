// izone/src/weather.rs
//
// Local weather from Open-Meteo (free, no API key): now, the next hours, and today/tomorrow.
//
// The controller is in one fixed place, so the location is set once, by hand (never guessed
// from the IP address, which is wrong on a VPN):
//   1. IZONE_WEATHER_LOCATION env var, or `weather_location` in config.toml:
//      "<lat>,<lon>", a place name ("Sydney"), "off", or "auto" (= not set).
//   2. Otherwise a saved location, picked from a list of matches on first run
//      (`izone weather` asks, or the web UI's weather card), or `izone weather set-location`.
// Matches are ranked using the system time zone's country. Lookups are cached for 30 days.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants;

const FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
const GEOCODE_URL: &str = "https://geocoding-api.open-meteo.com/v1/search";
/// OpenStreetMap's geocoder, for postcodes (Open-Meteo has none for some countries, e.g. Australia).
const POSTCODE_URL: &str = "https://nominatim.openstreetmap.org/search";
const LOOKUP_TTL: u64 = 30 * 24 * 3600;
pub const HOURS: usize = 12;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Location {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    /// Where it came from: "config" (env var / config file) or "saved".
    pub source: String,
}

#[derive(Serialize, Debug)]
pub struct Weather {
    pub location: Location,
    pub timezone: String,
    pub current: Current,
    pub hourly: Vec<Hour>,
    pub daily: Vec<Day>,
}

#[derive(Serialize, Debug)]
pub struct Current {
    pub time: String,
    pub temp: f64,
    pub feels_like: f64,
    pub humidity: f64,
    pub wind_kmh: f64,
    pub uv: f64,
    pub uv_label: &'static str,
    pub code: u8,
    pub desc: &'static str,
    pub is_day: bool,
}

#[derive(Serialize, Debug)]
pub struct Hour {
    pub time: String, // local, "2026-12-05T15:00"
    pub temp: f64,
    pub rain_chance: f64,
    pub uv: f64,
    pub code: u8,
    pub desc: &'static str,
    pub is_day: bool,
}

#[derive(Serialize, Debug)]
pub struct Day {
    pub date: String, // local, "2026-12-05"
    pub min: f64,
    pub max: f64,
    pub rain_chance: f64,
    pub uv_max: f64,
    pub uv_label: &'static str,
    pub code: u8,
    pub desc: &'static str,
    pub sunrise: String,
    pub sunset: String,
}

/// Why there's no weather to show.
#[derive(Debug)]
pub struct WeatherError {
    pub message: String,
    /// True when the fix is to set a location (vs. a network/service problem or weather turned off).
    pub needs_location: bool,
}

impl WeatherError {
    fn other(message: impl Into<String>) -> Self {
        WeatherError { message: message.into(), needs_location: false }
    }
}

impl From<String> for WeatherError {
    fn from(message: String) -> Self {
        WeatherError::other(message)
    }
}

/// The env var / config setting.
enum Setting {
    Unset, // "auto" or not given: saved location, then time zone
    Off,
    Coordinates(f64, f64),
    Place(String),
}

fn parse_setting(raw: &str) -> Setting {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("auto") {
        return Setting::Unset;
    }
    if s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none") {
        return Setting::Off;
    }
    if let Some((lat, lon)) = parse_coordinates(s) {
        return Setting::Coordinates(lat, lon);
    }
    Setting::Place(s.to_string())
}

fn parse_coordinates(s: &str) -> Option<(f64, f64)> {
    let (a, b) = s.split_once(',')?;
    let (lat, lon) = (a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?);
    valid_coordinates(lat, lon).then_some((lat, lon))
}

fn valid_coordinates(lat: f64, lon: f64) -> bool {
    lat.is_finite() && lon.is_finite() && (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)
}

/// The setting and where it came from ("IZONE_WEATHER_LOCATION" or the config file path).
fn setting() -> (Setting, Option<String>) {
    match constants::weather_location_setting() {
        Some((raw, from)) => (parse_setting(&raw), Some(from)),
        None => (Setting::Unset, None),
    }
}

/// If the env var / config file fixes the location, where it's set (so it can't be changed
/// from the web UI or `set-location`).
pub fn location_locked_by() -> Option<String> {
    match setting() {
        (Setting::Unset, _) => None,
        (_, from) => from,
    }
}

// ----------------------------------------------------------------------------
// Saved location (config dir) and lookup cache (cache dir)
// ----------------------------------------------------------------------------

fn saved_path() -> Option<PathBuf> {
    dirs::config_dir().map(|p| p.join("izone").join("weather-location.json"))
}

fn load_saved() -> Option<Location> {
    let mut l: Location = serde_json::from_str(&fs::read_to_string(saved_path()?).ok()?).ok()?;
    l.source = "saved".into();
    valid_coordinates(l.latitude, l.longitude).then_some(l)
}

/// Write a small file readable only by this user (it holds a location).
pub(crate) fn write_private(path: &PathBuf, text: &str) -> Result<(), String> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        // Same as the web password's folder: private to this user (only affects new folders).
        let mut b = fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(dir).map_err(|e| format!("could not create {}: {}", dir.display(), e))?;
    }
    // Unique per process, so the CLI and the web server can't trip over each other's temp file.
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let written = opts.open(&tmp).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = written.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not save {}: {}", path.display(), e));
    }
    Ok(())
}

fn save(location: &Location) -> Result<(), String> {
    let path = saved_path().ok_or("could not find the user config directory")?;
    let text = serde_json::to_string_pretty(location).map_err(|e| e.to_string())?;
    write_private(&path, &text)
}

/// Round to 2 decimals (~1 km): plenty for weather.
fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Save a place the user picked (from `search`).
pub fn save_choice(latitude: f64, longitude: f64, name: &str) -> Result<Location, String> {
    if !valid_coordinates(latitude, longitude) {
        return Err("invalid coordinates".into());
    }
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(100).collect();
    let name = if name.is_empty() { format!("{:.2}, {:.2}", latitude, longitude) } else { name };
    let l = Location { name, latitude: round2(latitude), longitude: round2(longitude), source: "saved".into() };
    save(&l)?;
    Ok(l)
}

/// Forget the saved location. Ok(true) if there was one.
pub fn clear_saved() -> Result<bool, String> {
    let Some(path) = saved_path() else { return Ok(false) };
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("could not delete {}: {}", path.display(), e)),
    }
}

#[derive(Serialize, Deserialize)]
struct CachedLookup {
    key: String,
    saved_at: u64,
    location: Location,
    #[serde(default)]
    country_code: Option<String>,
}

fn cache_path() -> Option<PathBuf> {
    dirs::cache_dir().map(|p| p.join("izone").join("weather-lookup.json"))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// All cached lookups (time zone country, config place names). A missing or unreadable cache
/// is just empty: things get looked up again.
fn read_cache() -> Vec<CachedLookup> {
    cache_path()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn load_cached(key: &str) -> Option<(Location, Option<String>)> {
    let now = now_secs();
    read_cache()
        .into_iter()
        .find(|c| c.key == key && now.saturating_sub(c.saved_at) < LOOKUP_TTL)
        .map(|c| (c.location, c.country_code))
}

fn save_cached(key: &str, location: &Location, country_code: Option<String>) {
    // Best effort: without a cache we just look it up again next time.
    let Some(path) = cache_path() else { return };
    let now = now_secs();
    let mut all: Vec<CachedLookup> = read_cache().into_iter().filter(|c| c.key != key && now.saturating_sub(c.saved_at) < LOOKUP_TTL).collect();
    all.push(CachedLookup { key: key.to_string(), saved_at: now, location: location.clone(), country_code });
    let keep = all.len().saturating_sub(20); // a handful in practice; never grows without bound
    if let Ok(text) = serde_json::to_string(&all[keep..]) {
        let _ = write_private(&path, &text);
    }
}

fn get_json(client: &Client, url: &str, query: &[(&str, String)], what: &str) -> Result<Value, String> {
    let res = client
        .get(url)
        .query(query)
        .header(reqwest::header::USER_AGENT, concat!("izone/", env!("CARGO_PKG_VERSION")))
        .send()
        // Plain words, no URL: these end up in the web UI.
        .map_err(|e| {
            if e.is_timeout() {
                format!("{} didn't answer in time; try again later", what)
            } else {
                format!("couldn't reach {}; check the internet connection", what)
            }
        })?;
    let status = res.status();
    if !status.is_success() {
        let body = res.text().unwrap_or_default();
        let reason = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("reason").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| status.to_string());
        return Err(format!("{} returned an error: {}", what, reason));
    }
    res.json().map_err(|_| format!("{} sent an unexpected reply; try again later", what))
}

fn geocode_results(client: &Client, name: &str, count: u8, country_code: Option<&str>) -> Result<Vec<Value>, String> {
    let mut q = vec![("name", name.to_string()), ("count", count.to_string())];
    if let Some(cc) = country_code {
        q.push(("countryCode", cc.to_string()));
    }
    let v = get_json(client, GEOCODE_URL, &q, "the place lookup (Open-Meteo)")?;
    Ok(v.get("results").and_then(Value::as_array).cloned().unwrap_or_default())
}

/// A place matching what the user typed.
#[derive(Serialize, Clone, Debug)]
pub struct Candidate {
    /// Short name saved with the location: "Springfield, Queensland".
    pub name: String,
    /// Full description to choose from: "Springfield, Ipswich, Queensland, Australia".
    pub label: String,
    pub latitude: f64,
    pub longitude: f64,
}

fn to_candidate(r: &Value) -> Option<Candidate> {
    let (lat, lon) = (r.get("latitude")?.as_f64()?, r.get("longitude")?.as_f64()?);
    let part = |k: &str| r.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let (name, admin2, admin1, country) = (part("name")?, part("admin2"), part("admin1"), part("country"));
    let short = [Some(name.clone()), admin1.clone()].into_iter().flatten().collect::<Vec<_>>().join(", ");
    let mut label = vec![name.clone()];
    for p in [admin2, admin1, country].into_iter().flatten() {
        if !label.contains(&p) {
            label.push(p);
        }
    }
    Some(Candidate { name: short, label: label.join(", "), latitude: lat, longitude: lon })
}

/// Order geocoder results: exact name first, then the system time zone, then this country,
/// then the bigger place. Ties keep the geocoder's order. Duplicates (same id) are dropped.
fn rank(results: Vec<Value>, query: &str, tz: Option<&str>, country: Option<&str>) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<Value> = results.into_iter().filter(|r| r.get("id").and_then(Value::as_u64).map_or(true, |id| seen.insert(id))).collect();
    let key = |r: &Value| {
        let s = |k: &str| r.get(k).and_then(Value::as_str);
        let exact = s("name").map_or(false, |n| n.eq_ignore_ascii_case(query.trim()));
        let same_tz = tz.is_some() && s("timezone") == tz;
        let same_country = country.is_some() && s("country_code") == country;
        let pop = r.get("population").and_then(Value::as_u64).unwrap_or(0);
        std::cmp::Reverse((exact, same_tz, same_country, pop))
    };
    rows.sort_by_key(|r| key(r)); // stable: ties keep the geocoder's order
    rows
}

/// Places matching what the user typed, best first (at most 6).
pub fn search(client: &Client, query: &str) -> Result<Vec<Candidate>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("type a suburb or town".into());
    }
    if q.chars().count() > 100 {
        return Err("that's too long for a place name".into());
    }
    if let Some((lat, lon)) = parse_coordinates(q) {
        let name = format!("{:.2}, {:.2}", lat, lon);
        return Ok(vec![Candidate { name: name.clone(), label: name, latitude: lat, longitude: lon }]);
    }
    if is_postcode(q) {
        return postcode_search(client, q);
    }
    let results = if q.contains(',') {
        // "Springfield, QLD": the geocoder handles the qualifier itself.
        geocode_results(client, q, 10, None)?
    } else {
        // A bare name: this country's places too, so "Springfield" offers local ones, not only abroad.
        let tz = system_timezone();
        let country = timezone_lookup(client).ok().flatten().and_then(|(_, cc)| cc);
        let mut all = match &country {
            Some(cc) => geocode_results(client, q, 20, Some(cc))?,
            None => Vec::new(),
        };
        all.extend(geocode_results(client, q, 20, None)?);
        rank(all, q, tz.as_deref(), country.as_deref())
    };
    Ok(results.iter().filter_map(to_candidate).take(6).collect())
}

/// What to say when a search finds nothing.
pub fn not_found(q: &str) -> String {
    let q = q.trim();
    if is_postcode(q) {
        format!("no place with postcode {} was found; try the suburb or town name", q)
    } else {
        format!("no place called {:?} was found; try a nearby suburb or town, or \"<latitude>,<longitude>\"", q)
    }
}

/// "2000", "90210", "10115": a postcode rather than a place name.
fn is_postcode(q: &str) -> bool {
    (3..=6).contains(&q.len()) && q.chars().all(|c| c.is_ascii_digit())
}

/// Places for a postcode, in this country (from the time zone) when known: OpenStreetMap first,
/// then Open-Meteo entries listing exactly this postcode. Never "nearby" postcodes elsewhere.
fn postcode_search(client: &Client, q: &str) -> Result<Vec<Candidate>, String> {
    let country = timezone_lookup(client).ok().flatten().and_then(|(_, cc)| cc);
    let mut query = vec![("postalcode", q.to_string()), ("format", "jsonv2".into()), ("addressdetails", "1".into()), ("limit", "6".into())];
    if let Some(cc) = &country {
        query.push(("countrycodes", cc.to_lowercase()));
    }
    let mut found: Vec<Candidate> = get_json(client, POSTCODE_URL, &query, "the postcode lookup (OpenStreetMap)")
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|r| postcode_candidate(r, q))
        .collect();
    if found.is_empty() {
        let results = geocode_results(client, q, 20, country.as_deref())?;
        let exact = |r: &&Value| r["postcodes"].as_array().map_or(false, |p| p.iter().any(|x| x.as_str() == Some(q)));
        found = results.iter().filter(exact).filter_map(to_candidate).collect();
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|c| seen.insert(c.name.clone()));
    found.truncate(6);
    Ok(found)
}

/// One OpenStreetMap postcode result -> "Sydney, New South Wales" / "Sydney 2000, New South Wales, Australia".
fn postcode_candidate(r: &Value, postcode: &str) -> Option<Candidate> {
    let lat = r["lat"].as_str()?.parse().ok()?;
    let lon = r["lon"].as_str()?.parse().ok()?;
    let a = &r["address"];
    let part = |k: &str| a[k].as_str().filter(|s| !s.is_empty());
    let place = ["suburb", "town", "city", "village", "hamlet", "municipality"].iter().find_map(|k| part(k))?;
    let state = part("state");
    let name = [Some(place), state].into_iter().flatten().collect::<Vec<_>>().join(", ");
    let label = [Some(format!("{} {}", place, postcode)), state.map(str::to_string), part("country").map(str::to_string)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    valid_coordinates(lat, lon).then_some(Candidate { name, label, latitude: lat, longitude: lon })
}

/// The best match for a place name in the config file (cached).
fn geocode(client: &Client, place: &str) -> Result<Location, String> {
    let key = format!("place:{}", place.to_lowercase());
    if let Some((l, _)) = load_cached(&key) {
        return Ok(l);
    }
    let c = search(client, place)?
        .into_iter()
        .next()
        .ok_or_else(|| format!("no place called {:?} was found; try a nearby suburb or town, or \"<latitude>,<longitude>\"", place))?;
    let l = Location { name: c.name, latitude: c.latitude, longitude: c.longitude, source: String::new() };
    save_cached(&key, &l, None);
    Ok(l)
}

/// The system time zone name, e.g. "Australia/Sydney".
fn system_timezone() -> Option<String> {
    let clean = |s: &str| Some(s.trim().trim_start_matches(':').to_string()).filter(|s| s.contains('/'));
    if let Ok(tz) = std::env::var("TZ") {
        if let Some(tz) = clean(&tz) {
            return Some(tz);
        }
    }
    if let Some(tz) = fs::read_to_string("/etc/timezone").ok().as_deref().and_then(clean) {
        return Some(tz);
    }
    // /etc/localtime -> /usr/share/zoneinfo/Australia/Sydney (Linux, macOS)
    let target = fs::read_link("/etc/localtime").ok()?;
    let t = target.to_string_lossy();
    clean(&t[t.find("zoneinfo/")? + "zoneinfo/".len()..])
}

/// "Australia/Sydney" -> "Sydney"; None for zones that aren't a city ("Etc/UTC").
fn timezone_city(tz: &str) -> Option<String> {
    if tz.starts_with("Etc/") || !tz.contains('/') {
        return None;
    }
    Some(tz.rsplit('/').next()?.replace('_', " "))
}

/// The country of the system time zone (e.g. "AU"), via its city. Used to rank place matches.
fn timezone_lookup(client: &Client) -> Result<Option<(String, Option<String>)>, String> {
    let Some(tz) = system_timezone() else { return Ok(None) };
    let Some(city) = timezone_city(&tz) else { return Ok(None) };
    let key = format!("tz:{}", tz);
    if let Some((l, cc)) = load_cached(&key) {
        return Ok(Some((l.name, cc)));
    }
    let results = geocode_results(client, &city, 10, None)?;
    let Some(r) = results.iter().find(|r| r.get("timezone").and_then(Value::as_str) == Some(tz.as_str())) else { return Ok(None) };
    let cc = r.get("country_code").and_then(Value::as_str).map(str::to_string);
    let l = Location { name: city.clone(), latitude: 0.0, longitude: 0.0, source: String::new() };
    save_cached(&key, &l, cc.clone());
    Ok(Some((city, cc)))
}

/// Where to get the weather for.
pub fn location(client: &Client) -> Result<Location, WeatherError> {
    match location_offline() {
        Some(result) => result,
        // A place name from the config file that hasn't been looked up yet (cached after).
        None => match setting().0 {
            Setting::Place(p) => {
                let mut l = geocode(client, &p)?;
                l.source = "config".into();
                Ok(l)
            }
            _ => unreachable!("location_offline handles every other setting"),
        },
    }
}

/// The location if it's known without going online: a saved choice, coordinates, or a place
/// name looked up before. None = it needs a lookup (call `location`).
pub fn location_offline() -> Option<Result<Location, WeatherError>> {
    let config = |mut l: Location| {
        l.source = "config".into();
        Some(Ok(l))
    };
    match setting().0 {
        Setting::Off => Some(Err(WeatherError::other("weather is turned off (weather_location = \"off\")"))),
        Setting::Coordinates(lat, lon) => {
            config(Location { name: format!("{:.2}, {:.2}", lat, lon), latitude: lat, longitude: lon, source: String::new() })
        }
        Setting::Place(p) => config(load_cached(&format!("place:{}", p.to_lowercase()))?.0),
        Setting::Unset => Some(load_saved().ok_or_else(|| WeatherError {
            message: "no weather location is set yet. Run `izone weather set-location <suburb or town>`, or set it in the web UI".into(),
            needs_location: true,
        })),
    }
}

/// Is weather turned off in the env var / config file?
pub fn turned_off() -> bool {
    matches!(setting().0, Setting::Off)
}

// ----------------------------------------------------------------------------
// Forecast
// ----------------------------------------------------------------------------

pub fn fetch(client: &Client) -> Result<Weather, WeatherError> {
    let location = location(client)?;
    forecast(client, location)
}

/// The forecast for a location (one request to Open-Meteo).
pub fn forecast(client: &Client, location: Location) -> Result<Weather, WeatherError> {
    let query = [
        ("latitude", location.latitude.to_string()),
        ("longitude", location.longitude.to_string()),
        ("current", "temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,uv_index,wind_speed_10m,is_day".into()),
        ("hourly", "temperature_2m,weather_code,precipitation_probability,uv_index,is_day".into()),
        ("daily", "weather_code,temperature_2m_max,temperature_2m_min,uv_index_max,precipitation_probability_max,sunrise,sunset".into()),
        ("timezone", "auto".into()),
        ("forecast_days", "3".into()),
        ("forecast_hours", HOURS.to_string()),
    ];
    let v = get_json(client, FORECAST_URL, &query, "the weather service (Open-Meteo)")?;
    Ok(parse_forecast(&v, location)?)
}

fn parse_forecast(v: &Value, location: Location) -> Result<Weather, String> {
    let bad = |what: &str| format!("unexpected reply from the weather service (missing {})", what);
    let c = v.get("current").ok_or_else(|| bad("current"))?;
    let f = |obj: &Value, k: &str| obj.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let s = |obj: &Value, k: &str| obj.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let code = |obj: &Value, k: &str| obj.get(k).and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
    let cur_code = code(c, "weather_code");
    let current = Current {
        time: s(c, "time"),
        temp: f(c, "temperature_2m"),
        feels_like: f(c, "apparent_temperature"),
        humidity: f(c, "relative_humidity_2m"),
        wind_kmh: f(c, "wind_speed_10m"),
        uv: f(c, "uv_index"),
        uv_label: uv_label(f(c, "uv_index")),
        code: cur_code,
        desc: describe(cur_code),
        is_day: f(c, "is_day") >= 1.0,
    };

    // Column-wise arrays -> rows.
    let col = |obj: &Value, k: &str| obj.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let h = v.get("hourly").ok_or_else(|| bad("hourly"))?;
    let (ht, htemp, hcode, hrain, huv, hday) =
        (col(h, "time"), col(h, "temperature_2m"), col(h, "weather_code"), col(h, "precipitation_probability"), col(h, "uv_index"), col(h, "is_day"));
    let num = |a: &[Value], i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(0.0);
    let hourly = (0..ht.len())
        .map(|i| {
            let cd = num(&hcode, i) as u8;
            Hour {
                time: ht[i].as_str().unwrap_or("").to_string(),
                temp: num(&htemp, i),
                rain_chance: num(&hrain, i),
                uv: num(&huv, i),
                code: cd,
                desc: describe(cd),
                is_day: num(&hday, i) >= 1.0,
            }
        })
        .collect();

    let d = v.get("daily").ok_or_else(|| bad("daily"))?;
    let (dt, dcode, dmax, dmin, duv, drain, rise, set) = (
        col(d, "time"),
        col(d, "weather_code"),
        col(d, "temperature_2m_max"),
        col(d, "temperature_2m_min"),
        col(d, "uv_index_max"),
        col(d, "precipitation_probability_max"),
        col(d, "sunrise"),
        col(d, "sunset"),
    );
    let text = |a: &[Value], i: usize| a.get(i).and_then(Value::as_str).unwrap_or("").to_string();
    let daily = (0..dt.len())
        .map(|i| {
            let cd = num(&dcode, i) as u8;
            Day {
                date: text(&dt, i),
                min: num(&dmin, i),
                max: num(&dmax, i),
                rain_chance: num(&drain, i),
                uv_max: num(&duv, i),
                uv_label: uv_label(num(&duv, i)),
                code: cd,
                desc: describe(cd),
                sunrise: text(&rise, i),
                sunset: text(&set, i),
            }
        })
        .collect();

    Ok(Weather { location, timezone: v.get("timezone").and_then(Value::as_str).unwrap_or("").to_string(), current, hourly, daily })
}

/// WHO UV index categories.
pub fn uv_label(uv: f64) -> &'static str {
    match uv.round() as i64 {
        i64::MIN..=2 => "Low",
        3..=5 => "Moderate",
        6..=7 => "High",
        8..=10 => "Very high",
        _ => "Extreme",
    }
}

/// WMO weather interpretation codes (as used by Open-Meteo).
pub fn describe(code: u8) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly clear",
        2 => "Partly cloudy",
        3 => "Cloudy",
        45 | 48 => "Fog",
        51 | 53 | 55 => "Drizzle",
        56 | 57 => "Freezing drizzle",
        61 => "Light rain",
        63 => "Rain",
        65 => "Heavy rain",
        66 | 67 => "Freezing rain",
        71 | 73 | 75 | 77 => "Snow",
        80 | 81 => "Showers",
        82 => "Heavy showers",
        85 | 86 => "Snow showers",
        95 => "Thunderstorm",
        96 | 99 => "Thunderstorm, hail",
        _ => "Unknown",
    }
}

// ----------------------------------------------------------------------------
// CLI: `izone weather`
// ----------------------------------------------------------------------------

/// "2026-12-05T15:00" -> "3pm"
pub fn hour_label(t: &str) -> String {
    let h: u32 = t.get(11..13).and_then(|s| s.parse().ok()).unwrap_or(0);
    match h {
        0 => "12am".into(),
        12 => "12pm".into(),
        1..=11 => format!("{}am", h),
        _ => format!("{}pm", h - 12),
    }
}

/// "2026-12-05T05:37" -> "5:37am"
fn clock_label(t: &str) -> String {
    let h: u32 = t.get(11..13).and_then(|s| s.parse().ok()).unwrap_or(0);
    let m = t.get(14..16).unwrap_or("00");
    let (h12, ap) = match h {
        0 => (12, "am"),
        1..=11 => (h, "am"),
        12 => (12, "pm"),
        _ => (h - 12, "pm"),
    };
    format!("{}:{}{}", h12, m, ap)
}

/// Weekday name for a "YYYY-MM-DD" date (Sakamoto's algorithm).
fn weekday(date: &str) -> &'static str {
    let p = |a: usize, b: usize| date.get(a..b).and_then(|s| s.parse::<i32>().ok());
    let (Some(mut y), Some(m), Some(d)) = (p(0, 4), p(5, 7), p(8, 10)) else { return "" };
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    if !(1..=12).contains(&m) {
        return "";
    }
    if m < 3 {
        y -= 1;
    }
    let w = (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d).rem_euclid(7);
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"][w as usize]
}

pub fn day_label(i: usize, date: &str) -> String {
    match i {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        _ => weekday(date).to_string(),
    }
}

/// UV text coloured by the UV index (green low ... magenta extreme).
fn uv_colored(text: &str, uv: f64) -> colored::ColoredString {
    use colored::Colorize;
    match uv.round() as i64 {
        i64::MIN..=2 => text.green(),
        3..=5 => text.yellow(),
        6..=7 => text.truecolor(255, 140, 0),
        8..=10 => text.red(),
        _ => text.magenta(),
    }
}

/// Upcoming hours shown by `izone weather` (default) and `izone status`.
pub const DEFAULT_HOURS: usize = 6;

/// The weather under `izone status`: the same as `izone weather`. Only when the location is known
/// without a lookup (saved, coordinates, or a place looked up before), with a short time limit;
/// one line if the weather service doesn't answer in time. Nothing at all when no location is set
/// or weather is off.
pub fn status_section() {
    use colored::Colorize;
    let Some(Ok(location)) = location_offline() else { return };
    let quick = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| Client::new());
    match forecast(&quick, location) {
        Ok(w) => print_weather(&w, DEFAULT_HOURS),
        Err(e) => eprintln!("{} {}", "Weather:".yellow(), e.message),
    }
}

pub fn show(client: &Client, hours: usize) {
    use colored::Colorize;
    let w = match fetch(client) {
        Ok(w) => w,
        Err(e) if e.needs_location => {
            eprintln!("The weather location isn't set yet. Run `izone setup`, or: izone weather set-location <suburb or town>");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("{}", format!("Error: {}", e.message).red());
            std::process::exit(1);
        }
    };
    print_weather(&w, hours);
}

/// Print the weather (`izone weather`, and under `izone status`); raw data with -v.
fn print_weather(w: &Weather, hours: usize) {
    use colored::Colorize;
    if unsafe { constants::VERBOSE } {
        println!("{}", serde_json::to_string_pretty(w).unwrap_or_default());
        return;
    }
    let uv_colored = |uv: f64, label: &str| uv_colored(&format!("UV {:.0} {}", uv, label), uv);
    let c = &w.current;
    println!("{} {}", "Weather for".bold(), w.location.name.bold());
    println!(
        "{:<10}{} {}  feels {:.0}°  {}  humidity {:.0}%  wind {:.0} km/h",
        "Now".bold(),
        format!("{:.1}°C", c.temp).bold(),
        c.desc,
        c.feels_like,
        uv_colored(c.uv, c.uv_label),
        c.humidity,
        c.wind_kmh
    );
    let next: Vec<String> = w
        .hourly
        .iter()
        .skip(1) // the first entry is the current hour
        .take(hours)
        .map(|h| {
            let rain = if h.rain_chance >= 20.0 { format!(" {:.0}%", h.rain_chance).blue().to_string() } else { String::new() };
            format!("{} {:.0}°{}", hour_label(&h.time).dimmed(), h.temp, rain)
        })
        .collect();
    if !next.is_empty() {
        println!("{:<10}{}", format!("Next {}h", next.len()).bold(), next.join("  "));
    }
    for (i, d) in w.daily.iter().enumerate().take(2) {
        println!(
            "{:<10}{:<16}{:.0}–{:.0}°C  {}  rain {:.0}%  sun {}–{}",
            day_label(i, &d.date).bold(),
            d.desc,
            d.min,
            d.max,
            uv_colored(d.uv_max, d.uv_label),
            d.rain_chance,
            clock_label(&d.sunrise),
            clock_label(&d.sunset)
        );
    }
    println!("{}", "Weather data by Open-Meteo.com".dimmed());
}

/// Setup step: ask for the weather location (Enter keeps the current one, or skips), then pick
/// from the closest matches.
pub(crate) fn setup_step(client: &Client) {
    use colored::Colorize;
    if turned_off() {
        eprintln!("{} Weather: {}", "•".cyan(), "turned off (weather_location = \"off\")".dimmed());
        return;
    }
    if let Some(from) = location_locked_by() {
        eprintln!("{} Weather location: {}", "•".cyan(), format!("set by {}", from).dimmed());
        return;
    }
    let current = load_saved();
    loop {
        let question = match &current {
            Some(l) => format!("Weather location [{}] (Enter to keep): ", l.name),
            None => "Weather location, suburb or town (Enter to skip): ".to_string(),
        };
        let q = crate::constants::ask(&question);
        if q.is_empty() {
            match &current {
                Some(l) => eprintln!("{} Weather location: {}", "✓".green(), l.name.bold()),
                None => eprintln!("{} Weather location: skipped. Set it later with `izone setup` or `izone weather set-location`.", "•".cyan()),
            }
            return;
        }
        match crate::progress::spin(&format!("Looking up {}…", q), || search(client, &q)) {
            Ok(matches) if !matches.is_empty() => {
                let Some(pick) = pick_match(&matches) else {
                    eprintln!("{} Weather location: not changed.", "•".cyan());
                    return;
                };
                let c = &matches[pick];
                match save_choice(c.latitude, c.longitude, &c.name) {
                    Ok(_) => eprintln!("{} Weather location: {}", "✓".green(), c.label.bold()),
                    Err(e) => eprintln!("{} Couldn't save the weather location: {}", "✗".yellow(), e),
                }
                return;
            }
            Ok(_) => eprintln!("{} {}.", "✗".yellow(), {
                let m = not_found(&q);
                let mut c = m.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
            }),
            Err(e) => eprintln!("{} {}", "✗".yellow(), e),
        }
    }
}

/// Show the matches and let the person pick (the only match, or the first, without a terminal).
fn pick_match(matches: &[Candidate]) -> Option<usize> {
    if matches.len() == 1 || !crate::progress::interactive() {
        return Some(0);
    }
    let labels: Vec<String> = matches.iter().map(|c| c.label.clone()).collect();
    crate::setup::choose("Closest matches:", &labels)
}

/// `izone weather set-location <place | lat,lon>`: in a terminal, pick from the matches;
/// otherwise the best match is saved.
pub fn cli_set_location(client: &Client, input: &str) {
    use colored::Colorize;
    let fail = |e: String| -> ! {
        eprintln!("{}", format!("Error: {}", e).red());
        std::process::exit(1);
    };
    if let Some(from) = location_locked_by() {
        eprintln!("{}", format!("Note: the location is set in {}, which takes priority over a saved one.", from).yellow());
    }
    let matches = search(client, input).unwrap_or_else(|e| fail(e));
    if matches.is_empty() {
        fail(not_found(input));
    }
    let Some(pick) = pick_match(&matches) else {
        eprintln!("Cancelled. The weather location wasn't changed.");
        std::process::exit(1);
    };
    let c = &matches[pick];
    match save_choice(c.latitude, c.longitude, &c.name) {
        Ok(_) => println!("{} Weather location saved: {}", "✓".green(), c.label),
        Err(e) => fail(e),
    }
}

/// `izone weather clear-location`
pub fn cli_clear_location() {
    use colored::Colorize;
    match clear_saved() {
        Ok(true) => println!("{} Saved weather location removed.", "✓".green()),
        Ok(false) => println!("No weather location was saved."),
        Err(e) => {
            eprintln!("{}", format!("Error: {}", e).red());
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse() {
        assert!(matches!(parse_setting(""), Setting::Unset));
        assert!(matches!(parse_setting(" Auto "), Setting::Unset));
        assert!(matches!(parse_setting("off"), Setting::Off));
        assert!(matches!(parse_setting("-33.87, 151.21"), Setting::Coordinates(a, b) if a == -33.87 && b == 151.21));
        assert!(matches!(parse_setting("Sydney"), Setting::Place(p) if p == "Sydney"));
        assert!(matches!(parse_setting("Sydney, NSW"), Setting::Place(_)));
        assert!(matches!(parse_setting("95,10"), Setting::Place(_)), "out-of-range latitude is not coordinates");
        assert!(matches!(parse_setting("NaN,10"), Setting::Place(_)));
    }

    #[test]
    fn timezone_cities() {
        assert_eq!(timezone_city("Australia/Sydney").as_deref(), Some("Sydney"));
        assert_eq!(timezone_city("America/New_York").as_deref(), Some("New York"));
        assert_eq!(timezone_city("America/Argentina/Buenos_Aires").as_deref(), Some("Buenos Aires"));
        assert_eq!(timezone_city("Etc/UTC"), None);
        assert_eq!(timezone_city("UTC"), None);
        assert_eq!(round2(-33.868812), -33.87);
        assert_eq!(round2(151.209312), 151.21);
    }

    #[test]
    fn ranks_local_places_first() {
        let rows = |v: Value| v.as_array().unwrap().clone();
        let r = rows(serde_json::json!([
            {"id": 1, "name": "Springfield", "timezone": "America/Chicago", "country_code": "US", "population": 114000},
            {"id": 2, "name": "Springfield", "timezone": "Australia/Brisbane", "country_code": "AU", "population": 6705},
            {"id": 3, "name": "Springfield", "timezone": "Australia/Sydney", "country_code": "AU"},
            {"id": 4, "name": "Springfield", "timezone": "Australia/Sydney", "country_code": "AU", "population": 1200},
            {"id": 5, "name": "Springfield Park", "timezone": "Australia/Sydney", "country_code": "AU", "population": 999999},
            {"id": 4, "name": "Springfield", "timezone": "Australia/Sydney", "country_code": "AU", "population": 1200}
        ]));
        let ids = |v: Vec<Value>| v.iter().map(|r| r["id"].as_u64().unwrap()).collect::<Vec<_>>();
        assert_eq!(ids(rank(r.clone(), "springfield", Some("Australia/Sydney"), Some("AU"))), vec![4, 3, 2, 1, 5], "duplicates dropped");
        assert_eq!(ids(rank(r, "springfield", None, None)), vec![1, 2, 4, 3, 5], "no time zone: biggest exact match");
        let ties = rows(serde_json::json!([{"id": 7, "name": "A"}, {"id": 8, "name": "A"}]));
        assert_eq!(ids(rank(ties, "A", None, None)), vec![7, 8], "ties keep geocoder order");
    }

    #[test]
    fn private_files() {
        let dir = std::env::temp_dir().join(format!("izone-wx-test-{}", std::process::id()));
        let path = dir.join("sub").join("weather-location.json");
        write_private(&path, "one").unwrap();
        write_private(&path, "two").unwrap(); // replaces
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let leftovers = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1, "no temp files left behind");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn postcodes() {
        assert!(is_postcode("2000") && is_postcode("90210") && is_postcode("10115"));
        assert!(!is_postcode("21") && !is_postcode("Springfield") && !is_postcode("2000a") && !is_postcode("1234567"));
        let r = serde_json::json!({"lat": "-33.8688", "lon": "151.2093",
            "address": {"postcode": "2000", "suburb": "Sydney", "city": "Sydney", "state": "New South Wales", "country": "Australia"}});
        let c = postcode_candidate(&r, "2000").unwrap();
        assert_eq!(c.name, "Sydney, New South Wales");
        assert_eq!(c.label, "Sydney 2000, New South Wales, Australia");
        assert!((c.latitude + 33.87).abs() < 0.01);
        assert!(postcode_candidate(&serde_json::json!({"lat": "x", "lon": "1", "address": {"suburb": "A"}}), "1").is_none());
    }

    #[test]
    fn candidate_labels() {
        let c = to_candidate(&serde_json::json!({"name": "Springfield", "admin2": "Ipswich", "admin1": "Queensland",
            "country": "Australia", "latitude": -27.65, "longitude": 152.92})).unwrap();
        assert_eq!(c.name, "Springfield, Queensland");
        assert_eq!(c.label, "Springfield, Ipswich, Queensland, Australia");
        let c = to_candidate(&serde_json::json!({"name": "Sydney", "admin2": "Sydney", "admin1": "New South Wales",
            "latitude": -33.87, "longitude": 151.21})).unwrap();
        assert_eq!(c.label, "Sydney, New South Wales", "repeated parts are skipped");
    }

    #[test]
    fn labels() {
        assert_eq!(hour_label("2026-12-05T00:00"), "12am");
        assert_eq!(hour_label("2026-12-05T09:00"), "9am");
        assert_eq!(hour_label("2026-12-05T12:00"), "12pm");
        assert_eq!(hour_label("2026-12-05T15:00"), "3pm");
        assert_eq!(clock_label("2026-12-05T19:54"), "7:54pm");
        assert_eq!(weekday("2026-12-05"), "Saturday");
        assert_eq!(weekday("2024-02-29"), "Thursday");
        assert_eq!(uv_label(2.4), "Low");
        assert_eq!(uv_label(9.3), "Very high");
        assert_eq!(uv_label(11.0), "Extreme");
    }

    #[test]
    fn parses_open_meteo_reply() {
        let v: Value = serde_json::json!({
            "timezone": "Australia/Sydney",
            "current": {"time": "2026-12-05T15:00", "temperature_2m": 24.1, "apparent_temperature": 23.0,
                        "relative_humidity_2m": 60, "weather_code": 2, "uv_index": 8.6, "wind_speed_10m": 14.2, "is_day": 1},
            "hourly": {"time": ["2026-12-05T15:00", "2026-12-05T16:00"], "temperature_2m": [24.1, 23.5],
                       "weather_code": [2, 80], "precipitation_probability": [10, 45], "uv_index": [8.6, 6.0], "is_day": [1, 1]},
            "daily": {"time": ["2026-12-05", "2026-12-06"], "weather_code": [2, 63], "temperature_2m_max": [26.6, 28.3],
                      "temperature_2m_min": [20.2, 20.3], "uv_index_max": [9.3, 9.4], "precipitation_probability_max": [10, 70],
                      "sunrise": ["2026-12-05T05:37", "2026-12-06T05:37"], "sunset": ["2026-12-05T19:54", "2026-12-06T19:55"]}
        });
        let loc = Location { name: "Test".into(), latitude: 0.0, longitude: 0.0, source: "coordinates".into() };
        let w = parse_forecast(&v, loc).unwrap();
        assert_eq!(w.current.desc, "Partly cloudy");
        assert_eq!(w.current.uv_label, "Very high");
        assert_eq!(w.hourly.len(), 2);
        assert_eq!(w.hourly[1].desc, "Showers");
        assert_eq!(w.hourly[1].rain_chance, 45.0);
        assert_eq!(w.daily[1].desc, "Rain");
        assert_eq!(w.daily[1].max, 28.3);
        assert!(parse_forecast(&serde_json::json!({}), w.location.clone()).is_err());
    }
}

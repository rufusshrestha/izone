// izone/src/history.rs
//
// The last 30 minutes of readings, kept in memory by `izone web`, for trends ("is this zone
// warming or cooling, and how fast?") that the automation will use. It doesn't depend on the
// metrics database, so it keeps working if that's down or turned off.

use std::collections::{BTreeMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// How far back readings are kept.
pub const KEEP_SECONDS: f64 = 30.0 * 60.0;
/// A trend needs at least this many readings...
const TREND_MIN_POINTS: usize = 3;
/// ...spread over at least this long.
const TREND_MIN_SPAN_SECONDS: f64 = 5.0 * 60.0;

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// One series of (unix seconds, value), oldest first, trimmed to the last 30 minutes.
#[derive(Default, Debug, Clone, Serialize)]
pub struct Series(VecDeque<(f64, f64)>);

impl Series {
    pub fn push(&mut self, at: f64, value: f64) {
        if !value.is_finite() {
            return;
        }
        // Readings arrive in order; ignore any that would go back in time.
        if self.0.back().map_or(false, |(t, _)| at < *t) {
            return;
        }
        self.0.push_back((at, value));
        while self.0.front().map_or(false, |(t, _)| at - *t > KEEP_SECONDS) {
            self.0.pop_front();
        }
    }

    /// Add readings from elsewhere (e.g. the metrics database at startup), in any order, among
    /// those already here: sorted by time, a reading at a time already present is skipped, and
    /// the series is trimmed to the last 30 minutes.
    pub fn merge(&mut self, points: impl IntoIterator<Item = (f64, f64)>) {
        let mut all: Vec<(f64, f64)> = self.0.drain(..).chain(points.into_iter().filter(|(t, v)| t.is_finite() && v.is_finite())).collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        all.dedup_by(|b, a| b.0 == a.0);
        if let Some(&(end, _)) = all.last() {
            all.retain(|(t, _)| end - *t <= KEEP_SECONDS);
        }
        self.0 = all.into();
    }

    pub fn latest(&self) -> Option<f64> {
        self.0.back().map(|(_, v)| *v)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Change per hour over the last `window` seconds (least-squares slope), or None if there
    /// aren't enough readings over a long enough span to say.
    pub fn trend_per_hour(&self, window: f64) -> Option<f64> {
        let end = self.0.back()?.0;
        let pts: Vec<(f64, f64)> = self.0.iter().filter(|(t, _)| end - *t <= window).copied().collect();
        if pts.len() < TREND_MIN_POINTS || pts.last()?.0 - pts.first()?.0 < TREND_MIN_SPAN_SECONDS {
            return None;
        }
        let n = pts.len() as f64;
        let t0 = pts[0].0;
        let (sx, sy) = pts.iter().fold((0.0, 0.0), |(a, b), (t, v)| (a + (t - t0), b + v));
        let (mx, my) = (sx / n, sy / n);
        let (num, den) = pts.iter().fold((0.0, 0.0), |(a, b), (t, v)| {
            let dx = (t - t0) - mx;
            (a + dx * (v - my), b + dx * dx)
        });
        (den > 0.0).then(|| num / den * 3600.0)
    }
}

/// Everything kept, by what it measures.
#[derive(Default, Debug, Serialize)]
pub struct History {
    /// The controller's temperature (°C) and setpoint, and whether the AC is on (1/0).
    pub system_temp: Series,
    pub system_setpoint: Series,
    pub system_on: Series,
    /// Each zone's temperature (°C), by zone number.
    pub zone_temp: BTreeMap<u8, Series>,
    /// Solar (W): production, home use, grid (+ importing / − exporting).
    pub pv: Series,
    pub load: Series,
    pub grid: Series,
    /// Outside temperature (°C).
    pub outside: Series,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(points: &[(f64, f64)]) -> Series {
        let mut s = Series::default();
        for (t, v) in points {
            s.push(*t, *v);
        }
        s
    }

    #[test]
    fn keeps_thirty_minutes() {
        let mut s = Series::default();
        for i in 0..=40 {
            s.push(i as f64 * 60.0, i as f64);
        }
        assert_eq!(s.len(), 31, "minutes 10..=40");
        assert_eq!(s.latest(), Some(40.0));
        s.push(10.0, 99.0);
        assert_eq!(s.latest(), Some(40.0), "older readings are ignored");
        s.push(2500.0, f64::NAN);
        assert_eq!(s.latest(), Some(40.0), "non-numbers are ignored");
    }

    #[test]
    fn merges_older_readings() {
        // Live readings at minutes 20..=25 arrived first; the database adds minutes 0..=24.
        let mut s = series(&(20..=25).map(|m| (m as f64 * 60.0, 20.0)).collect::<Vec<_>>());
        s.merge((0..=24).map(|m| (m as f64 * 60.0, 10.0)).chain([(f64::NAN, 1.0)]));
        assert_eq!(s.len(), 26, "minutes 0..=25, the overlap (20..=24) counted once");
        assert_eq!(s.latest(), Some(20.0), "the newest reading stays the latest");
        assert_eq!(s.0.front().copied(), Some((0.0, 10.0)));
        // Readings older than 30 minutes before the newest are dropped.
        s.merge([(-3600.0, 5.0)]);
        assert_eq!(s.len(), 26);
        // Live readings keep arriving after a merge.
        s.push(26.0 * 60.0, 21.0);
        assert_eq!(s.latest(), Some(21.0));
    }

    #[test]
    fn trends() {
        // Cooling 1 °C every 10 minutes = -6 °C/h, one reading a minute for 15 minutes.
        let cooling = series(&(0..=15).map(|m| (m as f64 * 60.0, 25.0 - m as f64 / 10.0)).collect::<Vec<_>>());
        let t = cooling.trend_per_hour(15.0 * 60.0).unwrap();
        assert!((t + 6.0).abs() < 1e-9, "got {}", t);
        let flat = series(&(0..=15).map(|m| (m as f64 * 60.0, 23.0)).collect::<Vec<_>>());
        assert_eq!(flat.trend_per_hour(900.0), Some(0.0));
        // Not enough to say: two readings, or a span under 5 minutes.
        assert_eq!(series(&[(0.0, 20.0), (600.0, 21.0)]).trend_per_hour(900.0), None);
        assert_eq!(series(&[(0.0, 20.0), (60.0, 21.0), (120.0, 22.0)]).trend_per_hour(900.0), None);
        // Only the window counts: an old jump outside it doesn't affect the trend.
        let mut s = series(&[(0.0, 10.0)]);
        for m in 15..=30 {
            s.push(m as f64 * 60.0, 22.0);
        }
        assert_eq!(s.trend_per_hour(15.0 * 60.0), Some(0.0));
    }
}

//! Places every stop of a route on the map, including stops with no known location.
//!
//! A route is: origin node -> hop 1 -> ... -> hop n -> home (the listening node).
//! Stops without a location ("black boxes") get a stand-in position so the route can still be
//! drawn in order:
//!   * between two known stops: spaced evenly on the straight line between them
//!   * before the first known stop (only possible when the origin itself has no location):
//!     continued outward, away from home, along the line through the first known stops
//!
//! Stand-in positions are flagged `placed: true`; they are schematic, not real locations.
//! Pure function, no map or DOM dependencies.

const KM_PER_DEG_LAT: f64 = 111.32;
const MIN_STEP_KM: f64 = 3.0;
const MAX_STEP_KM: f64 = 25.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopKind {
    Origin,
    Hop,
    Home,
}

impl StopKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StopKind::Origin => "origin",
            StopKind::Hop => "hop",
            StopKind::Home => "home",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    pub kind: StopKind,
    /// Hop number (1-based); 0 for origin and home.
    pub n: usize,
    pub label: String,
    pub sub: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub placed: bool,
}

fn km_between(a: (f64, f64), b: (f64, f64)) -> f64 {
    // (lat, lon)
    let kx = KM_PER_DEG_LAT * (((a.0 + b.0) / 2.0) * (std::f64::consts::PI / 180.0)).cos();
    ((b.1 - a.1) * kx).hypot((b.0 - a.0) * KM_PER_DEG_LAT)
}

/// Origin first, home last. Returns the stops with lat/lon filled and `placed` set where invented.
pub fn layout_route(stops: &[Stop]) -> Vec<Stop> {
    let mut out: Vec<Stop> = stops
        .iter()
        .map(|s| Stop { placed: s.lat.is_none() || s.lon.is_none(), ..s.clone() })
        .collect();
    let known: Vec<usize> = out.iter().enumerate().filter(|(_, s)| !s.placed).map(|(i, _)| i).collect();
    if known.is_empty() {
        return out; // nothing to anchor on; the caller shows the list only
    }
    let ll = |s: &Stop| (s.lat.unwrap(), s.lon.unwrap());

    // Runs between two known stops: even spacing on the straight line.
    for k in 0..known.len().saturating_sub(1) {
        let (i, j) = (known[k], known[k + 1]);
        let (a, b) = (ll(&out[i]), ll(&out[j]));
        for m in i + 1..j {
            let t = (m - i) as f64 / (j - i) as f64;
            out[m].lat = Some(a.0 + (b.0 - a.0) * t);
            out[m].lon = Some(a.1 + (b.1 - a.1) * t);
        }
    }

    // Leading run (origin has no location): continue outward from the first known stop.
    let first = known[0];
    if first > 0 {
        let a = ll(&out[first]);
        let (mut d_lat, mut d_lon, step_km);
        if known.len() > 1 {
            let b = ll(&out[known[1]]); // the next known stop, nearer home
            let span = km_between(a, b);
            step_km = MAX_STEP_KM.min(MIN_STEP_KM.max(span / (known[1] - first) as f64));
            d_lat = a.0 - b.0;
            d_lon = a.1 - b.1;
            if span < 1e-6 {
                // two known stops on top of each other: go north
                d_lat = 1.0;
                d_lon = 0.0;
            }
        } else {
            // Only home is known: draw the chain due north of it.
            step_km = 8.0;
            d_lat = 1.0;
            d_lon = 0.0;
        }
        // Unit vector in km space, then convert one step to degrees.
        let kx = KM_PER_DEG_LAT * (a.0 * (std::f64::consts::PI / 180.0)).cos();
        let mut len = (d_lon * kx).hypot(d_lat * KM_PER_DEG_LAT);
        if len == 0.0 || len.is_nan() {
            len = 1.0;
        }
        let step_lat = ((d_lat * KM_PER_DEG_LAT) / len) * (step_km / KM_PER_DEG_LAT);
        let step_lon = ((d_lon * kx) / len) * (step_km / kx);
        for (n, m) in (0..first).rev().enumerate() {
            let n = (n + 1) as f64;
            out[m].lat = Some(a.0 + step_lat * n);
            out[m].lon = Some(a.1 + step_lon * n);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(kind: StopKind, ll: Option<(f64, f64)>) -> Stop {
        Stop { kind, n: 0, label: String::new(), sub: String::new(), lat: ll.map(|x| x.0), lon: ll.map(|x| x.1), placed: false }
    }

    #[test]
    fn all_known_is_unchanged() {
        let s = vec![stop(StopKind::Origin, Some((42.0, -72.0))), stop(StopKind::Home, Some((41.0, -73.0)))];
        let out = layout_route(&s);
        assert!(out.iter().all(|x| !x.placed));
        assert_eq!(out[0].lat, Some(42.0));
    }

    #[test]
    fn gap_between_known_is_even() {
        let s = vec![
            stop(StopKind::Origin, Some((42.0, -72.0))),
            stop(StopKind::Hop, None),
            stop(StopKind::Hop, None),
            stop(StopKind::Home, Some((41.0, -75.0))),
        ];
        let out = layout_route(&s);
        assert!(out[1].placed && out[2].placed);
        assert!((out[1].lat.unwrap() - (42.0 - 1.0 / 3.0)).abs() < 1e-9);
        assert!((out[2].lon.unwrap() - (-74.0)).abs() < 1e-9);
    }

    #[test]
    fn only_home_known_goes_north_8km() {
        let s = vec![stop(StopKind::Origin, None), stop(StopKind::Hop, None), stop(StopKind::Home, Some((41.0, -73.0)))];
        let out = layout_route(&s);
        let step = 8.0 / KM_PER_DEG_LAT;
        assert!((out[1].lat.unwrap() - (41.0 + step)).abs() < 1e-9);
        assert!((out[0].lat.unwrap() - (41.0 + 2.0 * step)).abs() < 1e-9);
        assert!((out[0].lon.unwrap() - (-73.0)).abs() < 1e-9);
    }

    #[test]
    fn leading_run_continues_away_from_home() {
        // hop 1 at (42, -73), home due south at (41, -73): the origin goes further north.
        let s = vec![stop(StopKind::Origin, None), stop(StopKind::Hop, Some((42.0, -73.0))), stop(StopKind::Home, Some((41.0, -73.0)))];
        let out = layout_route(&s);
        // span 111.32 km over 1 step, clamped to 25 km.
        assert!((out[0].lat.unwrap() - (42.0 + 25.0 / KM_PER_DEG_LAT)).abs() < 1e-9);
        assert!(out[0].placed && !out[1].placed);
    }

    #[test]
    fn nothing_known_stays_unplaced() {
        let s = vec![stop(StopKind::Origin, None), stop(StopKind::Hop, None)];
        let out = layout_route(&s);
        assert!(out.iter().all(|x| x.placed && x.lat.is_none()));
    }

    #[test]
    fn coincident_known_stops_go_north() {
        let s = vec![stop(StopKind::Origin, None), stop(StopKind::Hop, Some((41.0, -73.0))), stop(StopKind::Home, Some((41.0, -73.0)))];
        let out = layout_route(&s);
        assert!((out[0].lat.unwrap() - (41.0 + 3.0 / KM_PER_DEG_LAT)).abs() < 1e-9);
    }
}

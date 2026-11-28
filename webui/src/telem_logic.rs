//! Telemetry: names, units, number formats, the LiPo charge estimate and chart geometry.
//! Pure functions (no DOM), shared by the Telemetry page and the node card, and unit tested.

use crate::text::{num, to_fixed};

/// Readable names per metric (Cayenne LPP types as MeshCore reports them).
pub fn metric_name(metric: &str) -> String {
    match metric {
        "storage_used" => "Storage used",
        "voltage" => "Voltage",
        "temperature" => "Temperature",
        "humidity" => "Humidity",
        "pressure" => "Air pressure",
        "altitude" => "Altitude",
        "analog_input" => "Analog input",
        "analog_output" => "Analog output",
        "generic" => "Generic sensor",
        "luminosity" => "Light",
        "current" => "Current",
        "power" => "Power",
        "percentage" => "Percentage",
        "concentration" => "Concentration",
        other => return other.replace('_', " "),
    }
    .to_string()
}

/// Channel 1 is the radio itself (MeshCore puts its battery voltage and chip temperature there);
/// channel 0 is what the logger adds (storage); 2+ are attached sensors.
/// `all` is every (channel, metric) shown together, to tell twin sensors apart.
pub fn label(channel: i64, metric: &str, all: &[(i64, &str)]) -> String {
    if channel == 1 && metric == "voltage" {
        return "Battery".into();
    }
    if channel == 1 && metric == "temperature" {
        return "Radio chip temperature".into();
    }
    let base = metric_name(metric);
    let twins = all.iter().filter(|(c, m)| *m == metric && *c > 1).count();
    if twins > 1 {
        format!("{base} (sensor {channel})")
    } else {
        base
    }
}

pub fn is_temp(unit: Option<&str>) -> bool {
    unit == Some("°C")
}

pub fn c_to_f(c: f64) -> f64 {
    (c * 9.0) / 5.0 + 32.0
}

/// The value a chart plots (temperatures in °F).
pub fn plot_value(unit: Option<&str>, v: f64) -> f64 {
    if is_temp(unit) {
        c_to_f(v)
    } else {
        v
    }
}

pub fn plot_unit(unit: Option<&str>) -> String {
    if is_temp(unit) {
        "°F".into()
    } else {
        unit.unwrap_or("").into()
    }
}

pub fn decimals(metric: &str) -> usize {
    match metric {
        "voltage" => 2,
        "current" => 3,
        "pressure" | "humidity" | "temperature" => 1,
        "storage_used" | "altitude" | "generic" => 0,
        _ => 1,
    }
}

/// A reading as text: "4.12 V", "68.5 °F" (or "68.5 °F / 20.3 °C" with `both`), "45.0%".
pub fn fmt(metric: &str, unit: Option<&str>, v: Option<f64>, both: bool) -> String {
    let Some(v) = v else { return "-".into() };
    if is_temp(unit) {
        return if both {
            format!("{} °F / {} °C", to_fixed(c_to_f(v), 1), to_fixed(v, 1))
        } else {
            format!("{} °F", to_fixed(c_to_f(v), 1))
        };
    }
    let u = match unit {
        Some("") | None => String::new(),
        Some("%") => "%".into(),
        Some(u) => format!(" {u}"),
    };
    format!("{}{u}", to_fixed(v, decimals(metric)))
}

/// Rough charge level of a single lithium cell from its voltage (no load). An estimate only.
const LIPO: [(f64, f64); 9] =
    [(3.0, 0.0), (3.3, 5.0), (3.6, 20.0), (3.7, 40.0), (3.8, 60.0), (3.9, 75.0), (4.0, 85.0), (4.1, 91.0), (4.2, 100.0)];

pub fn battery_pct(v: f64) -> i64 {
    if v <= LIPO[0].0 {
        return 0;
    }
    for i in 1..LIPO.len() {
        let (v1, p1) = LIPO[i];
        let (v0, p0) = LIPO[i - 1];
        if v <= v1 {
            return crate::text::js_round(p0 + ((v - v0) / (v1 - v0)) * (p1 - p0)) as i64;
        }
    }
    100
}

// ------------------------------------------------------------------ chart geometry

pub const H: f64 = 150.0;
pub const PAD_L: f64 = 52.0;
pub const PAD_R: f64 = 12.0;
pub const PAD_T: f64 = 10.0;
pub const PAD_B: f64 = 24.0;

/// Width of one chart: the page width minus its padding, split into one or two columns
/// (matching .t-charts in app.css), minus the card's own padding.
pub fn chart_width(client_width: f64, narrow: bool) -> f64 {
    let pad = if narrow { 12.0 } else { 16.0 };
    let inner = client_width - 2.0 * pad;
    let cols = if inner >= 850.0 { 2.0 } else { 1.0 };
    260f64.max(((inner - (cols - 1.0) * 10.0) / cols - 26.0).floor())
}

/// Smallest vertical span per measurement (in the plotted unit), so noise is not blown up.
fn min_span(metric: &str, hi: f64) -> f64 {
    match metric {
        "voltage" => 0.1,
        "temperature" => 2.0,
        "humidity" => 4.0,
        "pressure" => 4.0,
        "altitude" => 10.0,
        "storage_used" => 5.0,
        "current" => 0.05,
        _ => (hi.abs() * 0.05).max(1.0),
    }
}

pub fn nice_range(lo: f64, hi: f64, metric: &str) -> (f64, f64) {
    let min = min_span(metric, hi);
    if hi - lo < min {
        let mid = (lo + hi) / 2.0;
        return (mid - min / 2.0, mid + min / 2.0);
    }
    let pad = (hi - lo) * 0.1;
    (lo - pad, hi + pad)
}

/// Value range of a series' plotted values (JS: niceRange(Math.min(...), Math.max(...))).
pub fn series_range(values: &[f64], metric: &str) -> (f64, f64) {
    let lo = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let hi = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    nice_range(lo, hi, metric)
}

#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub t0: f64,
    pub t1: f64,
    pub lo: f64,
    pub hi: f64,
    pub w: f64,
}

impl Scale {
    pub fn x(&self, t: f64) -> f64 {
        let span = if self.t1 - self.t0 == 0.0 { 1.0 } else { self.t1 - self.t0 };
        PAD_L + ((t - self.t0) / span) * (self.w - PAD_L - PAD_R)
    }
    pub fn y(&self, v: f64) -> f64 {
        PAD_T + (1.0 - (v - self.lo) / (self.hi - self.lo)) * (H - PAD_T - PAD_B)
    }
    /// Time under a horizontal position in chart units (for hover).
    pub fn t_at(&self, fx: f64) -> f64 {
        self.t0 + ((fx - PAD_L) / (self.w - PAD_L - PAD_R)) * (self.t1 - self.t0)
    }
}

pub struct ChartGeom {
    pub scale: Scale,
    /// SVG path; broken where readings are missing.
    pub d: String,
    /// Lone points (a reading between two gaps), drawn as dots.
    pub lone: Vec<(f64, f64)>,
    /// Grid lines: (value, y).
    pub grid: Vec<(f64, f64)>,
}

/// `pts` are (time, plotted value), oldest first. `gap`: a longer step breaks the line.
pub fn chart_geom(pts: &[(f64, f64)], t0: f64, t1: f64, gap: f64, w: f64, metric: &str) -> ChartGeom {
    let vals: Vec<f64> = pts.iter().map(|p| p.1).collect();
    let (lo, hi) = series_range(&vals, metric);
    let scale = Scale { t0, t1, lo, hi, w };
    let mut d = String::new();
    for (i, (t, v)) in pts.iter().enumerate() {
        let mv = i == 0 || t - pts[i - 1].0 > gap;
        d.push(if mv { 'M' } else { 'L' });
        d.push_str(&to_fixed(scale.x(*t), 1));
        d.push(',');
        d.push_str(&to_fixed(scale.y(*v), 1));
    }
    let lone = pts
        .iter()
        .enumerate()
        .filter(|(i, (t, _))| {
            (*i == 0 || t - pts[i - 1].0 > gap) && (*i == pts.len() - 1 || pts[i + 1].0 - t > gap)
        })
        .map(|(_, p)| *p)
        .collect();
    let grid = [lo + (hi - lo) * 0.1, (lo + hi) / 2.0, hi - (hi - lo) * 0.1].iter().map(|g| (*g, scale.y(*g))).collect();
    ChartGeom { scale, d, lone, grid }
}

/// Fractions of the time axis that get a label: fewer on a phone.
pub fn tick_fracs(w: f64) -> &'static [f64] {
    if w < 420.0 {
        &[0.0, 0.5, 1.0]
    } else {
        &[0.0, 0.25, 0.5, 0.75, 1.0]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickFormat {
    /// within 12 h: the time alone
    Time,
    /// up to 2 days: weekday and hour
    WeekdayHour,
    /// longer: month and day
    MonthDay,
}

pub fn tick_format(span_s: f64) -> TickFormat {
    if span_s <= 12.0 * 3600.0 {
        TickFormat::Time
    } else if span_s <= 2.0 * 86400.0 {
        TickFormat::WeekdayHour
    } else {
        TickFormat::MonthDay
    }
}

/// The reading nearest in time (first one wins a tie).
pub fn nearest(points: &[[f64; 2]], t: f64) -> Option<[f64; 2]> {
    let mut best: Option<[f64; 2]> = None;
    for p in points {
        if best.is_none_or(|b| (p[0] - t).abs() < (b[0] - t).abs()) {
            best = Some(*p);
        }
    }
    best
}

/// Attribute value as JS would write `${number}`.
pub fn attr(x: f64) -> String {
    num(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        let all = [(1, "voltage"), (1, "temperature"), (2, "temperature"), (3, "temperature"), (2, "humidity"), (0, "storage_used")];
        assert_eq!(label(1, "voltage", &all), "Battery");
        assert_eq!(label(1, "temperature", &all), "Radio chip temperature");
        assert_eq!(label(2, "temperature", &all), "Temperature (sensor 2)");
        assert_eq!(label(2, "humidity", &all), "Humidity");
        assert_eq!(label(0, "storage_used", &all), "Storage used");
        assert_eq!(label(2, "pressure", &all), "Air pressure");
        assert_eq!(label(2, "luminosity", &all), "Light");
        assert_eq!(label(4, "some_new_metric", &all), "some new metric");
    }

    #[test]
    fn formats() {
        assert_eq!(fmt("voltage", Some("V"), Some(4.1234), false), "4.12 V");
        assert_eq!(fmt("temperature", Some("°C"), Some(20.0), false), "68.0 °F");
        assert_eq!(fmt("temperature", Some("°C"), Some(20.0), true), "68.0 °F / 20.0 °C");
        assert_eq!(fmt("humidity", Some("%"), Some(45.0), false), "45.0%");
        assert_eq!(fmt("storage_used", Some("%"), Some(12.4), false), "12%");
        assert_eq!(fmt("generic", None, Some(7.0), false), "7");
        assert_eq!(fmt("luminosity", Some(""), Some(3.0), false), "3.0");
        assert_eq!(fmt("current", Some("A"), None, false), "-");
        assert_eq!(plot_unit(Some("°C")), "°F");
        assert_eq!(plot_unit(None), "");
    }

    #[test]
    fn lipo_percent() {
        assert_eq!(battery_pct(2.9), 0);
        assert_eq!(battery_pct(3.0), 0);
        assert_eq!(battery_pct(3.65), 30);
        assert_eq!(battery_pct(3.7), 40);
        assert_eq!(battery_pct(4.05), 88);
        assert_eq!(battery_pct(4.2), 100);
        assert_eq!(battery_pct(4.35), 100);
    }

    #[test]
    fn ranges_and_scales() {
        // A steady voltage gets at least 0.1 V of span, centred.
        let (lo, hi) = nice_range(4.0, 4.02, "voltage");
        assert!((lo - 3.96).abs() < 1e-9 && (hi - 4.06).abs() < 1e-9);
        // A wide range gets 10 % padding.
        assert_eq!(nice_range(0.0, 100.0, "humidity"), (-10.0, 110.0));
        // Unknown metric: 5 % of the top, at least 1.
        assert_eq!(nice_range(10.0, 10.0, "generic"), (9.5, 10.5));
        let s = Scale { t0: 0.0, t1: 100.0, lo: 0.0, hi: 10.0, w: 640.0 };
        assert_eq!(s.x(0.0), PAD_L);
        assert_eq!(s.x(100.0), 640.0 - PAD_R);
        assert_eq!(s.y(10.0), PAD_T);
        assert_eq!(s.y(0.0), H - PAD_B);
        assert!((s.t_at(s.x(42.0)) - 42.0).abs() < 1e-9);
    }

    #[test]
    fn chart_breaks_at_gaps_and_marks_lone_points() {
        let pts = [(0.0, 1.0), (10.0, 2.0), (100.0, 3.0), (200.0, 4.0), (210.0, 5.0)];
        let g = chart_geom(&pts, 0.0, 210.0, 25.0, 640.0, "generic");
        assert_eq!(g.d.matches('M').count(), 3);
        assert_eq!(g.d.matches('L').count(), 2);
        assert_eq!(g.lone, vec![(100.0, 3.0)]);
        assert_eq!(g.grid.len(), 3);
        assert!(g.d.starts_with("M52.0,"));
    }

    #[test]
    fn widths_and_ticks() {
        assert_eq!(chart_width(375.0, true), 325.0);
        assert_eq!(chart_width(960.0, false), 433.0);
        assert_eq!(chart_width(200.0, true), 260.0);
        assert_eq!(tick_fracs(325.0).len(), 3);
        assert_eq!(tick_fracs(640.0).len(), 5);
        assert_eq!(tick_format(3600.0), TickFormat::Time);
        assert_eq!(tick_format(86400.0), TickFormat::WeekdayHour);
        assert_eq!(tick_format(7.0 * 86400.0), TickFormat::MonthDay);
        assert_eq!(nearest(&[[0.0, 1.0], [10.0, 2.0], [20.0, 3.0]], 14.0), Some([10.0, 2.0]));
        assert_eq!(nearest(&[[0.0, 1.0], [10.0, 2.0]], 5.0), Some([0.0, 1.0]));
        assert_eq!(nearest(&[], 5.0), None);
    }
}

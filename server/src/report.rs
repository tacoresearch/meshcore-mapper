//! Queries over the collected data: reach, paths, node listings (the CLI reports).

use anyhow::{anyhow, Result};
use chrono::{Local, TimeZone};

use crate::db::{self, or_str, Row, RowExt};
use crate::geo::{bearing_deg, compass, distance_km};
use crate::store::{now, Store};

pub const KM_PER_MILE: f64 = 1.609344;

fn parse_py_float(s: &str) -> Option<f64> {
    let t = s.trim().replace('_', "");
    match t.to_ascii_lowercase().as_str() {
        "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
        "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
        "nan" | "+nan" | "-nan" => Some(f64::NAN),
        _ => t.parse().ok(),
    }
}

pub fn valid_lat_lon(lat: f64, lon: f64) -> bool {
    (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)
}

pub fn get_home(store: &Store) -> Result<Option<(f64, f64)>> {
    if let Some(home) = store.get_meta("home")? {
        if !home.is_empty() {
            let parts: Vec<&str> = home.split(',').collect();
            if parts.len() != 2 {
                return Err(anyhow!("bad home location {home:?}"));
            }
            let lat = parse_py_float(parts[0]).ok_or_else(|| anyhow!("could not convert string to float"))?;
            let lon = parse_py_float(parts[1]).ok_or_else(|| anyhow!("could not convert string to float"))?;
            // An impossible location (a typo like -72944759) is ignored rather than
            // stretching the map and every distance across the planet.
            if valid_lat_lon(lat, lon) {
                return Ok(Some((lat, lon)));
            }
        }
    }
    if let Some(pubk) = store.get_meta("self_pubkey")? {
        if !pubk.is_empty() {
            if let Some(r) = db::row(&store.db, "SELECT lat, lon FROM nodes WHERE pubkey = ?", [&pubk])? {
                if let (Some(lat), Some(lon)) = (r.f("lat"), r.f("lon")) {
                    return Ok(Some((lat, lon)));
                }
            }
        }
    }
    Ok(None)
}

/// Name for a repeater hash. 'a|b' when ambiguous, '#h' when unknown.
pub fn resolve_hash(store: &Store, h: &str) -> Result<String> {
    let cands: Vec<Row> = store
        .nodes_with_prefix(h)?
        .into_iter()
        .filter(|r| matches!(r.s("node_type"), Some("repeater") | Some("room")))
        .collect();
    if cands.is_empty() {
        return Ok(format!("#{h}"));
    }
    let names: Vec<String> =
        cands.iter().map(|r| or_str(r.s("name"), &db::head(r.s("pubkey").unwrap_or(""), 8)).to_string()).collect();
    Ok(join_names(&names))
}

pub fn join_names(names: &[String]) -> String {
    if names.len() == 1 {
        return names[0].clone();
    }
    let mut s = names.iter().take(3).cloned().collect::<Vec<_>>().join("|");
    if names.len() > 3 {
        s.push_str("|...");
    }
    s
}

pub fn resolve_path(store: &Store, path: &str) -> Result<String> {
    if path.is_empty() {
        return Ok("(direct)".into());
    }
    Ok(path.split(',').map(|h| resolve_hash(store, h)).collect::<Result<Vec<_>>>()?.join(" -> "))
}

pub fn ago(ts: f64) -> String {
    let s = now() - ts;
    for (unit, n) in [("d", 86400.0), ("h", 3600.0), ("m", 60.0)] {
        if s >= n {
            return format!("{:.0}{} ago", s / n, unit);
        }
    }
    "just now".into()
}

#[derive(Debug, Clone)]
pub struct ReachRow {
    pub name: String,
    pub pubkey: String,
    pub node_type: String,
    pub distance_km: Option<f64>,
    pub bearing: Option<String>,
    pub min_hops: Option<i64>,
    pub best_path: String,
    pub receptions: i64,
    pub last_heard: f64,
}

pub fn reach(store: &Store, limit: usize, node_type: Option<&str>, by: &str) -> Result<Vec<ReachRow>> {
    let home = get_home(store)?;
    let mut sql = "SELECT * FROM nodes WHERE pubkey != COALESCE((SELECT value FROM meta WHERE key='self_pubkey'), '')"
        .to_string();
    let rows = if let Some(t) = node_type.filter(|t| !t.is_empty()) {
        sql.push_str(" AND node_type = ?");
        db::rows(&store.db, &sql, [t])?
    } else {
        db::rows(&store.db, &sql, [])?
    };
    let mut out = Vec::new();
    for r in rows {
        let (mut dist, mut brg) = (None, None);
        if let (Some(h), Some(lat), Some(lon)) = (home, r.f("lat"), r.f("lon")) {
            dist = Some(distance_km(h.0, h.1, lat, lon));
            brg = Some(compass(bearing_deg(h.0, h.1, lat, lon)).to_string());
        }
        let key = r.s("pubkey").unwrap_or("").to_string();
        let best = db::row(&store.db, "SELECT path FROM receptions WHERE pubkey = ? ORDER BY hops, snr DESC LIMIT 1",
                           [&key])?;
        out.push(ReachRow {
            name: or_str(r.s("name"), &db::head(&key, 12)).to_string(),
            node_type: or_str(r.s("node_type"), "?").to_string(),
            distance_km: dist,
            bearing: brg,
            min_hops: r.i("min_hops"),
            best_path: match best {
                Some(b) => resolve_path(store, b.s("path").unwrap_or(""))?,
                None => String::new(),
            },
            receptions: r.i("receptions").unwrap_or(0),
            last_heard: r.f("last_heard").unwrap_or(0.0),
            pubkey: key,
        });
    }
    if by == "hops" {
        out.sort_by(|a, b| {
            let ka = (-(a.min_hops.unwrap_or(0)), -(a.distance_km.unwrap_or(0.0)));
            let kb = (-(b.min_hops.unwrap_or(0)), -(b.distance_km.unwrap_or(0.0)));
            ka.0.cmp(&kb.0).then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
        });
    } else {
        out.retain(|x| x.distance_km.is_some());
        out.sort_by(|a, b| (-a.distance_km.unwrap()).partial_cmp(&-b.distance_km.unwrap()).unwrap_or(std::cmp::Ordering::Equal));
    }
    out.truncate(limit);
    Ok(out)
}

pub fn format_reach(store: &Store, rows: &[ReachRow]) -> Result<String> {
    let home = get_home(store)?;
    let mut lines = Vec::new();
    if home.is_none() {
        lines.push("(no home location set: run `meshcore-mapper set-home LAT LON` to get distances)".to_string());
    }
    lines.push(format!(
        "{:<26} {:<8} {:>6} {:<4} {:>4} {:>5}  last       best route (origin -> us)",
        "node", "type", "miles", "dir", "hops", "heard"
    ));
    for r in rows {
        let miles = match r.distance_km {
            Some(d) => format!("{:6.1}", d / KM_PER_MILE),
            None => "     -".to_string(),
        };
        let hops = r.min_hops.map(|h| h.to_string()).unwrap_or_else(|| "-".into());
        lines.push(format!(
            "{:<26} {:<8} {} {:<4} {:>4} {:>5}  {:<10} {}",
            db::head(&r.name, 26),
            r.node_type,
            miles,
            r.bearing.as_deref().unwrap_or("-"),
            hops,
            r.receptions,
            ago(r.last_heard),
            r.best_path
        ));
    }
    Ok(lines.join("\n"))
}

pub fn format_paths(store: &Store, pubkey: &str) -> Result<String> {
    let node = db::row(&store.db, "SELECT * FROM nodes WHERE pubkey = ?", [pubkey])?
        .ok_or_else(|| anyhow!("'NoneType' object is not subscriptable"))?;
    let rows = db::rows(
        &store.db,
        "SELECT path, hops, COUNT(*) n, MAX(snr) best_snr, MAX(heard_at) last FROM receptions \
         WHERE pubkey = ? GROUP BY path ORDER BY hops, n DESC",
        [pubkey],
    )?;
    let mut lines = vec![format!(
        "{} ({}) {}",
        or_str(node.s("name"), &db::head(pubkey, 12)),
        node.s("node_type").unwrap_or("None"),
        pubkey
    )];
    let home = get_home(store)?;
    if let (Some(lat), Some(lon)) = (node.f("lat"), node.f("lon")) {
        let mut loc = format!("  location {lat:.5},{lon:.5}");
        if let Some(h) = home {
            let d = distance_km(h.0, h.1, lat, lon);
            loc.push_str(&format!("  {:.1} mi {}", d / KM_PER_MILE, compass(bearing_deg(h.0, h.1, lat, lon))));
        }
        lines.push(loc);
    }
    lines.push(format!("  {} distinct route(s):", rows.len()));
    for r in &rows {
        let snr = r.f("best_snr").ok_or_else(|| anyhow!("unsupported format string passed to NoneType.__format__"))?;
        let path = r.s("path").unwrap_or("");
        lines.push(format!(
            "  {:>2} hops  x{:<4} snr<= {:5.1}  {:<10} {}   [{}]",
            r.i("hops").unwrap_or(0),
            r.i("n").unwrap_or(0),
            snr,
            ago(r.f("last").unwrap_or(0.0)),
            resolve_path(store, path)?,
            if path.is_empty() { "-" } else { path }
        ));
    }
    Ok(lines.join("\n"))
}

pub fn summary(store: &Store) -> Result<String> {
    let q = |sql: &str| -> Result<serde_json::Value> { Ok(db::scalar(&store.db, sql, [])?) };
    let qs = |sql: &str| -> Result<String> { Ok(crate::pyfmt::py_str(&q(sql)?)) };
    let by_type = db::rows(&store.db, "SELECT COALESCE(node_type,'?') t, COUNT(*) n FROM nodes GROUP BY t ORDER BY n DESC", [])?;
    let first = q("SELECT MIN(heard_at) FROM packets")?.as_f64();
    let since = match first {
        Some(t) if t != 0.0 => Local
            .timestamp_opt(t.floor() as i64, 0)
            .single()
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "-".into()),
        _ => "-".into(),
    };
    let types = by_type
        .iter()
        .map(|r| format!("{} {}", r.s("t").unwrap_or("?"), r.i("n").unwrap_or(0)))
        .collect::<Vec<_>>()
        .join(", ");
    let lines = [
        format!(
            "listening node : {}  {}",
            or_str(store.get_meta("self_name")?.as_deref(), "?"),
            store.get_meta("radio")?.unwrap_or_default()
        ),
        format!("home           : {}", or_str(store.get_meta("home")?.as_deref(), "(not set)")),
        format!("since          : {since}"),
        format!(
            "packets heard  : {}  (decode errors {})",
            qs("SELECT COUNT(*) FROM packets")?,
            qs("SELECT COUNT(*) FROM packets WHERE decode_error IS NOT NULL")?
        ),
        format!("nodes          : {}  ({})", qs("SELECT COUNT(*) FROM nodes")?, types),
        format!("with location  : {}", qs("SELECT COUNT(*) FROM nodes WHERE lat IS NOT NULL")?),
        format!("distinct routes: {}", qs("SELECT COUNT(DISTINCT pubkey || path) FROM receptions")?),
        format!("messages       : {}", qs("SELECT COUNT(*) FROM messages")?),
    ];
    Ok(lines.join("\n"))
}

//! Pure text helpers shared by every view: numbers printed the way JavaScript prints them,
//! "time ago" strings, HTML escaping (for MapLibre popups, the one place that takes HTML),
//! plurals and the per-sender colour hash. No browser dependencies, so all of it is unit tested.

/// `Math.round`: halves go up (towards +infinity), unlike `f64::round`.
pub fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// A number as JavaScript's `String(x)` writes it ("12", "12.5", "-3.25").
pub fn num(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if x == 0.0 {
        return "0".into(); // also -0
    }
    let a = x.abs();
    if !(1e-6..1e21).contains(&a) {
        let s = format!("{:e}", x);
        if let Some((m, e)) = s.split_once('e') {
            return if e.starts_with('-') { format!("{m}e{e}") } else { format!("{m}e+{e}") };
        }
        return s;
    }
    format!("{}", x)
}

/// `Number.prototype.toFixed(d)`: exact decimal value, ties rounded away from zero.
pub fn to_fixed(x: f64, d: usize) -> String {
    if !x.is_finite() || x.abs() >= 1e21 {
        return num(x);
    }
    let neg = x < 0.0;
    let a = x.abs();
    // The digit after position d decides. 25 digits are exact enough unless the tail is close to a
    // tie (…5000… or …4999…); then use the full exact expansion (every f64 has one under 1100 digits).
    let mut s = format!("{:.25}", a);
    {
        let fp = s.split_once('.').map(|(_, f)| f).unwrap_or("");
        let tail = &fp[d.min(fp.len())..];
        let near_tie = tail.len() > 1
            && ((tail.starts_with('5') && tail[1..].bytes().all(|c| c == b'0'))
                || (tail.starts_with('4') && tail[1..].bytes().all(|c| c == b'9')));
        if near_tie {
            s = format!("{:.1100}", a);
        }
    }
    let (ip, fp) = s.split_once('.').unwrap_or((&s, ""));
    let mut digits: Vec<u8> = ip.bytes().chain(fp.bytes().take(d)).map(|b| b - b'0').collect();
    let up = fp.as_bytes().get(d).is_some_and(|&c| c >= b'5');
    if up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
            if digits[i] == 9 {
                digits[i] = 0;
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let int_len = digits.len() - d;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    for (i, dg) in digits.iter().enumerate() {
        if i == int_len {
            out.push('.');
        }
        out.push((b'0' + dg) as char);
    }
    out
}

/// HTML escaping, as `esc()` in the JS version. Names and messages come from other people's radios.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

fn rounded(s: f64, units: &[(&str, f64)], sep: &str, suffix: &str) -> String {
    for (u, n) in units {
        if s >= *n {
            return format!("{}{sep}{u}{suffix}", num(js_round(s / n)));
        }
    }
    String::new()
}

fn missing(ts: Option<f64>) -> bool {
    matches!(ts, None | Some(0.0)) || ts.is_some_and(f64::is_nan)
}

/// Map and node card: "-", "just now", "5m ago".
pub fn ago_map(ts: Option<f64>, now: f64) -> String {
    if missing(ts) {
        return "-".into();
    }
    let s = now - ts.unwrap();
    if s < 60.0 {
        return "just now".into();
    }
    rounded(s, &[("d", 86400.0), ("h", 3600.0), ("m", 60.0)], "", " ago")
}

/// Chat: "", "now", "5m".
pub fn ago_chat(ts: Option<f64>, now: f64) -> String {
    if missing(ts) {
        return String::new();
    }
    let s = now - ts.unwrap();
    if s < 60.0 {
        return "now".into();
    }
    rounded(s, &[("d", 86400.0), ("h", 3600.0), ("m", 60.0)], "", "")
}

/// Telemetry: "never", "just now", "5 min ago".
pub fn ago_telem(ts: Option<f64>, now: f64) -> String {
    if missing(ts) {
        return "never".into();
    }
    let s = now - ts.unwrap();
    if s < 60.0 {
        return "just now".into();
    }
    rounded(s, &[("d", 86400.0), ("h", 3600.0), ("min", 60.0)], " ", " ago")
}

/// "1 hop", "3 hops".
pub fn hops(n: usize) -> String {
    format!("{n} hop{}", if n == 1 { "" } else { "s" })
}

/// Hue of a sender's name colour: the JS `(h * 31 + codePoint) >>> 0` hash, mod 360.
pub fn sender_hue(name: &str) -> u32 {
    let mut h: u32 = 0;
    for c in name.chars() {
        h = h.wrapping_mul(31).wrapping_add(c as u32);
    }
    h % 360
}

pub fn sender_color(name: &str, dark: bool) -> String {
    format!("hsl({} 60% {}%)", sender_hue(name), if dark { 68 } else { 38 })
}

/// Bytes the message box would send: UTF-8 length of the trimmed text.
pub fn utf8_len_trimmed(s: &str) -> usize {
    s.trim().len()
}

/// A channel reply starts with "@[Name] "; replying to someone else replaces the mention.
pub fn with_mention(current: &str, sender: &str) -> String {
    let rest = strip_mention(current);
    format!("@[{sender}] {rest}")
}

fn strip_mention(s: &str) -> &str {
    if let Some(r) = s.strip_prefix("@[") {
        if let Some(end) = r.find(']') {
            if !r[..end].contains(']') {
                return r[end + 1..].trim_start();
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_like_js() {
        assert_eq!(num(12.0), "12");
        assert_eq!(num(12.5), "12.5");
        assert_eq!(num(-0.0), "0");
        assert_eq!(num(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(num(-7.25), "-7.25");
        assert_eq!(num(1e21), "1e+21");
    }

    #[test]
    fn to_fixed_matches_js() {
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(0.125, 2), "0.13");
        assert_eq!(to_fixed(1.005, 2), "1.00"); // 1.005 is really 1.00499999…
        assert_eq!(to_fixed(3.14159, 1), "3.1");
        assert_eq!(to_fixed(-0.04, 1), "-0.0");
        assert_eq!(to_fixed(9.99, 1), "10.0");
        assert_eq!(to_fixed(4.2, 2), "4.20");
        assert_eq!(to_fixed(68.0, 1), "68.0");
        assert_eq!(to_fixed(1013.25, 1), "1013.3");
    }

    #[test]
    fn ago_strings() {
        let now = 1_000_000.0;
        assert_eq!(ago_map(None, now), "-");
        assert_eq!(ago_map(Some(now - 10.0), now), "just now");
        assert_eq!(ago_map(Some(now - 90.0), now), "2m ago");
        assert_eq!(ago_map(Some(now - 3.0 * 3600.0), now), "3h ago");
        assert_eq!(ago_map(Some(now - 86400.0 * 2.5), now), "3d ago");
        assert_eq!(ago_chat(None, now), "");
        assert_eq!(ago_chat(Some(now - 5.0), now), "now");
        assert_eq!(ago_chat(Some(now - 7200.0), now), "2h");
        assert_eq!(ago_telem(None, now), "never");
        assert_eq!(ago_telem(Some(now - 600.0), now), "10 min ago");
    }

    #[test]
    fn escaping() {
        assert_eq!(esc("<b>\"x\" & 'y'</b>"), "&lt;b&gt;&quot;x&quot; &amp; &#39;y&#39;&lt;/b&gt;");
    }

    #[test]
    fn sender_colours_are_stable() {
        // Same as the JS hash: h = (h * 31 + cp) >>> 0.
        let mut h: u64 = 0;
        for c in "DEMO Boston".chars() {
            h = (h * 31 + c as u64) % (1 << 32);
        }
        assert_eq!(sender_hue("DEMO Boston") as u64, h % 360);
        assert_eq!(sender_color("x", false), format!("hsl({} 60% 38%)", 'x' as u32 % 360));
    }

    #[test]
    fn mentions() {
        assert_eq!(with_mention("", "Ann"), "@[Ann] ");
        assert_eq!(with_mention("@[Bob] hi", "Ann"), "@[Ann] hi");
        assert_eq!(with_mention("hello", "Ann"), "@[Ann] hello");
        assert_eq!(hops(1), "1 hop");
        assert_eq!(hops(0), "0 hops");
        assert_eq!(utf8_len_trimmed("  hé "), 3);
    }
}

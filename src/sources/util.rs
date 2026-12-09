//! Parsing helpers shared by the adapters.

use scraper::ElementRef;
use serde_json::Value;

/// WordPress serves list covers as small copies named `name-206x300.jpg`;
/// the upload itself (`name.jpg`) is the full-size cover.
pub fn full_size(url: &str) -> String {
    if !url.contains("/wp-content/uploads/") {
        return url.to_owned();
    }
    let (path, query) = url.split_once('?').map_or((url, None), |(p, q)| (p, Some(q)));
    let Some(dot) = path.rfind('.').filter(|&d| d > path.rfind('/').unwrap_or(0)) else { return url.to_owned() };
    let (stem, ext) = path.split_at(dot);
    let Some(dash) = stem.rfind('-') else { return url.to_owned() };
    let size = &stem[dash + 1..];
    let sized = size.split_once('x').is_some_and(|(w, h)| {
        !w.is_empty() && !h.is_empty() && w.bytes().chain(h.bytes()).all(|b| b.is_ascii_digit())
    });
    if !sized {
        return url.to_owned();
    }
    let mut out = format!("{}{ext}", &stem[..dash]);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

/// Parses a static CSS selector once per process via `LazyLock`.
#[macro_export]
macro_rules! css {
    ($s:literal) => {{
        static SEL: std::sync::LazyLock<scraper::Selector> =
            std::sync::LazyLock::new(|| scraper::Selector::parse($s).expect("valid selector"));
        &*SEL
    }};
}

pub fn text(e: ElementRef) -> String {
    e.text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Genre names from a JSON list of names or of `{"name": …}` objects.
pub fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|g| g.as_str().or_else(|| g["name"].as_str()))
                .map(|g| g.trim().to_owned())
                .filter(|g| !g.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The first JSON list of strings after `key` (`"genre":`) in a page, as in
/// its structured data.
#[cfg(test)]
pub fn json_list_after(html: &str, key: &str) -> Vec<String> {
    let Some(start) = html.find(key).map(|i| i + key.len()) else { return Vec::new() };
    let rest = html[start..].trim_start();
    let Some(end) = rest.starts_with('[').then(|| rest.find(']')).flatten() else { return Vec::new() };
    serde_json::from_str(&rest[..=end]).unwrap_or_default()
}

/// A number that may arrive as a JSON number or a string.
pub fn num(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
        .or_else(|| v.as_str()?.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f as i64))
}

pub fn str_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Decodes HTML character references (`&amp;`, `&#39;`, `&#x27;` ...) in
/// plain text, without treating anything as markup.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .map(|h| u32::from_str_radix(h, 16))
                    .or_else(|| name.strip_prefix('#').map(str::parse::<u32>))
                    .and_then(Result::ok)
                    .and_then(char::from_u32),
            }?;
            Some((ch, end + 1))
        });
        match decoded {
            Some((ch, len)) => {
                out.push(ch);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Descriptions are HTML fragments (paragraphs / line breaks); keep the text with breaks.
pub fn strip_html(s: &str) -> String {
    let mut normalized = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && i + 3 < bytes.len()
            && bytes[i + 1].eq_ignore_ascii_case(&b'b')
            && bytes[i + 2].eq_ignore_ascii_case(&b'r')
            && let Some(end) = s[i + 3..].find('>')
            && s[i + 3..i + 3 + end].bytes().all(|b| b.is_ascii_whitespace() || b == b'/')
        {
            normalized.push('\n');
            i = i + 3 + end + 1;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        normalized.push(ch);
        i += ch.len_utf8();
    }
    let doc = scraper::Html::parse_fragment(&normalized.replace("</p>", "</p>\n").replace("</P>", "</P>\n"));
    doc.root_element()
        .text()
        .collect::<String>()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// "21.00" -> "21", "21.50" -> "21.5".
pub fn chapter_number(v: &Value) -> Option<String> {
    let s = str_of(v)?;
    let n: f64 = s.parse().ok().filter(|f: &f64| f.is_finite())?;
    Some(format!("{n}"))
}

/// Parses a JSON body, naming the source in the error.
pub fn json(source: &str, body: &str) -> super::NetResult<Value> {
    serde_json::from_str(body).map_err(|e| {
        let msg = format!("{source}: unexpected response ({e})");
        crate::health::record(source, &msg);
        super::NetError::Other(msg)
    })
}

/// The error for a page whose layout the adapter no longer recognises.
/// Also recorded, so the library can say the adapter needs an update.
pub fn changed(source: &str, what: &str) -> super::NetError {
    let msg = format!("{source}: {what} not found (the site may have changed)");
    crate::health::record(source, &msg);
    super::NetError::Other(msg)
}

/// A page's pixel size from `width` / `height` fields, when both are given.
pub fn size_of(v: &Value) -> Option<(u32, u32)> {
    match (num(&v["width"]), num(&v["height"])) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
        _ => None,
    }
}

/// Converts Unix epoch seconds to a "YYYY-MM-DD" string.
pub fn epoch_to_date(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Normalizes various date formats (ISO 8601, epoch timestamps, textual dates)
/// to "YYYY-MM-DD".
pub fn parse_date(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }

    // 1. Raw epoch timestamp (seconds or milliseconds)
    if let Ok(n) = s.parse::<i64>() {
        if n > 100_000_000 && n < 20_000_000_000 {
            return Some(epoch_to_date(n));
        } else if n >= 20_000_000_000 && n < 20_000_000_000_000 {
            return Some(epoch_to_date(n / 1000));
        }
    }

    // 2. ISO 8601 prefix: "YYYY-MM-DD"
    let bytes = s.as_bytes();
    if bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Some(s[..10].to_owned());
    }

    // 3. Slash format "YYYY/MM/DD"
    if bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'/'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'/'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Some(format!("{}-{}-{}", &s[0..4], &s[5..7], &s[8..10]));
    }

    // 4. Textual formats like "October 17, 2026", "Oct 17, 2026", "17 October 2026"
    let cleaned: String = s.chars().map(|c| if c == ',' || c == '.' { ' ' } else { c }).collect();
    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    if tokens.len() >= 3 {
        let year_idx = tokens.iter().position(|t| t.len() == 4 && t.parse::<i32>().is_ok_and(|y| (1900..=2100).contains(&y)));
        let month_idx = tokens.iter().position(|t| month_num(t).is_some());
        let day_idx = tokens.iter().position(|t| {
            let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
            digits.parse::<u32>().is_ok_and(|d| (1..=31).contains(&d))
        });

        if let (Some(yi), Some(mi), Some(di)) = (year_idx, month_idx, day_idx) {
            if yi != mi && yi != di && mi != di {
                let y: i32 = tokens[yi].parse().unwrap();
                let m = month_num(tokens[mi]).unwrap();
                let day_digits: String = tokens[di].chars().filter(|c| c.is_ascii_digit()).collect();
                let d: u32 = day_digits.parse().unwrap();
                return Some(format!("{y:04}-{m:02}-{d:02}"));
            }
        }
    }

    None
}

fn month_num(s: &str) -> Option<u32> {
    match s.to_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

/// Formats a "YYYY-MM-DD" date string as "MMM D, YYYY" (e.g. "Oct 17, 2026").
pub fn display_date(d: &str) -> String {
    let parts: Vec<&str> = d.split('-').collect();
    if parts.len() == 3
        && parts[0].len() == 4
        && parts[1].len() == 2
        && parts[2].len() == 2
        && let (Ok(y), Ok(m), Ok(day)) = (parts[0].parse::<i32>(), parts[1].parse::<usize>(), parts[2].parse::<u32>())
    {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        if (1..=12).contains(&m) {
            return format!("{} {}, {}", MONTHS[m - 1], day, y);
        }
    }
    d.to_owned()
}

/// A test fixture (a saved site response) from `tests/fixtures`.
#[cfg(test)]
pub fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[cfg(test)]
pub fn fixture_json(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_helpers() {
        assert_eq!(epoch_to_date(0), "1970-01-01");
        assert_eq!(epoch_to_date(951782400), "2000-02-29");
        assert_eq!(epoch_to_date(1709164800), "2024-02-29");
        assert_eq!(epoch_to_date(1792202729), "2026-10-17");

        assert_eq!(parse_date("2026-10-17T02:05:29.882866Z"), Some("2026-10-17".into()));
        assert_eq!(parse_date("2026-10-20T15:07:20.259Z"), Some("2026-10-20".into()));
        assert_eq!(parse_date("October 17, 2026"), Some("2026-10-17".into()));
        assert_eq!(parse_date("17 Oct 2026"), Some("2026-10-17".into()));
        assert_eq!(parse_date("1792202729"), Some("2026-10-17".into()));
        assert_eq!(parse_date("1633824030000"), Some("2021-10-10".into()));
        assert_eq!(parse_date(""), None);

        assert_eq!(display_date("2026-10-17"), "Oct 17, 2026");
        assert_eq!(display_date("2024-01-28"), "Jan 28, 2024");
        assert_eq!(display_date("unknown"), "unknown");
    }

    #[test]
    fn entities_without_tags() {
        assert_eq!(decode_entities("Ep. 5 <Special> &amp; more"), "Ep. 5 <Special> & more");
        assert_eq!(decode_entities("It&#39;s &#x27;here&#x27; &quot;now&quot;"), "It's 'here' \"now\"");
        assert_eq!(decode_entities("AT&T; R&D &bogus; &"), "AT&T; R&D &bogus; &");
    }
}

use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

pub const BEFORE_ID_SENTINEL: &str = "\u{FFFD}";
const TEXT_SEARCH_MIN_INDEXABLE_RUNES: usize = 3;
const TEXT_SEARCH_MAX_RUNES: usize = 100;

/// Formats a timestamp in Go's exact `"2006-01-02T15:04:05.000Z"` millisecond UTC form.
pub fn format_millis_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Formats a timestamp matching Go's `time.RFC3339Nano` in UTC (strips all trailing fractional zeros).
pub fn format_rfc3339_nano_go(dt: DateTime<Utc>) -> String {
    let base = dt.format("%Y-%m-%dT%H:%M:%S").to_string();
    let nanos = dt.timestamp_subsec_nanos();
    if nanos == 0 {
        format!("{base}Z")
    } else {
        let frac = format!("{nanos:09}");
        let trimmed = frac.trim_end_matches('0');
        format!("{base}.{trimmed}Z")
    }
}

/// Formats a timestamp matching Go's `encoding/json` marshaling of a `pgx`-scanned `time.Time`
/// (which carries `time.Local` offset and strips trailing fractional zeros).
pub fn format_rfc3339_nano_go_local(dt: DateTime<Utc>) -> String {
    let local = dt.with_timezone(&Local);
    let base = local.format("%Y-%m-%dT%H:%M:%S").to_string();
    let nanos = local.timestamp_subsec_nanos();
    let offset = local.offset().local_minus_utc();
    let tz = if offset == 0 {
        "Z".to_owned()
    } else {
        let sign = if offset < 0 { '-' } else { '+' };
        let abs = offset.abs();
        format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
    };
    if nanos == 0 {
        format!("{base}{tz}")
    } else {
        let frac = format!("{nanos:09}");
        let trimmed = frac.trim_end_matches('0');
        format!("{base}.{trimmed}{tz}")
    }
}

pub fn parse_events_cursor(cursor: &str) -> Option<(DateTime<Utc>, String)> {
    let (at_raw, id) = cursor.split_once('|')?;
    let parsed = DateTime::parse_from_rfc3339(at_raw)
        .ok()?
        .with_timezone(&Utc);
    Some((parsed, id.to_owned()))
}

pub fn raw_or_null(raw: Option<Box<RawValue>>) -> Box<RawValue> {
    match raw {
        Some(v) if !v.get().is_empty() => {
            let compacted = compact_json_preserving_order(v.get());
            RawValue::from_string(compacted).unwrap_or(v)
        }
        _ => RawValue::from_string("null".to_owned()).expect("literal null is valid JSON"),
    }
}

/// Strips insignificant JSON whitespace outside strings (matching Go's
/// `json.Marshal(json.RawMessage)` over Postgres `jsonb`) without re-parsing
/// or reordering object keys or reformatting numbers.
pub fn compact_json_preserving_order(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in input.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else {
            match ch {
                '"' => {
                    in_string = true;
                    out.push(ch);
                }
                ' ' | '\t' | '\n' | '\r' => {}
                other => out.push(other),
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct SearchQueryError {
    pub code: &'static str,
    pub message: &'static str,
    pub params: Map<String, Value>,
}

/// Mirrors `internal/httpapi/searchquery.go:parseTextSearchQuery`.
pub fn parse_text_search_query(raw: &str, field: &str) -> Result<String, SearchQueryError> {
    let value = raw.trim_matches(|c: char| c == '\u{FEFF}' || (c != '\u{0085}' && c.is_whitespace()));
    if value.is_empty() {
        return Ok(String::new());
    }
    if value.chars().count() > TEXT_SEARCH_MAX_RUNES {
        let mut params = Map::new();
        params.insert("field".to_owned(), Value::String(field.to_owned()));
        params.insert(
            "maxChars".to_owned(),
            Value::Number(TEXT_SEARCH_MAX_RUNES.into()),
        );
        return Err(SearchQueryError {
            code: "search_query_too_long",
            message: "Search query is too long",
            params,
        });
    }

    let mut longest_run = 0usize;
    let mut current_run = 0usize;
    for ch in value.chars() {
        if ch.is_control() {
            let mut params = Map::new();
            params.insert("field".to_owned(), Value::String(field.to_owned()));
            return Err(SearchQueryError {
                code: "search_query_invalid_characters",
                message: "Search query contains control characters",
                params,
            });
        }
        if ch.is_alphabetic() || ch.is_numeric() {
            current_run += 1;
            longest_run = longest_run.max(current_run);
        } else {
            current_run = 0;
        }
    }

    if longest_run < TEXT_SEARCH_MIN_INDEXABLE_RUNES {
        let mut params = Map::new();
        params.insert("field".to_owned(), Value::String(field.to_owned()));
        params.insert(
            "minChars".to_owned(),
            Value::Number(TEXT_SEARCH_MIN_INDEXABLE_RUNES.into()),
        );
        return Err(SearchQueryError {
            code: "search_query_too_short",
            message: "Search query needs an indexable character sequence",
            params,
        });
    }

    Ok(value.to_owned())
}

pub fn escape_like_pattern(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn rfc3339_nano_matches_go_trailing_zero_stripping() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 28, 15, 30, 0).unwrap();
        assert_eq!(format_rfc3339_nano_go(t0), "2026-12-28T15:30:00Z");
        assert_eq!(format_millis_utc(t0), "2026-12-28T15:30:00.000Z");

        let t1 = t0 + chrono::Duration::microseconds(123_400);
        assert_eq!(format_rfc3339_nano_go(t1), "2026-12-28T15:30:00.1234Z");
        assert_eq!(format_millis_utc(t1), "2026-12-28T15:30:00.123Z");

        let t2 = t0 + chrono::Duration::microseconds(123_456);
        assert_eq!(format_rfc3339_nano_go(t2), "2026-12-28T15:30:00.123456Z");
    }

    #[test]
    fn parse_events_cursor_roundtrips() {
        let (dt, id) =
            parse_events_cursor("2026-12-28T15:30:00.123456Z|run-abc").expect("valid cursor");
        assert_eq!(id, "run-abc");
        assert_eq!(format_rfc3339_nano_go(dt), "2026-12-28T15:30:00.123456Z");
        assert!(parse_events_cursor("bad").is_none());
    }

    #[test]
    fn text_search_query_validation() {
        assert_eq!(parse_text_search_query("  ", "q").unwrap(), "");
        assert_eq!(parse_text_search_query("abc", "q").unwrap(), "abc");
        assert_eq!(
            parse_text_search_query("ab", "q").unwrap_err().code,
            "search_query_too_short"
        );
        assert_eq!(
            parse_text_search_query("abc\x00def", "q").unwrap_err().code,
            "search_query_invalid_characters"
        );
        assert_eq!(escape_like_pattern(r"a%b_c\d"), r"a\%b\_c\\d");
    }

    #[test]
    fn compact_json_strips_pg_jsonb_spaces_and_preserves_key_order_and_strings() {
        let pg = r#"{"z": 1.00, "a": "hello \"world\" : , ", "nested": {"b": true, "c": null}}"#;
        let raw = RawValue::from_string(pg.to_owned()).unwrap();
        assert_eq!(
            raw_or_null(Some(raw)).get(),
            r#"{"z":1.00,"a":"hello \"world\" : , ","nested":{"b":true,"c":null}}"#
        );
    }
}

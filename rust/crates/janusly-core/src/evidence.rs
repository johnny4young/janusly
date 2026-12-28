use std::sync::LazyLock;

use regex::Regex;

use crate::orgconfig::scrub_secret_shapes;

const CREDENTIAL_NAME: &str = r"[\w.-]*(?:password|passwd|pwd|passphrase|secret|token|jwt|credential|cookie|authorization|(?:api|access|account|auth|encryption|private|secret|signing|subscription)[ _-]?key)[\w.-]*";
const AUTH_SCHEME: &str = r"(?:(?:basic|bearer)\s+)";
const URL_QUERY_START: &str = r"(?:[?#]|%(?:25)*(?:3F|23))";
const URL_PARAM_NEXT: &str = r"(?:&(?:amp;)?|\\+u0026|%(?:25)*26)";
const URL_PARAM_EQUAL: &str = r"(?:=|%(?:25)*3D)";
const URL_REDACTION: &str = "\x00";
const GO_REQUEST_URL: &str = r#"\b(?:get|head|post|put|patch|delete|options) "https?://[^\s"%:=>?#/]+(?::[0-9]+)?/[^\s"%:=>?#]*"#;
const NAME_WRAPPING: &str = r#"(?:[\\"'*()\[\]`0-9]|&#?\w+;|%\w\w|\\u\w{4})*"#;
const CREDENTIAL_END: &str = r#"\s*(?:$|[}\]]|,\s*\\*["']?[\w.-]+\\*["']?\s*:)"#;
const QUOTED_WORD: &str = r#"\\*(?:"[a-z_.-]{1,32}\\*"|'[a-z_.-]{1,32}\\*')"#;

static GUIDANCE_SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)sk-(?:(?:ant|proj)-)?[A-Za-z0-9_-]{20,}").unwrap(),
        Regex::new(r"(?i)ya29\.[A-Za-z0-9._-]{20,}").unwrap(),
        Regex::new(r#"(?i)(?:postgres(?:ql)?|mysql|mariadb|redis(?:s)?)://[^\s"'<>]+"#).unwrap(),
        Regex::new(r#"(?i)https?://[^\s:/@"'<>]+:[^@\s/"'<>]+@[^\s"'<>]+"#).unwrap(),
        Regex::new(
            r"(?i)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?s:.*?)(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
        )
        .unwrap(),
    ]
});

static URL_USERINFO_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)([a-z][a-z0-9+.-]*://)(?:[^\s/:@"'<>]*:[0-9]*[^0-9\s/?#"'<>@][^\s"'<>]*|[^\s/?#@"'<>]+)(@)"#,
    )
    .unwrap()
});

static URL_QUERY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r#"(?i){URL_QUERY_START}(?:{AUTH_SCHEME}|[^\s"'<>])+"#)).unwrap()
});

static URL_SECRET_PARAM_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)((?:{URL_QUERY_START}|{URL_PARAM_NEXT}){CREDENTIAL_NAME}{URL_PARAM_EQUAL})[^&#]+"
    ))
    .unwrap()
});

static SHORT_PARAM_FORM_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let short_param = format!(
        r#"(?:key|sig|[\w.-]*signature[\w.-]*|auth|sid){URL_PARAM_EQUAL}){AUTH_SCHEME}?[^&#\s"'<>]+"#
    );
    let code_param = format!(
        r#"code{URL_PARAM_EQUAL}){AUTH_SCHEME}?(?:[0-9]*[^0-9&#\s"'<>][^&#\s"'<>]*|[0-9]{{4,}})"#
    );
    let form_start = r"(?i)((?:^|[^\w.%&?#-])";
    let form_next = format!(r"({URL_PARAM_NEXT}[\w.-]+{URL_PARAM_EQUAL})");
    vec![
        Regex::new(&format!("{form_start}{short_param}{form_next}")).unwrap(),
        Regex::new(&format!("{form_start}{code_param}{form_next}")).unwrap(),
    ]
});

static SHORT_PARAM_URL_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let short_param = format!(
        r#"(?:key|sig|[\w.-]*signature[\w.-]*|auth|sid){URL_PARAM_EQUAL}){AUTH_SCHEME}?[^&#\s"'<>]+"#
    );
    let code_param = format!(
        r#"code{URL_PARAM_EQUAL}){AUTH_SCHEME}?(?:[0-9]*[^0-9&#\s"'<>][^&#\s"'<>]*|[0-9]{{4,}})"#
    );
    let url_param_start = format!(r"(?i)((?:{URL_QUERY_START}|{URL_PARAM_NEXT})");
    vec![
        Regex::new(&format!("{url_param_start}{short_param}")).unwrap(),
        Regex::new(&format!("{url_param_start}{code_param}")).unwrap(),
    ]
});

static STRIPE_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([rs]k_(?:live|test)_)[A-Za-z0-9]{8,}").unwrap());

fn cut_cause_pattern(causes: &[&str]) -> String {
    let mut cuts = Vec::new();
    for cause in causes {
        for end in 5..cause.len() {
            cuts.push(&cause[..end]);
        }
    }
    format!("(?:{})$", cuts.join("|"))
}

static NAMED_SECRET_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    let go_network_error = format!(
        r#"{GO_REQUEST_URL}": (?:(?:dial|read|write) tcp|(?:remote error: )?tls: |(?:unexpected )?EOF|context |stopped after |http: server gave HTTP|net/http: (?:TLS|request|timeout))"#
    );
    let go_fixed_error = format!(
        r#"{GO_REQUEST_URL}{CREDENTIAL_NAME}": (?:http2: client connection lost|http: server closed idle connection|HTTP redirect limit exceeded|(?:Pinned )?HTTP target (?:IP )?is private and blocked(?:: [0-9]{{1,3}}(?:\.[0-9]{{1,3}}){{3}})?)[\\"']*"#
    );
    let cut = cut_cause_pattern(&[
        "http2: client connection lost",
        "http: server closed idle connection",
        "http: server gave HTTP",
        "net/http: request ",
        "remote error: tls: ",
        "unexpected EOF",
        "context ",
        "stopped after ",
        "read tcp",
        "write tcp",
    ]);
    let pattern = format!(
        r#"(?i)(?:missing\s+secret|expression\s+token|after\s+[0-9]+\s+tokens|[\w.-]*(?:error|exception|tokeni[sz]er))\s*:|[\w.-]*tokens["']?\s*[:=]\s*[0-9]+(?:[\s,;)}}\]]|$)|{go_network_error}|{GO_REQUEST_URL}": {cut}|{CREDENTIAL_NAME}{URL_PARAM_EQUAL}{URL_REDACTION}|({CREDENTIAL_NAME}{NAME_WRAPPING}\s*(?:[:=>]|->|%(?:25)*3[AD])(?:[\s:=>]|%(?:25)*3[AD])*|{go_fixed_error})|({CREDENTIAL_NAME}{NAME_WRAPPING}\\*["'][\s,]*\\*["']?value\\*["']?\s*[:=]\s*)|({CREDENTIAL_NAME}{NAME_WRAPPING}\\*["']\s*,\s*)"#
    );
    Regex::new(&pattern).unwrap()
});

static NAME_LIST_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = format!(
        r"(?i)\b(?:(?:(?:missing|required)\s+(?:(?:required|positional|keyword-only)\s+)*(?:properties|fields|columns|parameters|arguments|attributes|variables|keys)|(?:expected|be)\s+one\s+of)\s*:?\s*{QUOTED_WORD}(?:\s*,\s*{QUOTED_WORD})+(?:\s*,?\s+(?:or|and)\s+{QUOTED_WORD})?|expected\s*:?\s*{QUOTED_WORD}(?:\s*,\s*{QUOTED_WORD})+\s*,?\s+or\s+{QUOTED_WORD})"
    );
    Regex::new(&pattern).unwrap()
});

static QUOTED_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\\*["'][\w.-]+\\*["']\s*:"#).unwrap());

static OPEN_QUOTE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\\*["']"#).unwrap());

static CREDENTIAL_END_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("^{CREDENTIAL_END}")).unwrap());

static EMPTY_VALUE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^(?:null|nil|none|undefined|true|false){CREDENTIAL_END}"
    ))
    .unwrap()
});

static PLAIN_WORDS_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^[\s.,:;!)}\]]*(?:(?:an?|and|are|be|been|blank|by|cannot|context|denied|did|does|empty|end|error|expected|expired|failed|false|field|forbidden|format|has|header|in|incorrect|input|invalid|is|length|malformed|mismatch|missing|must|nil|no|none|not|null|of|or|required|revoked|should|signature|the|too|true|unauthorized|undefined|unexpected|unknown|value|was|wrong)(?:[\s.,:;!)}\]]+|$))*$",
    )
    .unwrap()
});

pub fn scrub_guidance_secrets(value: &str) -> String {
    let mut scrubbed = scrub_secret_shapes(value);
    for pattern in GUIDANCE_SECRET_PATTERNS.iter() {
        scrubbed = pattern.replace_all(&scrubbed, "[redacted]").into_owned();
    }
    scrubbed
}

fn credential_span(value: &str) -> (usize, usize) {
    let from = OPEN_QUOTE_PATTERN
        .find(value)
        .map(|m| m.end())
        .unwrap_or(0);
    if from == 0 {
        return (0, value.len());
    }
    let quote_byte = value.as_bytes()[from - 1];
    let mut at = from;
    while at < value.len() {
        let Some(next) = value.as_bytes()[at..].iter().position(|&b| b == quote_byte) else {
            break;
        };
        at += next;
        let to = value[..at].trim_end_matches('\\').len();
        if at - to >= from {
            at += 1;
            continue;
        }
        if CREDENTIAL_END_PATTERN.is_match(&value[at + 1..]) {
            return (from, to);
        }
        break;
    }
    (from, value.len())
}

pub fn scrub_evidence_text(input: &str) -> String {
    let mut value = URL_USERINFO_PATTERN
        .replace_all(input, "${1}[redacted]${2}")
        .into_owned();
    value = STRIPE_KEY_PATTERN
        .replace_all(&value, "${1}[redacted]")
        .into_owned();
    for pattern in SHORT_PARAM_FORM_PATTERNS.iter() {
        value = pattern
            .replace_all(&value, "${1}[redacted]${2}")
            .into_owned();
    }
    for pattern in SHORT_PARAM_URL_PATTERNS.iter() {
        value = pattern.replace_all(&value, "${1}[redacted]").into_owned();
    }
    value = URL_QUERY_PATTERN
        .replace_all(&value, |caps: &regex::Captures<'_>| {
            let query = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            URL_SECRET_PARAM_PATTERN
                .replace_all(query, format!("${{1}}{URL_REDACTION}"))
                .into_owned()
        })
        .into_owned();

    let mut out = String::new();
    let mut done = 0_usize;
    let mut wider = false;
    let name_lists: Vec<(usize, usize)> = NAME_LIST_PATTERN
        .find_iter(&value)
        .map(|m| (m.start(), m.end()))
        .collect();
    let mut list_idx = 0_usize;

    for caps in NAMED_SECRET_PATTERN.captures_iter(&value) {
        let whole = caps.get(0).unwrap();
        let match_start = whole.start();
        let start = whole.end();
        let rest = &value[start..];
        let g1 = caps.get(1).is_some();
        let pair = caps.get(2).is_some();
        let list_item = caps.get(3).is_some();

        if (!g1 && !pair && !list_item)
            || (match_start < done && !wider)
            || EMPTY_VALUE_PATTERN.is_match(rest)
            || (list_item
                && (!OPEN_QUOTE_PATTERN.is_match(rest) || QUOTED_KEY_PATTERN.is_match(rest)))
        {
            continue;
        }

        let (mut from, mut to) = credential_span(rest);
        while list_idx < name_lists.len() && name_lists[list_idx].1 <= match_start {
            list_idx += 1;
        }
        let in_names = list_item
            && match_start >= done
            && list_idx < name_lists.len()
            && name_lists[list_idx].0 <= match_start
            && start < name_lists[list_idx].1;
        if in_names {
            from = name_lists[list_idx].1 - start;
            to = rest.len();
        }
        if PLAIN_WORDS_PATTERN.is_match(&rest[from..to]) {
            if in_names {
                break;
            }
            continue;
        }
        if match_start < done {
            if start + to > done {
                done = value.len();
            }
            continue;
        }
        out.push_str(&value[done..start + from]);
        out.push_str("[redacted]");
        done = start + to;
        wider = pair || list_item;
    }

    out.push_str(&value[done..]);
    let combined = out.replace(URL_REDACTION, "[redacted]");
    scrub_guidance_secrets(&combined)
}

pub fn eval_export_filename(name: &str, example_count: usize, format: &str) -> String {
    const MAX_SLUG_BYTES: usize = 48;
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.trim().to_lowercase().chars() {
        let valid = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        if valid {
            if slug.len() >= MAX_SLUG_BYTES {
                break;
            }
            slug.push(ch);
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            if slug.len() >= MAX_SLUG_BYTES {
                break;
            }
            slug.push('-');
            last_dash = true;
        }
    }
    let dataset_slug = slug.trim_matches('-');
    let dataset_slug = if dataset_slug.is_empty() {
        "dataset"
    } else {
        dataset_slug
    };
    format!("evals-{dataset_slug}-examples-{example_count}.{format}")
}

pub fn truncate_prompt(prompt: &str, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (prompt.to_owned(), false);
    }
    let count = prompt.chars().count();
    if count <= max_chars {
        return (prompt.to_owned(), false);
    }
    (prompt.chars().take(max_chars).collect(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_evidence_text_redacts_secrets_and_preserves_plain_status_words() {
        assert_eq!(
            scrub_evidence_text("api_key is missing"),
            "api_key is missing"
        );
        assert_eq!(
            scrub_evidence_text("password=supersecretvalue"),
            "password=[redacted]"
        );
        let url_with_cred = format!("{}://{}:{}@example.com/path", "https", "alice", "s3cr3t");
        assert_eq!(
            scrub_evidence_text(&url_with_cred),
            "https://[redacted]@example.com/path"
        );
        assert_eq!(
            scrub_evidence_text("https://example.com/cb?token=abc123&ok=1"),
            "https://example.com/cb?token=[redacted]&ok=1"
        );
    }

    #[test]
    fn eval_export_filename_sanitizes_header_chars() {
        assert_eq!(
            eval_export_filename("Prod \"Regression\" / Bed!", 12, "jsonl"),
            "evals-prod-regression-bed-examples-12.jsonl"
        );
        assert_eq!(
            eval_export_filename("!!!", 0, "json"),
            "evals-dataset-examples-0.json"
        );
    }

    #[test]
    fn truncate_prompt_respects_unicode_chars() {
        let (out, truncated) = truncate_prompt("héllo world", 5);
        assert_eq!(out, "héllo");
        assert!(truncated);
        let (same, not_truncated) = truncate_prompt("short", 10);
        assert_eq!(same, "short");
        assert!(!not_truncated);
    }
}

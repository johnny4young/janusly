use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::orgcatalog::is_sensitive_key;
use crate::orgconfig::{get_definition, scrub_secret_shapes};
use crate::signature::{self, SignatureContext};
use crate::tokenhmac::SigningKeyRing;

pub const RECOVERY_EVIDENCE_HASH_ALGORITHM: &str = "sha256";
pub const RECOVERY_EVIDENCE_HMAC_PURPOSE_PREFIX: &str = "janusly.recovery-evidence.v1:";
pub const RECOVERY_EVIDENCE_VERIFY_MAX_BYTES: usize = 10 << 20;
pub const MAX_EVIDENCE_JSON_DEPTH: usize = 64;
pub const MAX_EVIDENCE_JSON_VALUES: usize = 500_000;
pub const DEFAULT_EVIDENCE_AUDIT_TRAIL_LIMIT: i32 = 1000;
pub const MAX_EVIDENCE_TRAIL_BYTES: usize = 8 << 20;

static FORBIDDEN_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(secret|token|password|api[_-]?key|authorization|cookie|private[_-]?key|database[_-]?url|redis[_-]?url|supabase|service[_-]?role|service[_-]?token)",
    )
    .unwrap()
});

static CREDENTIAL_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){CREDENTIAL_NAME}")).unwrap());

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

/* --------------------- strict recovery evidence JSON --------------------- */

#[derive(Debug, Clone, PartialEq)]
pub enum EvidenceValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<EvidenceValue>),
    Object(BTreeMap<String, EvidenceValue>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceJsonError {
    DuplicateKey,
    NotObject,
    InvalidSyntax,
    DepthExceeded,
    BudgetExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEvidenceSeal {
    pub algorithm: String,
    pub sha256: String,
    pub hmac_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEvidenceVerifyResult {
    pub valid: bool,
    pub sha256_match: bool,
    pub hmac_match: bool,
    pub expected_sha256: String,
    pub actual_sha256: String,
}

struct StrictJsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    budget: usize,
}

impl<'a> StrictJsonParser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            budget: MAX_EVIDENCE_JSON_VALUES,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<EvidenceValue, EvidenceJsonError> {
        if self.budget == 0 {
            return Err(EvidenceJsonError::BudgetExceeded);
        }
        self.budget -= 1;
        if depth > MAX_EVIDENCE_JSON_DEPTH {
            return Err(EvidenceJsonError::DepthExceeded);
        }
        self.skip_ws();
        let b = self.peek().ok_or(EvidenceJsonError::InvalidSyntax)?;
        match b {
            b'{' => self.parse_object(depth),
            b'[' => self.parse_array(depth),
            b'"' => self.parse_string().map(EvidenceValue::String),
            b't' => self.parse_literal(b"true", EvidenceValue::Bool(true)),
            b'f' => self.parse_literal(b"false", EvidenceValue::Bool(false)),
            b'n' => self.parse_literal(b"null", EvidenceValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(EvidenceValue::Number),
            _ => Err(EvidenceJsonError::InvalidSyntax),
        }
    }

    fn parse_literal(
        &mut self,
        lit: &[u8],
        val: EvidenceValue,
    ) -> Result<EvidenceValue, EvidenceJsonError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(EvidenceJsonError::InvalidSyntax)
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<EvidenceValue, EvidenceJsonError> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(EvidenceValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(EvidenceJsonError::InvalidSyntax);
            }
            let key = self.parse_string()?;
            if map.contains_key(&key) {
                return Err(EvidenceJsonError::DuplicateKey);
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(EvidenceJsonError::InvalidSyntax);
            }
            self.pos += 1;
            let val = self.parse_value(depth + 1)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(EvidenceValue::Object(map));
                }
                _ => return Err(EvidenceJsonError::InvalidSyntax),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<EvidenceValue, EvidenceJsonError> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(EvidenceValue::Array(items));
        }
        loop {
            let val = self.parse_value(depth + 1)?;
            items.push(val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(EvidenceValue::Array(items));
                }
                _ => return Err(EvidenceJsonError::InvalidSyntax),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, EvidenceJsonError> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or(EvidenceJsonError::InvalidSyntax)?;
        let s = std::str::from_utf8(slice).map_err(|_| EvidenceJsonError::InvalidSyntax)?;
        let val = u16::from_str_radix(s, 16).map_err(|_| EvidenceJsonError::InvalidSyntax)?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, EvidenceJsonError> {
        self.pos += 1; // '"'
        let mut out = String::new();
        let mut chunk_start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                let tail = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                    .map_err(|_| EvidenceJsonError::InvalidSyntax)?;
                out.push_str(tail);
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err(EvidenceJsonError::InvalidSyntax);
            }
            if b == b'\\' {
                let prefix = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                    .map_err(|_| EvidenceJsonError::InvalidSyntax)?;
                out.push_str(prefix);
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or(EvidenceJsonError::InvalidSyntax)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate: check for paired low surrogate; replace lone surrogate with U+FFFD like Go encoding/json.
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((u32::from(code) - 0xD800) << 10)
                                            | (u32::from(low) - 0xDC00));
                                    out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                } else {
                                    self.pos = saved;
                                    out.push('\u{FFFD}');
                                }
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            out.push('\u{FFFD}');
                        } else {
                            out.push(char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return Err(EvidenceJsonError::InvalidSyntax),
                }
                chunk_start = self.pos;
            } else {
                self.pos += 1;
            }
        }
        Err(EvidenceJsonError::InvalidSyntax)
    }

    fn parse_number(&mut self) -> Result<String, EvidenceJsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(EvidenceJsonError::InvalidSyntax),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(EvidenceJsonError::InvalidSyntax);
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(EvidenceJsonError::InvalidSyntax);
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| EvidenceJsonError::InvalidSyntax)?;
        Ok(s.to_owned())
    }
}

pub fn parse_strict_evidence_json(
    bytes: &[u8],
) -> Result<BTreeMap<String, EvidenceValue>, EvidenceJsonError> {
    let mut parser = StrictJsonParser::new(bytes);
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(EvidenceJsonError::InvalidSyntax);
    }
    match value {
        EvidenceValue::Object(map) => Ok(map),
        _ => Err(EvidenceJsonError::NotObject),
    }
}

fn format_canonical_float_g(f: f64) -> String {
    if f == 0.0 {
        return "0".to_owned();
    }
    let neg = f.is_sign_negative();
    let abs = f.abs();
    let sci = format!("{abs:e}");
    let (mantissa, exp_str) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();

    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if (-4..6).contains(&exp) {
        if exp < 0 {
            out.push_str("0.");
            for _ in 0..(-exp - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        } else {
            let int_len = (exp + 1) as usize;
            if int_len >= digits.len() {
                out.push_str(&digits);
                for _ in 0..(int_len - digits.len()) {
                    out.push('0');
                }
            } else {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            }
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exp >= 0 {
            out.push('+');
        } else {
            out.push('-');
        }
        let abs_exp = exp.unsigned_abs();
        if abs_exp < 10 {
            out.push('0');
        }
        out.push_str(&abs_exp.to_string());
    }
    out
}

fn canonical_evidence_number(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(i) = trimmed.parse::<i64>() {
        return i.to_string();
    }
    if let Ok(u) = trimmed.parse::<u64>() {
        return u.to_string();
    }
    if let Ok(f) = trimmed.parse::<f64>()
        && f.is_finite()
    {
        return format_canonical_float_g(f);
    }
    trimmed.to_owned()
}

fn write_canonical_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_canonical_value(out: &mut String, value: &EvidenceValue) {
    match value {
        EvidenceValue::Null => out.push_str("null"),
        EvidenceValue::Bool(true) => out.push_str("true"),
        EvidenceValue::Bool(false) => out.push_str("false"),
        EvidenceValue::Number(raw) => out.push_str(&canonical_evidence_number(raw)),
        EvidenceValue::String(s) => write_canonical_json_string(out, s),
        EvidenceValue::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_value(out, item);
            }
            out.push(']');
        }
        EvidenceValue::Object(map) => {
            out.push('{');
            let mut first = true;
            for (key, val) in map {
                if !first {
                    out.push(',');
                }
                first = false;
                write_canonical_json_string(out, key);
                out.push(':');
                write_canonical_value(out, val);
            }
            out.push('}');
        }
    }
}

pub fn canonical_decoded_evidence(payload: &BTreeMap<String, EvidenceValue>) -> Vec<u8> {
    let mut out = String::new();
    out.push('{');
    let mut first = true;
    for (key, val) in payload {
        if key == "integrity" {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        write_canonical_json_string(&mut out, key);
        out.push(':');
        write_canonical_value(&mut out, val);
    }
    out.push('}');
    out.into_bytes()
}

pub fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && hex::decode(value).is_ok()
}

pub fn seal_recovery_evidence(
    keys: &SigningKeyRing,
    org_id: &str,
    payload: &BTreeMap<String, EvidenceValue>,
) -> Result<RecoveryEvidenceSeal, &'static str> {
    if org_id.trim().is_empty() {
        return Err("recovery evidence sealing requires orgID");
    }
    let canonical = canonical_decoded_evidence(payload);
    let digest = hex::encode(Sha256::digest(&canonical));
    let purpose = format!("{RECOVERY_EVIDENCE_HMAC_PURPOSE_PREFIX}{org_id}");
    let mac = keys.digest_hex(&purpose, &canonical);
    Ok(RecoveryEvidenceSeal {
        algorithm: RECOVERY_EVIDENCE_HASH_ALGORITHM.to_owned(),
        sha256: digest,
        hmac_sha256: mac,
    })
}

pub fn verify_recovery_evidence(
    keys: &SigningKeyRing,
    org_id: &str,
    payload: &BTreeMap<String, EvidenceValue>,
) -> Result<RecoveryEvidenceVerifyResult, &'static str> {
    if org_id.trim().is_empty() {
        return Err("recovery evidence verification requires orgID");
    }
    let canonical = canonical_decoded_evidence(payload);
    let actual_sha256 = hex::encode(Sha256::digest(&canonical));

    let (algorithm, expected_sha256, expected_hmac) =
        if let Some(EvidenceValue::Object(integrity)) = payload.get("integrity") {
            let alg = match integrity.get("algorithm") {
                Some(EvidenceValue::String(s)) => s.as_str(),
                _ => "",
            };
            let sha = match integrity.get("sha256") {
                Some(EvidenceValue::String(s)) => s.as_str(),
                _ => "",
            };
            let mac = match integrity.get("hmacSha256") {
                Some(EvidenceValue::String(s)) => s.as_str(),
                _ => "",
            };
            (alg, sha, mac)
        } else {
            ("", "", "")
        };

    let purpose = format!("{RECOVERY_EVIDENCE_HMAC_PURPOSE_PREFIX}{org_id}");
    let hmac_valid = keys.verify_digest_hex(&purpose, &canonical, expected_hmac);
    let algorithm_ok = algorithm == RECOVERY_EVIDENCE_HASH_ALGORITHM;
    let sha256_match = algorithm_ok
        && !expected_sha256.is_empty()
        && expected_sha256.len() == actual_sha256.len()
        && bool::from(expected_sha256.as_bytes().ct_eq(actual_sha256.as_bytes()));
    let hmac_match = algorithm_ok && !expected_hmac.is_empty() && hmac_valid;
    let reported_expected = if is_valid_sha256_hex(expected_sha256) {
        expected_sha256.to_owned()
    } else {
        String::new()
    };

    Ok(RecoveryEvidenceVerifyResult {
        valid: sha256_match && hmac_match,
        sha256_match,
        hmac_match,
        expected_sha256: reported_expected,
        actual_sha256,
    })
}

pub fn scrub_stored_signature(input: &str) -> String {
    let adjusted = if let Some(cut) = input.strip_suffix('…') {
        let keep = cut
            .rfind([' ', '\t', '\r', '\n'])
            .map(|idx| idx + 1)
            .unwrap_or(0);
        format!("{}…", &cut[..keep])
    } else {
        input.to_owned()
    };
    scrub_evidence_text(&adjusted)
}

pub fn scrub_failure_text(raw: Option<&str>) -> Option<String> {
    let text = raw?;
    let mut parsed: Value = serde_json::from_str(text).ok()?;
    match &mut parsed {
        Value::String(s) => {
            *s = scrub_evidence_text(s);
        }
        Value::Object(map) => {
            for key in ["message", "error", "code"] {
                if let Some(Value::String(s)) = map.get_mut(key) {
                    *s = scrub_evidence_text(s);
                }
            }
        }
        _ => {}
    }
    serde_json::to_string(&parsed).ok()
}

pub fn safe_failure_signature(error_raw: Option<&str>, ctx: SignatureContext<'_>) -> String {
    let mut result = signature::normalize_json(error_raw, ctx.clone());
    match result.category {
        "http_error" | "network_timeout" | "ai_provider" | "parse_error" => {}
        _ => {
            let scrubbed = scrub_failure_text(error_raw);
            result = signature::normalize_json(scrubbed.as_deref(), ctx);
        }
    }
    let trimmed = result.signature.trim_end_matches('…');
    scrub_evidence_text(trimmed)
}

pub fn earliest_evidence_rows(limit: i32) -> i32 {
    limit - limit / 2
}

pub fn fit_evidence_trail(mut trail: Vec<Value>, max_bytes: usize) -> Vec<Value> {
    while trail.len() > 2 {
        let Ok(raw) = serde_json::to_vec(&trail) else {
            break;
        };
        if raw.len() <= max_bytes {
            break;
        }
        let keep = trail.len() / 2;
        let first = earliest_evidence_rows(keep as i32) as usize;
        let tail_start = trail.len() - (keep - first);
        let mut next = Vec::with_capacity(keep);
        next.extend_from_slice(&trail[..first]);
        next.extend_from_slice(&trail[tail_start..]);
        trail = next;
    }
    trail
}

fn redact_evidence_field(key: &str, value: &Value) -> bool {
    if key == "serviceTokenSuffix" || !FORBIDDEN_NAME_PATTERN.is_match(key) {
        return false;
    }
    match value {
        Value::Null | Value::Bool(_) => false,
        Value::Number(_) => is_sensitive_key(key),
        _ => true,
    }
}

fn names_credential(pair: &Map<String, Value>, value: &Value) -> bool {
    if matches!(value, Value::Bool(_) | Value::Null) {
        return false;
    }
    let is_number = value.is_number();
    for (key, name) in pair {
        let Some(text) = name.as_str() else {
            continue;
        };
        if !key.eq_ignore_ascii_case("name") && !key.eq_ignore_ascii_case("key") {
            continue;
        }
        if get_definition(text).is_some() {
            continue;
        }
        let counter = is_number && text.to_ascii_lowercase().contains("token");
        if redact_evidence_field(text, value)
            || (!counter && CREDENTIAL_NAME_PATTERN.is_match(text))
        {
            return true;
        }
    }
    false
}

pub fn scrub_evidence_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(scrub_evidence_text(s)),
        Value::Array(items) => Value::Array(items.iter().map(scrub_evidence_value).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, item) in map {
                let clean_key = scrub_evidence_text(key);
                if redact_evidence_field(key, item)
                    || (key.eq_ignore_ascii_case("value") && names_credential(map, item))
                {
                    out.insert(clean_key, Value::String("[redacted]".to_owned()));
                    continue;
                }
                if let Some(text) = item.as_str()
                    && key.to_ascii_lowercase().ends_with("signature")
                {
                    out.insert(clean_key, Value::String(scrub_stored_signature(text)));
                    continue;
                }
                out.insert(clean_key, scrub_evidence_value(item));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn scrub_evidence_metadata(raw: Option<&str>) -> Value {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Value::Null;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Value::Null;
    };
    if parsed.is_null() {
        return Value::Null;
    }
    scrub_evidence_value(&parsed)
}

pub fn seal_recovery_evidence_value(
    keys: &SigningKeyRing,
    org_id: &str,
    payload: &Value,
) -> Result<RecoveryEvidenceSeal, &'static str> {
    let raw = serde_json::to_vec(payload).map_err(|_| "failed to serialize evidence payload")?;
    let parsed = parse_strict_evidence_json(&raw)
        .map_err(|_| "evidence payload must serialize to a strict JSON object")?;
    seal_recovery_evidence(keys, org_id, &parsed)
}

/// Formats a serde_json::Value identically to Go's `fmt.Sprint` (`%v`) on decoded JSON.
pub fn format_canonical_value(value: &Value) -> String {
    match value {
        Value::Null => "<nil>".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                format_canonical_float_g(f)
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(format_canonical_value).collect();
            format!("[{}]", parts.join(" "))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{k}:{}", format_canonical_value(&map[k])))
                .collect();
            format!("map[{}]", parts.join(" "))
        }
    }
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

    #[test]
    fn strict_evidence_json_rejects_duplicates_non_objects_depth_and_trailing() {
        assert_eq!(
            parse_strict_evidence_json(br#"{"a":1,"a":2}"#),
            Err(EvidenceJsonError::DuplicateKey)
        );
        assert_eq!(
            parse_strict_evidence_json(br#"{"outer":{"k":1,"k":2}}"#),
            Err(EvidenceJsonError::DuplicateKey)
        );
        assert_eq!(
            parse_strict_evidence_json(br#"[1,2,3]"#),
            Err(EvidenceJsonError::NotObject)
        );
        assert_eq!(
            parse_strict_evidence_json(br#"null"#),
            Err(EvidenceJsonError::NotObject)
        );
        assert_eq!(
            parse_strict_evidence_json(br#"{"a":1} {"b":2}"#),
            Err(EvidenceJsonError::InvalidSyntax)
        );
        let deep = format!("{}{}", "[".repeat(70), "]".repeat(70));
        assert_eq!(
            parse_strict_evidence_json(deep.as_bytes()),
            Err(EvidenceJsonError::DepthExceeded)
        );
    }

    #[test]
    fn canonical_evidence_number_and_string_formatting() {
        let parsed = parse_strict_evidence_json(
            br#"{"z":1e6,"a":-0.0,"b":1.50,"c":"<>&\b\f\u2028\u2029","d":123456.789,"e":0.00001,"integrity":{"algorithm":"sha256"}}"#,
        )
        .unwrap();
        let canonical = String::from_utf8(canonical_decoded_evidence(&parsed)).unwrap();
        assert_eq!(
            canonical,
            r#"{"a":0,"b":1.5,"c":"<>&\b\f\u2028\u2029","d":123456.789,"e":1e-05,"z":1e+06}"#
        );
    }

    #[test]
    fn seal_and_verify_recovery_evidence_roundtrip() {
        let keys = SigningKeyRing::from_keys(vec!["test-secret-key".to_owned()]).unwrap();
        let mut payload =
            parse_strict_evidence_json(br#"{"generatedAt":"2026-09-21T12:00:00.000Z","count":3}"#)
                .unwrap();
        let seal = seal_recovery_evidence(&keys, "org-1", &payload).unwrap();
        let mut integrity = BTreeMap::new();
        integrity.insert(
            "algorithm".to_owned(),
            EvidenceValue::String(seal.algorithm.clone()),
        );
        integrity.insert(
            "sha256".to_owned(),
            EvidenceValue::String(seal.sha256.clone()),
        );
        integrity.insert(
            "hmacSha256".to_owned(),
            EvidenceValue::String(seal.hmac_sha256.clone()),
        );
        payload.insert("integrity".to_owned(), EvidenceValue::Object(integrity));

        let ok = verify_recovery_evidence(&keys, "org-1", &payload).unwrap();
        assert!(ok.valid);
        assert!(ok.sha256_match);
        assert!(ok.hmac_match);
        assert_eq!(ok.expected_sha256, seal.sha256);

        // Wrong org fails HMAC while SHA-256 still matches.
        let wrong_org = verify_recovery_evidence(&keys, "org-2", &payload).unwrap();
        assert!(!wrong_org.valid);
        assert!(wrong_org.sha256_match);
        assert!(!wrong_org.hmac_match);

        // Tampered payload fails both.
        payload.insert("count".to_owned(), EvidenceValue::Number("4".to_owned()));
        let tampered = verify_recovery_evidence(&keys, "org-1", &payload).unwrap();
        assert!(!tampered.valid);
        assert!(!tampered.sha256_match);
        assert!(!tampered.hmac_match);
    }
}

//! `db.*` tools: bounded statements against a customer's PostgreSQL.
//!
//! The customer's role and schema own row-level isolation; this side owns the
//! organization-scoped credential, the closed SQL grammar and the bounds.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Utc};
use futures_util::TryStreamExt;
use janusly_core::alerts_core::redact_db_error;
use janusly_core::tool_validation::{InputValidationOptions, validate_tool_input};
use serde_json::{Map, Number, Value, json};
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgRow, PgTypeInfo, PgTypeKind};
use sqlx::{Column, Either, Executor, Postgres, Row, Statement, Transaction, TypeInfo, ValueRef};

use crate::exec_scope::ExecScope;

const MAX_ROWS_DEFAULT: u64 = 100;
const TIMEOUT_MS_DEFAULT: u64 = 30_000;
const DESCRIBE_ROW_LIMIT: usize = 2_000;
const ERROR_MAX_BYTES: usize = 300;

struct DbStatement {
    sql: String,
    params: Vec<Value>,
}

/// Checks the input before the credential gate, so bad SQL spends no budget.
pub fn check_db_input(tool_name: &str, input: &Map<String, Value>) -> Result<(), String> {
    validate_tool_input(
        tool_name,
        input,
        InputValidationOptions {
            require_all: true,
            allow_whole_templates: false,
        },
    )
}

pub fn timeout_ms(input: &Map<String, Value>) -> u64 {
    input
        .get("timeoutMs")
        .and_then(Value::as_f64)
        .map_or(TIMEOUT_MS_DEFAULT, |ms| ms as u64)
}

/// Runs a checked call and returns its envelope. Only a commit whose answer was
/// lost is ambiguous: anything earlier left the customer's data untouched.
pub async fn run_db_tool(
    pool: &sqlx::PgPool,
    tool_name: &str,
    input: &Map<String, Value>,
    scope: &ExecScope,
) -> Value {
    let committing = AtomicBool::new(false);
    let limit = Duration::from_millis(timeout_ms(input));
    let outcome = tokio::time::timeout(
        limit,
        run_in_transaction(pool, tool_name, input, &committing),
    )
    .await;
    let message = match outcome {
        Ok(Ok(mut result)) => {
            result.insert("ok".to_owned(), json!(true));
            return Value::Object(result);
        }
        Ok(Err(err)) => err,
        Err(_) => "database query timed out".to_owned(),
    };
    let mut envelope = json!({ "ok": false, "error": safe_db_error(&message, scope) });
    if !committing.load(Ordering::Acquire) {
        envelope["dispatched"] = json!(false);
    }
    envelope
}

pub fn safe_db_error(message: &str, scope: &ExecScope) -> String {
    let mut safe = redact_db_error(&scope.redact_text(message));
    if safe.len() > ERROR_MAX_BYTES {
        let cut = (0..=ERROR_MAX_BYTES)
            .rev()
            .find(|i| safe.is_char_boundary(*i));
        safe.truncate(cut.unwrap_or(0));
        safe.push('…');
    }
    safe
}

async fn run_in_transaction(
    pool: &sqlx::PgPool,
    tool_name: &str,
    input: &Map<String, Value>,
    committing: &AtomicBool,
) -> Result<Map<String, Value>, String> {
    let text = |e: sqlx::Error| e.to_string();
    let mut tx = pool.begin().await.map_err(text)?;
    if matches!(tool_name, "db.schema.describe" | "db.query.read") {
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(text)?;
    }
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(timeout_ms(input).to_string())
        .execute(&mut *tx)
        .await
        .map_err(text)?;
    let max_rows = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_f64)
            .map_or(MAX_ROWS_DEFAULT, |n| n as u64) as usize
    };
    let result = match tool_name {
        "db.schema.describe" => describe_schema(&mut tx, input).await?,
        "db.query.transaction" => {
            let mut results = Vec::new();
            let statements = input.get("statements").and_then(Value::as_array);
            for (index, raw) in statements.into_iter().flatten().enumerate() {
                let statement = statement_of(raw.get("sql"), raw.get("params"));
                let is_select = statement
                    .sql
                    .get(..6)
                    .is_some_and(|verb| verb.eq_ignore_ascii_case("select"));
                let answer = run_statement(
                    &mut tx,
                    statement,
                    max_rows("maxRowsPerStatement"),
                    is_select,
                )
                .await
                .map_err(|e| format!("statements[{index}]: {e}"))?;
                results.push(Value::Object(answer));
            }
            Map::from_iter([("results".to_owned(), Value::Array(results))])
        }
        _ => {
            let statement = statement_of(input.get("sql"), input.get("params"));
            let is_read = tool_name == "db.query.read";
            run_statement(&mut tx, statement, max_rows("maxRows"), is_read).await?
        }
    };
    committing.store(true, Ordering::Release);
    tx.commit().await.map_err(text)?;
    Ok(result)
}

fn statement_of(sql: Option<&Value>, params: Option<&Value>) -> DbStatement {
    DbStatement {
        sql: sql.and_then(Value::as_str).unwrap_or("").trim().to_owned(),
        params: params
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    }
}

async fn run_statement(
    tx: &mut Transaction<'_, Postgres>,
    statement: DbStatement,
    max_rows: usize,
    is_read: bool,
) -> Result<Map<String, Value>, String> {
    let mut sql = statement.sql;
    if is_read {
        // The database stops at the bound: one more row only tells truncation.
        sql = format!(
            "select * from ({sql}) as janusly_db_query limit {}",
            max_rows + 1
        );
    }
    let mut args: Vec<Option<String>> = Vec::new();
    if !statement.params.is_empty() {
        let types = parameter_types(tx, &sql).await?;
        for (index, value) in statement.params.iter().enumerate() {
            let kind = types.get(index).ok_or("sql parameter without a type")?;
            args.push(parameter_text(index + 1, kind, value)?);
        }
        sql = cast_placeholders(&sql, &types);
    }
    let mut query = sqlx::query(&sql);
    for arg in args {
        query = query.bind(arg);
    }
    let mut stream = (&mut **tx).fetch_many(query);
    let (mut rows, mut truncated, mut affected) = (Vec::new(), false, 0);
    while let Some(step) = stream.try_next().await.map_err(|e| e.to_string())? {
        match step {
            Either::Left(done) => affected = done.rows_affected(),
            Either::Right(_) if rows.len() >= max_rows => truncated = true,
            Either::Right(row) => rows.push(row_to_json(&row)?),
        }
    }
    let row_count = if is_read { rows.len() as u64 } else { affected };
    Ok(Map::from_iter([
        ("rows".to_owned(), Value::Array(rows)),
        ("rowCount".to_owned(), json!(row_count)),
        ("truncated".to_owned(), json!(truncated)),
    ]))
}

/* ------------------------------- Parameters ------------------------------- */

struct ParameterType {
    /// The quoted, schema-qualified name to cast to.
    cast: String,
    name: String,
    category: String,
    element: String,
    element_category: String,
}

/// Asks the server which types it expects, so a JSON string can be a uuid, a
/// date or any other type with a text form.
async fn parameter_types(
    tx: &mut Transaction<'_, Postgres>,
    sql: &str,
) -> Result<Vec<ParameterType>, String> {
    let oids: Vec<Oid> = {
        let prepared = (&mut **tx).prepare(sql).await.map_err(|e| e.to_string())?;
        match prepared.parameters() {
            Some(Either::Left(types)) => types.iter().filter_map(PgTypeInfo::oid).collect(),
            _ => Vec::new(),
        }
    };
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT quote_ident(n.nspname) || '.' || quote_ident(t.typname), t.typname::text, \
                t.typcategory::text, coalesce(e.typname::text, ''), coalesce(e.typcategory::text, '') \
         FROM unnest($1::oid[]) WITH ORDINALITY AS wanted(oid, position) \
         JOIN pg_catalog.pg_type t ON t.oid = wanted.oid \
         JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace \
         LEFT JOIN pg_catalog.pg_type e ON e.oid = t.typelem AND t.typcategory = 'A' \
         ORDER BY wanted.position",
    )
    .bind(oids)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(
            |(cast, name, category, element, element_category)| ParameterType {
                cast,
                name,
                category,
                element,
                element_category,
            },
        )
        .collect())
}

fn number_text(n: &Number) -> String {
    // JSON has one number type: 5.0 is also a valid integer.
    match n.as_f64() {
        Some(f) if !n.is_i64() && !n.is_u64() && f.fract() == 0.0 && f.abs() < 9e15 => {
            format!("{}", f as i64)
        }
        _ => n.to_string(),
    }
}

/// A refusal never quotes the value.
fn parameter_text(
    position: usize,
    kind: &ParameterType,
    value: &Value,
) -> Result<Option<String>, String> {
    let is_json = |name: &str| name == "json" || name == "jsonb";
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        other if is_json(&kind.name) => Ok(Some(other.to_string())),
        Value::Array(items) if kind.category == "A" => {
            let mut out = String::new();
            array_literal(items, kind, is_json(&kind.element), &mut out).ok_or_else(|| {
                format!(
                    "parameter ${position} is an array of {} in this query and an item sent does not fit that type",
                    kind.element
                )
            })?;
            Ok(Some(out))
        }
        Value::Number(_) | Value::Bool(_) if kind.category == "S" => Err(format!(
            "parameter ${position} is text in this query and takes only strings: pass a string, or cast a number: ${position}::int as a position or index, ${position}::numeric as any other number"
        )),
        Value::Number(n) if kind.category != "A" => Ok(Some(number_text(n))),
        Value::Bool(b) if kind.category != "A" => Ok(Some(b.to_string())),
        _ => Err(format!(
            "parameter ${position} is {} in this query and the value sent does not fit that type",
            kind.name
        )),
    }
}

fn array_literal(
    items: &[Value],
    kind: &ParameterType,
    is_json: bool,
    out: &mut String,
) -> Option<()> {
    out.push('{');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let text = match item {
            Value::Null => {
                out.push_str("NULL");
                continue;
            }
            Value::String(s) => s.clone(),
            other if is_json => other.to_string(),
            Value::Array(nested) => {
                array_literal(nested, kind, is_json, out)?;
                continue;
            }
            Value::Number(n) if kind.element_category != "S" => number_text(n),
            Value::Bool(b) if kind.element_category != "S" => b.to_string(),
            _ => return None,
        };
        out.push('"');
        for ch in text.chars() {
            if matches!(ch, '"' | '\\') {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
    }
    out.push('}');
    Some(())
}

/// Turns each `$n` outside quotes into `($n::text::<its type>)`.
fn cast_placeholders(sql: &str, types: &[ParameterType]) -> String {
    let bytes = sql.as_bytes();
    let is_name = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80;
    let mut out = String::with_capacity(sql.len() + types.len() * 32);
    let mut i = 0;
    let mut copied = 0;
    while i < bytes.len() {
        let in_name = i > 0 && is_name(bytes[i - 1]);
        match bytes[i] {
            quote @ (b'\'' | b'"') => {
                let escapes = quote == b'\''
                    && i > 0
                    && matches!(bytes[i - 1], b'e' | b'E')
                    && !(i > 1 && is_name(bytes[i - 2]));
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += if escapes && bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'$' if !in_name => {
                let digits = bytes[i + 1..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if digits > 0 {
                    let end = i + 1 + digits;
                    let kind = sql[i + 1..end]
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| types.get(n.wrapping_sub(1)));
                    if let Some(kind) = kind {
                        out.push_str(&sql[copied..i]);
                        let _ = write!(out, "({}::text::{})", &sql[i..end], kind.cast);
                        copied = end;
                    }
                    i = end;
                    continue;
                }
                let tag = bytes[i + 1..]
                    .iter()
                    .take_while(|b| is_name(**b) && **b != b'$');
                let open = i + 2 + tag.count();
                if bytes.get(open - 1) == Some(&b'$') {
                    let marker = &sql[i..open];
                    i = sql[open..]
                        .find(marker)
                        .map_or(bytes.len(), |at| open + at + marker.len());
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out.push_str(&sql[copied..]);
    out
}

/* --------------------------------- Results -------------------------------- */

fn row_to_json(row: &PgRow) -> Result<Value, String> {
    let mut record = Map::new();
    for (index, column) in row.columns().iter().enumerate() {
        let raw = row.try_get_raw(index).map_err(|e| e.to_string())?;
        let value = if raw.is_null() {
            Value::Null
        } else {
            let bytes = raw.as_bytes().map_err(|e| e.to_string())?;
            value_to_json(column.type_info(), bytes).ok_or_else(|| {
                format!(
                    "column {:?} has type {}, which has no JSON form here: cast it to text",
                    column.name(),
                    column.type_info().name()
                )
            })?
        };
        if record.insert(column.name().to_owned(), value).is_some() {
            return Err(format!(
                "give each result column its own alias, for example o.id as order_id; repeated name: {:?}",
                column.name()
            ));
        }
    }
    Ok(Value::Object(record))
}

fn fixed<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    bytes.try_into().ok()
}

fn value_to_json(kind: &PgTypeInfo, bytes: &[u8]) -> Option<Value> {
    let text = |bytes: &[u8]| std::str::from_utf8(bytes).ok().map(|s| json!(s));
    let micros = |bytes: &[u8]| fixed(bytes).map(i64::from_be_bytes);
    match kind.kind() {
        PgTypeKind::Array(element) => return array_to_json(element, bytes),
        PgTypeKind::Enum(_) => return text(bytes),
        PgTypeKind::Domain(base) => return value_to_json(base, bytes),
        _ => {}
    }
    match kind.name() {
        "BOOL" => Some(json!(bytes.first()? != &0)),
        "INT2" => Some(json!(i16::from_be_bytes(fixed(bytes)?))),
        "INT4" => Some(json!(i32::from_be_bytes(fixed(bytes)?))),
        "INT8" => Some(json!(i64::from_be_bytes(fixed(bytes)?))),
        "OID" => Some(json!(u32::from_be_bytes(fixed(bytes)?))),
        "FLOAT4" => {
            // Through text, so 0.1 stays 0.1 and not its nearest double.
            let value = f32::from_be_bytes(fixed(bytes)?);
            Some(float_to_json(value.to_string().parse().ok()?))
        }
        "FLOAT8" => Some(float_to_json(f64::from_be_bytes(fixed(bytes)?))),
        "NUMERIC" => numeric_to_json(bytes),
        "TEXT" | "VARCHAR" | "CHAR" | "NAME" | "\"CHAR\"" | "UNKNOWN" | "citext" => text(bytes),
        "UUID" => Some(json!(uuid::Uuid::from_slice(bytes).ok()?.to_string())),
        "JSON" => serde_json::from_slice(bytes).ok(),
        "JSONB" => serde_json::from_slice(bytes.get(1..)?).ok(),
        "BYTEA" => Some(json!(STANDARD.encode(bytes))),
        "DATE" => date_text(i32::from_be_bytes(fixed(bytes)?)).map(Value::String),
        "TIME" => Some(json!(clock_text(micros(bytes)?.unsigned_abs()))),
        "TIMESTAMP" | "TIMESTAMPTZ" => timestamp_text(micros(bytes)?).map(Value::String),
        "INTERVAL" => {
            let (time, rest) = bytes.split_at_checked(8)?;
            let (days, months) = rest.split_at_checked(4)?;
            let days = i32::from_be_bytes(fixed(days)?);
            let months = i32::from_be_bytes(fixed(months)?);
            Some(json!(interval_text(micros(time)?, days, months)))
        }
        "INET" | "CIDR" => {
            let address: std::net::IpAddr = match bytes.get(4..)? {
                v4 if v4.len() == 4 => fixed::<4>(v4)?.into(),
                v6 => fixed::<16>(v6)?.into(),
            };
            Some(json!(format!("{address}/{}", bytes[1])))
        }
        "VOID" => Some(Value::Null),
        _ => None,
    }
}

fn float_to_json(value: f64) -> Value {
    Number::from_f64(value).map_or_else(|| json!(value.to_string()), Value::Number)
}

fn array_to_json(element: &PgTypeInfo, bytes: &[u8]) -> Option<Value> {
    let mut at = 0usize;
    let mut next = |len: usize| {
        let part = bytes.get(at..at.checked_add(len)?)?;
        at += len;
        Some(part)
    };
    let dimensions = i32::from_be_bytes(fixed(next(4)?)?);
    next(8)?;
    let mut sizes = Vec::new();
    for _ in 0..dimensions {
        sizes.push(usize::try_from(i32::from_be_bytes(fixed(next(4)?)?)).ok()?);
        next(4)?;
    }
    let mut items = Vec::new();
    for _ in 0..if sizes.is_empty() {
        0
    } else {
        sizes.iter().product()
    } {
        let len = i32::from_be_bytes(fixed(next(4)?)?);
        items.push(match usize::try_from(len) {
            Ok(len) => value_to_json(element, next(len)?)?,
            Err(_) => Value::Null,
        });
    }
    for size in sizes.iter().skip(1).rev() {
        items = items.chunks(*size).map(|part| json!(part)).collect();
    }
    Some(Value::Array(items))
}

/// A number when JSON readers keep every digit of it, otherwise its text.
fn numeric_to_json(bytes: &[u8]) -> Option<Value> {
    let word = |index: usize| {
        let at = index * 2;
        fixed(bytes.get(at..at + 2)?).map(i16::from_be_bytes)
    };
    let digits = usize::try_from(word(0)?).ok()?;
    let weight = i32::from(word(1)?);
    let sign = word(2)? as u16;
    let scale = usize::try_from(word(3)?).ok()?;
    match sign {
        0xC000 => return Some(json!("NaN")),
        0xD000 => return Some(json!("Infinity")),
        0xF000 => return Some(json!("-Infinity")),
        _ => {}
    }
    let group = |power: i32| {
        usize::try_from(weight - power)
            .ok()
            .filter(|index| *index < digits)
            .map_or(Some(0), |index| word(4 + index))
    };
    let mut text = String::new();
    for power in (0..=weight.max(0)).rev() {
        let _ = write!(text, "{:04}", group(power)?);
    }
    text = text.trim_start_matches('0').to_owned();
    if text.is_empty() {
        text.push('0');
    }
    if scale > 0 {
        let mut fraction = String::new();
        for power in 1..=scale.div_ceil(4) {
            let _ = write!(fraction, "{:04}", group(-(power as i32))?);
        }
        let _ = write!(text, ".{}", &fraction[..scale]);
    }
    let significant = text.trim_start_matches(['0', '.']).len();
    if sign == 0x4000 {
        text.insert(0, '-');
    }
    match text.parse::<f64>() {
        Ok(value) if significant <= 15 && text.contains('.') => Some(float_to_json(value)),
        Ok(_) if significant <= 15 => text.parse::<i64>().ok().map(|n| json!(n)),
        _ => Some(json!(text)),
    }
}

fn fraction_text(micros: u64) -> String {
    if micros == 0 {
        return String::new();
    }
    format!(".{micros:06}").trim_end_matches('0').to_owned()
}

fn date_text(days: i32) -> Option<String> {
    match days {
        i32::MAX => return Some("infinity".to_owned()),
        i32::MIN => return Some("-infinity".to_owned()),
        _ => {}
    }
    let date = NaiveDate::from_ymd_opt(2000, 1, 1)?
        .checked_add_signed(TimeDelta::try_days(i64::from(days))?)?;
    Some(if date.year() <= 0 {
        format!("{:04}-{} BC", 1 - date.year(), date.format("%m-%d"))
    } else {
        date.format("%Y-%m-%d").to_string()
    })
}

fn timestamp_text(micros: i64) -> Option<String> {
    match micros {
        i64::MAX => return Some("infinity".to_owned()),
        i64::MIN => return Some("-infinity".to_owned()),
        _ => {}
    }
    let at: DateTime<Utc> = NaiveDate::from_ymd_opt(2000, 1, 1)?
        .and_hms_opt(0, 0, 0)?
        .and_utc()
        .checked_add_signed(TimeDelta::microseconds(micros))?;
    Some(format!(
        "{}{}Z",
        at.format("%Y-%m-%dT%H:%M:%S"),
        fraction_text(u64::from(at.timestamp_subsec_micros()))
    ))
}

fn clock_text(micros: u64) -> String {
    let seconds = micros / 1_000_000;
    format!(
        "{:02}:{:02}:{:02}{}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        fraction_text(micros % 1_000_000)
    )
}

/// PostgreSQL's default interval style: a positive part takes a plus sign after
/// a negative one, and only exactly 1 is singular.
fn interval_text(micros: i64, days: i32, months: i32) -> String {
    match (micros, days, months) {
        (i64::MAX, i32::MAX, i32::MAX) => return "infinity".to_owned(),
        (i64::MIN, i32::MIN, i32::MIN) => return "-infinity".to_owned(),
        _ => {}
    }
    let mut parts: Vec<String> = Vec::new();
    let mut plus = "";
    for (amount, unit) in [(months / 12, "year"), (months % 12, "mon"), (days, "day")] {
        if amount == 0 {
            continue;
        }
        let plural = if amount == 1 { "" } else { "s" };
        let sign = if amount > 0 { plus } else { "" };
        parts.push(format!("{sign}{amount} {unit}{plural}"));
        plus = if amount < 0 { "+" } else { "" };
    }
    if micros < 0 {
        parts.push(format!("-{}", clock_text(micros.unsigned_abs())));
    } else if micros > 0 || parts.is_empty() {
        parts.push(format!("{plus}{}", clock_text(micros.unsigned_abs())));
    }
    parts.join(" ")
}

/* ---------------------------- Schema description -------------------------- */

async fn describe_schema(
    tx: &mut Transaction<'_, Postgres>,
    input: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let schema = input.get("schema").and_then(Value::as_str).unwrap_or("");
    let tables: Vec<String> = input
        .get("tables")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().map(str::to_owned))
        .collect();
    let mut rows: Vec<(String, String, String, String, bool, i32)> = sqlx::query_as(
        "SELECT table_schema::text, table_name::text, column_name::text, data_type::text, \
                is_nullable = 'YES', ordinal_position::int4 \
         FROM information_schema.columns \
         WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
           AND ($1 = '' OR table_schema = $1) \
           AND (cardinality($2::text[]) = 0 OR table_name = ANY($2::text[])) \
         ORDER BY table_schema, table_name, ordinal_position LIMIT $3",
    )
    .bind(schema)
    .bind(&tables)
    .bind(DESCRIBE_ROW_LIMIT as i64 + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    let truncated = rows.len() > DESCRIBE_ROW_LIMIT;
    rows.truncate(DESCRIBE_ROW_LIMIT);
    let mut shaped: Vec<(String, String, Vec<Value>)> = Vec::new();
    for (table_schema, table, column, data_type, nullable, position) in rows {
        let column = json!({
            "name": column, "type": data_type, "nullable": nullable, "ordinalPosition": position,
        });
        match shaped.last_mut() {
            Some((s, t, columns)) if *s == table_schema && *t == table => columns.push(column),
            _ => shaped.push((table_schema, table, vec![column])),
        }
    }
    let tables = shaped
        .into_iter()
        .map(
            |(schema, name, columns)| json!({ "schema": schema, "name": name, "columns": columns }),
        )
        .collect();
    Ok(Map::from_iter([
        ("tables".to_owned(), Value::Array(tables)),
        ("truncated".to_owned(), json!(truncated)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_cast_only_outside_quotes_and_names() {
        let types = [ParameterType {
            cast: "pg_catalog.uuid".to_owned(),
            name: "uuid".to_owned(),
            category: "U".to_owned(),
            element: String::new(),
            element_category: String::new(),
        }];
        for (sql, expected) in [
            ("id=$1", "id=($1::text::pg_catalog.uuid)"),
            ("'$1' = \"$1\"", "'$1' = \"$1\""),
            (r"E'\'$1' || $1", r"E'\'$1' || ($1::text::pg_catalog.uuid)"),
            ("$a$ $1 $a$, $1", "$a$ $1 $a$, ($1::text::pg_catalog.uuid)"),
            ("sys$1, $2, año$1", "sys$1, $2, año$1"),
        ] {
            assert_eq!(cast_placeholders(sql, &types), expected);
        }
    }

    #[test]
    fn numerics_keep_every_digit() {
        // 12345.0600, -0.05 and a 20-digit integer in PostgreSQL's wire format.
        let wire = |words: &[u16]| {
            words
                .iter()
                .flat_map(|w| w.to_be_bytes())
                .collect::<Vec<_>>()
        };
        for (words, expected) in [
            (vec![3, 1, 0, 4, 1, 2345, 600], json!(12345.06)),
            (vec![1, 0xFFFF, 0x4000, 2, 500], json!(-0.05)),
            (vec![0, 0, 0, 0], json!(0)),
            (
                vec![5, 4, 0, 0, 1234, 5678, 9012, 3456, 7891],
                json!("12345678901234567891"),
            ),
        ] {
            assert_eq!(numeric_to_json(&wire(&words)), Some(expected));
        }
    }

    #[test]
    fn intervals_follow_the_server_style() {
        assert_eq!(interval_text(0, 0, 0), "00:00:00");
        assert_eq!(
            interval_text(3_600_000_000 + 500_000, 1, 14),
            "1 year 2 mons 1 day 01:00:00.5"
        );
        assert_eq!(interval_text(3_600_000_000, -2, 0), "-2 days +01:00:00");
    }
}

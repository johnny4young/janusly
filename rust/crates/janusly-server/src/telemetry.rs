//! OpenTelemetry spans and the HTTP access log. Each attribute is listed here:
//! a raw path, header, SQL text or error message must never reach a span.

use std::borrow::Cow;
use std::fmt::Debug;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, HttpBody};
use axum::extract::MatchedPath;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response};
use janusly_db::dag_worker::ClaimedNodeRow;
use opentelemetry::trace::{
    FutureExt, Span as _, SpanBuilder, SpanId, SpanKind, Status, TraceContextExt, Tracer,
    TracerProvider,
};
use opentelemetry::{Context, KeyValue, Value as Attribute};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider, SpanData, SpanExporter};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::Context as LayerContext;
use url::Url;

const SCOPE: &str = "janusly";
const DEFAULT_ENDPOINT: &str = "http://localhost:4318";
const DEFAULT_EXPORT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest an unreachable collector can hold back the end of the process.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
const SLOW_REQUEST: Duration = Duration::from_secs(1);
const ABORTED: &str = "aborted";

static TRACER: OnceLock<SdkTracer> = OnceLock::new();

fn env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

fn otlp_env(suffix: &str) -> Option<String> {
    env(&format!("OTEL_EXPORTER_OTLP_TRACES_{suffix}"))
        .or_else(|| env(&format!("OTEL_EXPORTER_OTLP_{suffix}")))
}

/* ---------------------------------- Export --------------------------------- */

/// The running exporter, or nothing when traces are off.
pub struct Traces(Option<SdkTracerProvider>);

impl Traces {
    /// Reads `OTEL_EXPORTER`. A wrong setting turns traces off with a warning
    /// that names the variable and not its value, which can hold a credential.
    pub fn start(instance_id: &str) -> Self {
        let destination = match Destination::from_env() {
            Ok(Some(destination)) => destination,
            Ok(None) => return Self(None),
            Err(problem) => {
                tracing::warn!(problem, "traces are off");
                return Self(None);
            }
        };
        let instance = env("OTEL_SERVICE_INSTANCE_ID").unwrap_or_else(|| instance_id.to_owned());
        let resource = Resource::builder()
            .with_service_name(SCOPE)
            .with_attribute(KeyValue::new("service.namespace", SCOPE))
            .with_attribute(KeyValue::new("service.instance.id", instance))
            .build();
        let provider = SdkTracerProvider::builder()
            .with_resource(resource)
            .with_batch_exporter(JsonExporter {
                destination,
                resource: Value::Null,
                failing: AtomicBool::new(false),
            })
            .build();
        let _ = TRACER.set(provider.tracer(SCOPE));
        Self(Some(provider))
    }

    /// Sends what is still queued, for `FLUSH_TIMEOUT` at most.
    pub async fn shutdown(self) {
        if let Some(provider) = self.0 {
            let flush = move || provider.shutdown_with_timeout(FLUSH_TIMEOUT);
            let _ = tokio::task::spawn_blocking(flush).await;
        }
    }
}

#[derive(Debug)]
enum Destination {
    Console,
    Otlp {
        client: reqwest::Client,
        endpoint: Url,
        runtime: Handle,
    },
}

impl Destination {
    fn from_env() -> Result<Option<Self>, &'static str> {
        match env("OTEL_EXPORTER").as_deref() {
            None | Some("none") => Ok(None),
            Some("console") => Ok(Some(Self::Console)),
            Some("otlp") => {
                let timeout = otlp_env("TIMEOUT")
                    .and_then(|ms| ms.parse().ok())
                    .map_or(DEFAULT_EXPORT_TIMEOUT, Duration::from_millis);
                let client = reqwest::Client::builder()
                    .timeout(timeout)
                    .redirect(reqwest::redirect::Policy::none())
                    .default_headers(export_headers(otlp_env("HEADERS").as_deref())?)
                    .build()
                    .map_err(|_| "the OTLP HTTP client could not start")?;
                Ok(Some(Self::Otlp {
                    client,
                    endpoint: export_endpoint(
                        env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"),
                        env("OTEL_EXPORTER_OTLP_ENDPOINT"),
                    )?,
                    runtime: Handle::current(),
                }))
            }
            Some(_) => Err("OTEL_EXPORTER must be console, otlp or none"),
        }
    }
}

/// The traces endpoint is used as given; the general one is a base URL.
fn export_endpoint(traces: Option<String>, base: Option<String>) -> Result<Url, &'static str> {
    let raw = traces.unwrap_or_else(|| {
        let base = base.as_deref().unwrap_or(DEFAULT_ENDPOINT);
        format!("{}/v1/traces", base.trim_end_matches('/'))
    });
    Url::parse(&raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or("the OTEL_EXPORTER_OTLP endpoint must be an http or https URL")
}

/// Reads `name=value,name=value`, with percent-encoded values.
fn export_headers(raw: Option<&str>) -> Result<HeaderMap, &'static str> {
    const PROBLEM: &str = "OTEL_EXPORTER_OTLP headers must be name=value pairs";
    let mut headers = HeaderMap::new();
    for pair in raw.unwrap_or_default().split(',') {
        if pair.trim().is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').ok_or(PROBLEM)?;
        let name = HeaderName::try_from(name.trim()).map_err(|_| PROBLEM)?;
        let value: Vec<u8> = percent_encoding::percent_decode_str(value.trim()).collect();
        let mut value = HeaderValue::try_from(value).map_err(|_| PROBLEM)?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(headers)
}

/// Writes OTLP in its JSON encoding. It runs on the thread of the SDK's batch
/// queue, which drops spans when it is full, so callers never wait for it.
#[derive(Debug)]
struct JsonExporter {
    destination: Destination,
    resource: Value,
    failing: AtomicBool,
}

impl SpanExporter for JsonExporter {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let spans: Vec<Value> = batch.iter().map(span_json).collect();
        let sent = match &self.destination {
            Destination::Console => {
                let mut out = std::io::stdout().lock();
                for span in &spans {
                    let _ = writeln!(out, "{span}");
                }
                return Ok(());
            }
            Destination::Otlp {
                client,
                endpoint,
                runtime,
            } => {
                let body = json!({ "resourceSpans": [{
                    "resource": { "attributes": self.resource },
                    "scopeSpans": [{ "scope": { "name": SCOPE }, "spans": spans }],
                }]});
                let request = client
                    .post(endpoint.clone())
                    .header("content-type", "application/json")
                    .body(body.to_string());
                // `send` needs the runtime from the first call, not only while it waits.
                runtime.spawn(async move { request.send().await }).await
            }
        };
        // The error names the endpoint, which can hold a credential.
        let problem = match sent {
            Ok(Ok(res)) if res.status().is_success() => None,
            Ok(Ok(res)) => Some(format!("status {}", res.status().as_u16())),
            _ => Some("no answer".to_owned()),
        };
        let failed_before = self.failing.swap(problem.is_some(), Ordering::Relaxed);
        match problem {
            None => Ok(()),
            Some(problem) => {
                if !failed_before {
                    tracing::warn!(problem, "trace export failed; spans are dropped");
                }
                Err(OTelSdkError::InternalFailure(problem))
            }
        }
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.resource = resource
            .iter()
            .map(|(key, value)| attribute_json(key.as_str(), value))
            .collect();
    }
}

fn span_json(span: &SpanData) -> Value {
    let nanos = |at: SystemTime| {
        let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        since.as_nanos().to_string()
    };
    let kind = match span.span_kind {
        SpanKind::Internal => 1,
        SpanKind::Server => 2,
        SpanKind::Client => 3,
        SpanKind::Producer => 4,
        SpanKind::Consumer => 5,
    };
    let status = match &span.status {
        Status::Unset => json!({}),
        Status::Ok => json!({ "code": 1 }),
        Status::Error { description } => json!({ "code": 2, "message": description }),
    };
    let attributes = span.attributes.iter();
    let mut out = json!({
        "traceId": span.span_context.trace_id().to_string(),
        "spanId": span.span_context.span_id().to_string(),
        "name": span.name,
        "kind": kind,
        "startTimeUnixNano": nanos(span.start_time),
        "endTimeUnixNano": nanos(span.end_time),
        "attributes": attributes
            .map(|pair| attribute_json(pair.key.as_str(), &pair.value))
            .collect::<Vec<_>>(),
        "status": status,
    });
    if span.parent_span_id != SpanId::INVALID {
        out["parentSpanId"] = json!(span.parent_span_id.to_string());
    }
    out
}

fn attribute_json(key: &str, value: &Attribute) -> Value {
    let value = match value {
        Attribute::Bool(flag) => json!({ "boolValue": flag }),
        Attribute::I64(number) => json!({ "intValue": number.to_string() }),
        Attribute::F64(number) => json!({ "doubleValue": number }),
        other => json!({ "stringValue": other.as_str() }),
    };
    json!({ "key": key, "value": value })
}

/* ---------------------------------- Spans ---------------------------------- */

/// An open span, or nothing when traces are off. It ends when it is dropped.
pub struct Span(Option<Context>);

impl Span {
    fn open(
        name: impl Into<Cow<'static, str>>,
        kind: SpanKind,
        attributes: impl FnOnce() -> Vec<KeyValue>,
    ) -> Self {
        Self(TRACER.get().map(|tracer| {
            let builder = SpanBuilder::from_name(name)
                .with_kind(kind)
                .with_attributes(attributes());
            let parent = Context::current();
            let span = tracer.build_with_context(builder, &parent);
            parent.with_span(span)
        }))
    }

    /// Runs `work` with this span as the parent of the spans it opens.
    pub fn scope<F: Future>(&self, work: F) -> impl Future<Output = F::Output> + use<F> {
        work.with_context(self.0.clone().unwrap_or_default())
    }

    pub fn ok(&self) {
        if let Some(context) = &self.0 {
            context.span().set_status(Status::Ok);
        }
    }

    /// `code` is one of ours: a message can carry a secret or personal data.
    pub fn fail(&self, code: &str) {
        if let Some(context) = &self.0 {
            context.span().set_status(Status::error(code.to_owned()));
        }
    }
}

/// Names a new root run and opens the span of its start. Its subworkflow runs
/// copy the id, so every insert of a root run takes it from here.
pub fn start_root_run(run_id: &str, org_id: &str, version_id: &str) -> (String, Span) {
    let trace_id = uuid::Uuid::new_v4().to_string();
    let span = run_start_span(run_id, org_id, version_id, &trace_id);
    (trace_id, span)
}

pub fn run_start_span(run_id: &str, org_id: &str, version_id: &str, trace_id: &str) -> Span {
    Span::open("run.start", SpanKind::Internal, || {
        vec![
            KeyValue::new("janusly.run_id", run_id.to_owned()),
            KeyValue::new("janusly.org_id", org_id.to_owned()),
            KeyValue::new("janusly.workflow_version_id", version_id.to_owned()),
            KeyValue::new("janusly.trace_id", trace_id.to_owned()),
        ]
    })
}

/// `trace_id` is the one the run page shows; it links every step of a run.
pub fn node_span(claim: &ClaimedNodeRow, node_type: &str, trace_id: Option<&str>) -> Span {
    Span::open("node.execute", SpanKind::Internal, || {
        let mut attributes = vec![
            KeyValue::new("janusly.run_id", claim.run_id.clone()),
            KeyValue::new("janusly.node_id", claim.node_id.clone()),
            KeyValue::new("janusly.node_type", node_type.to_owned()),
            KeyValue::new("janusly.attempt", i64::from(claim.attempt)),
        ];
        attributes.extend(trace_id.map(|id| KeyValue::new("janusly.trace_id", id.to_owned())));
        attributes
    })
}

/* ------------------------------ Statement spans ---------------------------- */

/// One client span per SQL statement of a request or a step, made from the
/// event SQLx sends when a statement ends. It keeps the verb and the duration.
struct StatementSpans;

/// `JANUSLY_DB_TRACING=off` leaves these out; they need an exporter in any case.
/// A filter turns the layer off: with a `None` layer, `tracing::enabled!` says
/// yes to everything, and the panic hook relies on it.
pub fn statement_spans<S>() -> impl Layer<S>
where
    S: Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    let exporter = env("OTEL_EXPORTER").is_some_and(|kind| kind != "none");
    let off = env("JANUSLY_DB_TRACING")
        .is_some_and(|value| matches!(value.to_lowercase().as_str(), "off" | "false"));
    let level = if exporter && !off {
        LevelFilter::DEBUG
    } else {
        LevelFilter::OFF
    };
    StatementSpans.with_filter(Targets::new().with_target("sqlx::query", level))
}

impl<S: Subscriber> Layer<S> for StatementSpans {
    fn on_event(&self, event: &Event<'_>, _: LayerContext<'_, S>) {
        let parent = Context::current();
        let (Some(tracer), true) = (TRACER.get(), parent.has_active_span()) else {
            return;
        };
        let mut statement = Statement::default();
        event.record(&mut statement);
        let ended = SystemTime::now();
        let builder = SpanBuilder::from_name(statement.name)
            .with_kind(SpanKind::Client)
            .with_start_time(ended.checked_sub(statement.elapsed).unwrap_or(ended))
            .with_attributes([KeyValue::new("db.system", "postgresql")]);
        tracer
            .build_with_context(builder, &parent)
            .end_with_timestamp(ended);
    }
}

struct Statement {
    name: &'static str,
    elapsed: Duration,
}

impl Default for Statement {
    fn default() -> Self {
        Self {
            name: "db.sql",
            elapsed: Duration::ZERO,
        }
    }
}

impl Visit for Statement {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "summary" {
            let verb = value.split_whitespace().next().unwrap_or_default();
            self.name = match verb.to_ascii_uppercase().as_str() {
                "SELECT" => "db.SELECT",
                "INSERT" => "db.INSERT",
                "UPDATE" => "db.UPDATE",
                "DELETE" => "db.DELETE",
                "WITH" => "db.WITH",
                _ => "db.sql",
            };
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "elapsed_secs" {
            self.elapsed = Duration::try_from_secs_f64(value).unwrap_or_default();
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn Debug) {}
}

/* -------------------------------- Requests --------------------------------- */

/// Which requests get a line. A line for each one is a write on the hot path,
/// so the default keeps failures and slow requests.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AccessLog {
    All,
    Errors,
    Off,
}

static ACCESS_LOG: LazyLock<AccessLog> =
    LazyLock::new(|| AccessLog::parse(&env("JANUSLY_ACCESS_LOG").unwrap_or_default()));

impl AccessLog {
    fn parse(value: &str) -> Self {
        match value.to_lowercase().as_str() {
            "all" => Self::All,
            "off" | "none" => Self::Off,
            _ => Self::Errors,
        }
    }

    fn logs(self, status: Option<u16>, elapsed: Duration) -> bool {
        match self {
            Self::All => true,
            Self::Off => false,
            Self::Errors => status.is_none_or(|code| code >= 400) || elapsed >= SLOW_REQUEST,
        }
    }
}

/// One request: its span and its log line. It shows the route template, never
/// the path or the query. Dropped before `finish`, because the caller left or
/// the handler panicked, it reports `aborted`.
pub(crate) struct RequestLog {
    method: &'static str,
    pattern: String,
    request_id: String,
    probe: bool,
    span: Span,
    started: Instant,
    finished: bool,
}

impl RequestLog {
    pub(crate) fn start(req: &Request<Body>, pattern: String, request_id: String) -> Self {
        let method = match *req.method() {
            Method::GET => "GET",
            Method::HEAD => "HEAD",
            Method::POST => "POST",
            Method::PUT => "PUT",
            Method::PATCH => "PATCH",
            Method::DELETE => "DELETE",
            _ => "_OTHER",
        };
        let route = req.extensions().get::<MatchedPath>();
        let probe =
            route.is_some_and(|route| matches!(route.as_str(), "/health" | "/healthz" | "/readyz"));
        let span = Span::open(pattern.clone(), SpanKind::Server, || {
            let mut attributes = vec![
                KeyValue::new("http.request.method", method),
                KeyValue::new("janusly.request_id", request_id.clone()),
            ];
            if let Some((_, route)) = pattern.split_once(' ') {
                attributes.push(KeyValue::new("http.route", route.to_owned()));
            }
            attributes
        });
        Self {
            method,
            pattern,
            request_id,
            probe,
            span,
            started: Instant::now(),
            finished: false,
        }
    }

    pub(crate) fn scope<F: Future>(&self, work: F) -> impl Future<Output = F::Output> + use<F> {
        self.span.scope(work)
    }

    /// Call it when the response is ready; the body of a stream comes later.
    pub(crate) fn finish(mut self, res: &Response<Body>) -> Duration {
        self.finished = true;
        let elapsed = self.started.elapsed();
        let status = res.status().as_u16();
        if let Some(context) = &self.span.0 {
            let code = KeyValue::new("http.response.status_code", i64::from(status));
            context.span().set_attribute(code);
        }
        if status >= 500 {
            let reason = res.status().canonical_reason();
            self.span.fail(reason.unwrap_or("server error"));
        }
        self.log(Some(status), res.body().size_hint().exact(), elapsed);
        elapsed
    }

    fn log(&self, status: Option<u16>, bytes: Option<u64>, elapsed: Duration) {
        if self.probe || !ACCESS_LOG.logs(status, elapsed) {
            return;
        }
        tracing::info!(
            method = self.method,
            pattern = self.pattern,
            status,
            outcome = status.is_none().then_some(ABORTED),
            bytes,
            duration_ms = elapsed.as_millis() as u64,
            request_id = self.request_id,
            "http request"
        );
    }
}

impl Drop for RequestLog {
    fn drop(&mut self) {
        if !self.finished {
            self.span.fail(ABORTED);
            self.log(None, None, self.started.elapsed());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_access_log_keeps_failures_and_slow_requests_by_default() {
        let fast = Duration::from_millis(5);
        for (value, ok, failed, slow) in [
            ("", false, true, true),
            ("sometimes", false, true, true),
            ("ALL", true, true, true),
            ("off", false, false, false),
            ("none", false, false, false),
        ] {
            let policy = AccessLog::parse(value);
            assert_eq!(policy.logs(Some(200), fast), ok, "{value}");
            assert_eq!(policy.logs(Some(404), fast), failed, "{value}");
            assert_eq!(policy.logs(None, fast), failed, "{value}");
            assert_eq!(policy.logs(Some(200), SLOW_REQUEST), slow, "{value}");
        }
    }

    #[test]
    fn the_traces_endpoint_is_exact_and_the_general_one_is_a_base() {
        let url = |traces: Option<&str>, base: Option<&str>| {
            export_endpoint(traces.map(str::to_owned), base.map(str::to_owned))
                .map(|url| url.to_string())
        };
        assert_eq!(url(None, None).unwrap(), "http://localhost:4318/v1/traces");
        let base = Some("https://collector.test/otlp/");
        assert_eq!(
            url(None, base).unwrap(),
            "https://collector.test/otlp/v1/traces"
        );
        assert_eq!(
            url(Some("http://collector.test/custom"), base).unwrap(),
            "http://collector.test/custom"
        );
        for wrong in ["collector.test:4318", "ftp://user:SECRET@collector.test"] {
            assert!(!url(Some(wrong), None).unwrap_err().contains("SECRET"));
        }
    }

    #[test]
    fn export_headers_are_decoded_and_marked_as_secret() {
        let headers = export_headers(Some("Authorization=Basic%20abc==, x-scope=7")).unwrap();
        assert_eq!(headers["authorization"], "Basic abc==");
        assert!(headers["authorization"].is_sensitive());
        assert_eq!(headers["x-scope"], "7");
        for wrong in ["SECRET", "bad name=SECRET", "x=SECRET%0a"] {
            assert!(!export_headers(Some(wrong)).unwrap_err().contains("SECRET"));
        }
    }
}

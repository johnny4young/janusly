use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use bytes::Bytes;
use janusly_core::rbac::{Role, public_run_event_actor_id, run_event_actor_kind_of};
use janusly_core::wire::{format_millis_utc, parse_events_cursor, raw_or_null};
use janusly_db::runs as db_runs;
use serde::Serialize;
use serde_json::value::RawValue;
use sqlx::PgPool;
use tokio::sync::{mpsc, watch};

use crate::auth::RouteGate;
use crate::response::{OpResult, write_versioned};
use crate::routes::authenticate_and_gate;
use crate::stream_hub::StreamHub;
use crate::{AppState, RequestId};

const STREAM_RETRY_HINT_MS: u64 = 3_000;
const STREAM_HEARTBEAT: Duration = Duration::from_secs(25);
const STREAM_TERMINAL_GRACE: Duration = Duration::from_secs(2);
const STREAM_CATCHUP_MAX: i32 = 500;
const STREAM_POLL_FALLBACK: Duration = Duration::from_secs(1);
const STREAM_POLL_FALLBACK_LISTEN_OK: Duration = Duration::from_secs(15);

const RUNS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};

#[derive(Serialize)]
struct RunEventActor {
    kind: &'static str,
    id: String,
}

#[derive(Serialize)]
struct StreamEventFrame {
    actor: RunEventActor,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    id: String,
    kind: &'static str,
    #[serde(rename = "nodeId")]
    node_id: Option<String>,
    payload: Box<RawValue>,
    r#type: String,
}

#[derive(Serialize)]
struct CatchupTruncatedFrame {
    kind: &'static str,
    replayed: usize,
}

#[derive(Serialize)]
struct RunStatusFrame<'a> {
    kind: &'static str,
    status: &'a str,
}

fn is_terminal_run_status(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "cancelled" | "timed_out")
}

async fn resolve_stream_cursor(
    pool: &PgPool,
    run_id: &str,
    org_id: &str,
    raw: &str,
) -> Result<i64, sqlx::Error> {
    if let Ok(seq) = raw.parse::<i64>()
        && seq >= 0
    {
        return Ok(seq);
    }
    let Some((_, event_id)) = parse_events_cursor(raw) else {
        return Ok(0);
    };
    Ok(
        db_runs::get_run_event_seq_for_org(pool, &event_id, run_id, org_id)
            .await?
            .unwrap_or(0),
    )
}

pub async fn stream_run(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(run_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };

    let Some(resolver) = state.auth.as_ref() else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    let pool = resolver.pool().clone();

    match db_runs::get_run(&pool, &run_id, &ctx.org_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return write_versioned(
                &req_id,
                OpResult::error(StatusCode::FORBIDDEN, "runs_forbidden", "Forbidden", None),
            );
        }
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    }

    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let cursor = match resolve_stream_cursor(&pool, &run_id, &ctx.org_id, last_event_id).await {
        Ok(c) => c,
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };

    let hub = state.stream_hub.clone();
    let shutdown = state.shutdown_rx.clone();
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);

    tokio::spawn(run_stream_loop(
        pool, hub, shutdown, run_id, ctx.org_id, cursor, tx,
    ));

    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        )
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"))
        .header(header::CONNECTION, HeaderValue::from_static("keep-alive"))
        .header("x-accel-buffering", HeaderValue::from_static("no"))
        .body(Body::new(StreamChannelBody { rx }))
        .expect("SSE response must build")
}

async fn send_frame(tx: &mpsc::Sender<Result<Bytes, std::io::Error>>, text: String) -> bool {
    tx.send(Ok(Bytes::from(text))).await.is_ok()
}

async fn run_stream_loop(
    pool: PgPool,
    hub: StreamHub,
    mut shutdown: watch::Receiver<bool>,
    run_id: String,
    org_id: String,
    mut cursor: i64,
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
) {
    if !send_frame(&tx, format!("retry: {STREAM_RETRY_HINT_MS}\n\n")).await {
        return;
    }
    if !send_frame(&tx, ": connected\n\n".to_owned()).await {
        return;
    }

    let mut sub = hub.subscribe(&run_id);
    let mut heartbeat = tokio::time::interval(STREAM_HEARTBEAT);
    // First tick fires immediately; consume it so heartbeats fire every 25s.
    heartbeat.tick().await;

    let mut last_status = String::new();
    let mut terminal_deadline: Option<tokio::time::Instant> = None;

    loop {
        if *shutdown.borrow() {
            return;
        }

        let rows = match db_runs::list_run_events_after_seq_for_org(
            &pool,
            &run_id,
            &org_id,
            cursor,
            STREAM_CATCHUP_MAX + 1,
        )
        .await
        {
            Ok(r) => r,
            Err(_) => return,
        };

        let truncated = rows.len() > STREAM_CATCHUP_MAX as usize;
        let page = if truncated {
            &rows[..STREAM_CATCHUP_MAX as usize]
        } else {
            &rows[..]
        };

        for row in page {
            let frame = StreamEventFrame {
                actor: RunEventActor {
                    kind: run_event_actor_kind_of(&row.actor),
                    id: public_run_event_actor_id(&row.actor),
                },
                created_at: row.created_at.map(format_millis_utc),
                id: row.id.clone(),
                kind: "event",
                node_id: row.node_id.clone(),
                payload: raw_or_null(row.payload.clone().map(|j| j.0)),
                r#type: row.r#type.clone(),
            };
            let Ok(data) = serde_json::to_string(&frame) else {
                return;
            };
            let msg = format!("id: {}\nevent: run-event\ndata: {data}\n\n", row.seq);
            if !send_frame(&tx, msg).await {
                return;
            }
            cursor = row.seq;
        }

        if truncated {
            let frame = CatchupTruncatedFrame {
                kind: "catchup-truncated",
                replayed: page.len(),
            };
            if let Ok(data) = serde_json::to_string(&frame) {
                let _ =
                    send_frame(&tx, format!("event: catchup-truncated\ndata: {data}\n\n")).await;
            }
            return;
        }

        if let Ok(Some(owner)) = db_runs::get_run_owner(&pool, &run_id).await
            && owner.status != last_status
        {
            last_status = owner.status.clone();
            let frame = RunStatusFrame {
                kind: "run.status",
                status: &owner.status,
            };
            if let Ok(data) = serde_json::to_string(&frame)
                && !send_frame(&tx, format!("event: run-status\ndata: {data}\n\n")).await
            {
                return;
            }
            if is_terminal_run_status(&owner.status) {
                terminal_deadline = Some(tokio::time::Instant::now() + STREAM_TERMINAL_GRACE);
            } else {
                terminal_deadline = None;
            }
        }

        let poll_fallback = if hub.is_listening() {
            STREAM_POLL_FALLBACK_LISTEN_OK
        } else {
            STREAM_POLL_FALLBACK
        };
        let fallback_sleep = tokio::time::sleep(poll_fallback);
        tokio::pin!(fallback_sleep);

        loop {
            let terminal_wait = async {
                match terminal_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                biased;
                _ = shutdown.changed() => return,
                _ = tx.closed() => return,
                _ = terminal_wait => return,
                wake = sub.recv() => {
                    if wake.is_none() {
                        return;
                    }
                    break;
                }
                _ = &mut fallback_sleep => {
                    break;
                }
                _ = heartbeat.tick() => {
                    if !send_frame(&tx, ": keep-alive\n\n".to_owned()).await {
                        return;
                    }
                }
            }
        }
    }
}

struct StreamChannelBody {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
}

impl hyper::body::Body for StreamChannelBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(hyper::body::Frame::data(bytes)))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

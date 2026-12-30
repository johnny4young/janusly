use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{mpsc, watch};

const RUN_EVENTS_CHANNEL: &str = "janusly_run_events";

#[derive(Clone)]
pub struct StreamHub {
    inner: Arc<HubInner>,
}

type SubscriberMap = HashMap<String, Vec<(u64, mpsc::Sender<()>)>>;

struct HubInner {
    subs: Mutex<SubscriberMap>,
    next_id: AtomicU64,
    listening: AtomicBool,
}

pub struct Subscription {
    run_id: String,
    id: u64,
    rx: mpsc::Receiver<()>,
    hub: StreamHub,
}

impl Subscription {
    pub async fn recv(&mut self) -> Option<()> {
        self.rx.recv().await
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(&self.run_id, self.id);
    }
}

impl Default for StreamHub {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamHub {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(HubInner {
                subs: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
                listening: AtomicBool::new(false),
            }),
        }
    }

    pub fn is_listening(&self) -> bool {
        self.inner.listening.load(Ordering::Relaxed)
    }

    pub fn subscribe(&self, run_id: &str) -> Subscription {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(1);
        {
            let mut subs = self.inner.subs.lock().expect("stream hub lock");
            subs.entry(run_id.to_owned()).or_default().push((id, tx));
        }
        Subscription {
            run_id: run_id.to_owned(),
            id,
            rx,
            hub: self.clone(),
        }
    }

    pub fn wake(&self, run_id: &str) {
        let subs = self.inner.subs.lock().expect("stream hub lock");
        if let Some(entries) = subs.get(run_id) {
            for (_, tx) in entries {
                let _ = tx.try_send(());
            }
        }
    }

    fn unsubscribe(&self, run_id: &str, id: u64) {
        let mut subs = self.inner.subs.lock().expect("stream hub lock");
        if let Some(entries) = subs.get_mut(run_id) {
            entries.retain(|(entry_id, _)| *entry_id != id);
            if entries.is_empty() {
                subs.remove(run_id);
            }
        }
    }

    /// Owns a dedicated PostgreSQL LISTEN connection until shutdown; disconnects
    /// degrade to per-subscriber polling and reconnect with 1-second backoff.
    pub async fn run_listener(self, pool: PgPool, mut shutdown: watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                return;
            }
            match PgListener::connect_with(&pool).await {
                Ok(mut listener) => {
                    if let Err(err) = listener.listen(RUN_EVENTS_CHANNEL).await {
                        tracing::warn!(error = %err, "stream hub LISTEN failed; falling back to poll");
                    } else {
                        self.inner.listening.store(true, Ordering::Relaxed);
                        loop {
                            tokio::select! {
                                biased;
                                _ = shutdown.changed() => {
                                    self.inner.listening.store(false, Ordering::Relaxed);
                                    return;
                                }
                                recv = listener.recv() => {
                                    match recv {
                                        Ok(notification) => {
                                            self.wake(notification.payload());
                                        }
                                        Err(err) => {
                                            tracing::warn!(error = %err, "stream hub notification error; reconnecting");
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        self.inner.listening.store(false, Ordering::Relaxed);
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "stream hub connect failed; falling back to poll");
                }
            }

            tokio::select! {
                _ = shutdown.changed() => return,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }
}

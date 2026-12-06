//! PostgreSQL LISTEN/NOTIFY wakeups with automatic reconnect and fallback tick.
use sqlx::{PgPool, Postgres, Transaction, postgres::PgListener};
use std::time::Duration;

/// Emits a transactional `NOTIFY` delivered atomically once the transaction commits.
pub async fn notify_tx(tx: &mut Transaction<'_, Postgres>, channel: &str) {
    let _ = sqlx::query("SELECT pg_notify($1, '')")
        .bind(channel)
        .execute(&mut **tx)
        .await;
}

/// Emits a best-effort `NOTIFY` directly on the pool.
pub async fn notify(pool: &PgPool, channel: &str) {
    let _ = sqlx::query("SELECT pg_notify($1, '')")
        .bind(channel)
        .execute(pool)
        .await;
}

/// Event-driven worker wakeup backed by `sqlx::postgres::PgListener` plus a fallback sweep.
pub struct PgWake {
    pool: PgPool,
    channel: &'static str,
    listener: Option<PgListener>,
    fallback: tokio::time::Interval,
}

impl PgWake {
    #[must_use]
    pub fn new(pool: PgPool, channel: &'static str, fallback: Duration) -> Self {
        let mut timer = tokio::time::interval(fallback);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            pool,
            channel,
            listener: None,
            fallback: timer,
        }
    }

    /// Waits for a `NOTIFY` on `channel` or the fallback timer, reconnecting transparently.
    pub async fn wait(&mut self) {
        if self.listener.is_none()
            && let Ok(mut listener) = PgListener::connect_with(&self.pool).await
            && listener.listen(self.channel).await.is_ok()
        {
            self.listener = Some(listener);
        }
        if let Some(listener) = &mut self.listener {
            tokio::select! {
                res = listener.recv() => {
                    if res.is_err() {
                        self.listener = None;
                    }
                }
                _ = self.fallback.tick() => {}
            }
        } else {
            self.fallback.tick().await;
        }
    }
}

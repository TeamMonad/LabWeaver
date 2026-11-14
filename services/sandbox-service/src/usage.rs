//! Sandbox usage: sessions overlapping `[from, to)`, executions created in the window and
//! `sessionSeconds = Σ(min(coalesce(deleted_at, now), to) − max(created_at, from))`.
use crate::{Error, api::ApiState, api::Context};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use contracts::sandbox::{
    SandboxUsageGroup, SandboxUsageQuery, SandboxUsageReport, SandboxUsageRow, UsageFormat,
};
use sqlx::Row;
use std::{collections::BTreeMap, fmt::Write, sync::Arc};
use time::OffsetDateTime;

const MAX_WINDOW_DAYS: i64 = 366;

/// Milliseconds of `[created, end)` inside `[from, to)`; zero when disjoint.
#[must_use]
pub fn overlap_millis(
    created: OffsetDateTime,
    end: OffsetDateTime,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> i128 {
    let start = created.max(from);
    let stop = end.min(to);
    if stop <= start {
        0
    } else {
        (stop - start).whole_milliseconds()
    }
}
/// One session's contribution to a group.
#[derive(Clone, Debug)]
pub struct SessionUsage {
    pub key: String,
    pub created_at: OffsetDateTime,
    pub deleted_at: Option<OffsetDateTime>,
    pub executions: u64,
}
/// Groups sessions by key; an open session ends at `now`. Rows are sorted by key.
#[must_use]
pub fn aggregate(
    sessions: impl IntoIterator<Item = SessionUsage>,
    from: OffsetDateTime,
    to: OffsetDateTime,
    now: OffsetDateTime,
) -> Vec<SandboxUsageRow> {
    let mut groups: BTreeMap<String, (u64, u64, i128)> = BTreeMap::new();
    for session in sessions {
        let millis = overlap_millis(
            session.created_at,
            session.deleted_at.unwrap_or(now),
            from,
            to,
        );
        // A session created inside the window but deleted at its creation instant still counts.
        if millis == 0 && !(session.created_at >= from && session.created_at < to) {
            continue;
        }
        let entry = groups.entry(session.key).or_default();
        entry.0 += 1;
        entry.1 += session.executions;
        entry.2 += millis;
    }
    groups
        .into_iter()
        .map(|(key, (sessions, executions, millis))| SandboxUsageRow {
            key,
            sessions,
            executions,
            session_seconds: u64::try_from(millis / 1000).unwrap_or(u64::MAX),
        })
        .collect()
}
fn csv_field(value: &str) -> String {
    // Leading formula characters are neutralised for spreadsheet consumers.
    let value = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if value.contains([',', '"', '\n', '\r']) || value.starts_with('\'') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}
#[must_use]
pub fn csv(rows: &[SandboxUsageRow]) -> String {
    let mut out = String::from("key,sessions,executions,sessionSeconds\n");
    for row in rows {
        let _ = writeln!(
            out,
            "{},{},{},{}",
            csv_field(&row.key),
            row.sessions,
            row.executions,
            row.session_seconds
        );
    }
    out
}
fn window(query: &SandboxUsageQuery) -> Result<(OffsetDateTime, OffsetDateTime), Error> {
    let (from, to) = (query.from.get(), query.to.get());
    if to <= from || to - from > time::Duration::days(MAX_WINDOW_DAYS) {
        return Err(Error::invalid(
            "Usage window requires from < to and at most 366 days",
        ));
    }
    Ok((from, to))
}
/// `consumer`: only that consumer's sessions; `None`: every session (admin).
async fn report(
    s: &ApiState,
    query: &SandboxUsageQuery,
    consumer: Option<&str>,
) -> Result<SandboxUsageReport, Error> {
    let (from, to) = window(query)?;
    let now: OffsetDateTime =
        sqlx::query_scalar("SELECT date_trunc('milliseconds',clock_timestamp())")
            .fetch_one(&s.store.pool)
            .await?;
    let rows = sqlx::query("SELECT s.consumer_id,s.client_id,s.project_id,s.binding_tenant,s.subject_id,s.profile_snapshot->>'name' AS profile,s.created_at,s.deleted_at,(SELECT count(*) FROM sandbox.execution_bindings e WHERE e.sandbox_id=s.id AND e.created_at>=$1 AND e.created_at<$2) AS executions FROM sandbox.sessions s WHERE s.created_at<$2 AND (s.deleted_at IS NULL OR s.deleted_at>=$1) AND ($3::text IS NULL OR s.binding_consumer=$3)")
        .bind(from)
        .bind(to)
        .bind(consumer)
        .fetch_all(&s.store.pool)
        .await?;
    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        let key = match query.group_by {
            SandboxUsageGroup::Consumer => row
                .try_get::<Option<uuid::Uuid>, _>("consumer_id")?
                .map_or_else(
                    || {
                        format!(
                            "client:{}",
                            row.try_get::<String, _>("client_id").unwrap_or_default()
                        )
                    },
                    |id| id.to_string(),
                ),
            SandboxUsageGroup::Project => row.try_get::<uuid::Uuid, _>("project_id")?.to_string(),
            SandboxUsageGroup::Subject => {
                let tenant: String = row.try_get("binding_tenant")?;
                let subject: String = row.try_get("subject_id")?;
                if tenant.is_empty() {
                    subject
                } else {
                    format!("{tenant}/{subject}")
                }
            }
            SandboxUsageGroup::Profile => row
                .try_get::<Option<String>, _>("profile")?
                .unwrap_or_default(),
        };
        sessions.push(SessionUsage {
            key,
            created_at: row.try_get("created_at")?,
            deleted_at: row.try_get("deleted_at")?,
            executions: u64::try_from(row.try_get::<i64, _>("executions")?).unwrap_or(0),
        });
    }
    Ok(SandboxUsageReport {
        from: query.from,
        to: query.to,
        group_by: query.group_by,
        items: aggregate(sessions, from, to, now),
    })
}
/// Platform admin; JSON or CSV over all consumers and interactive callers.
pub async fn admin(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Query(query): Query<SandboxUsageQuery>,
) -> Result<Response, Error> {
    if !c.actor.admin {
        return Err(Error::forbidden());
    }
    let report = report(&s, &query, None).await?;
    Ok(match query.format {
        UsageFormat::Json => Json(report).into_response(),
        UsageFormat::Csv => (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"sandbox-usage.csv\"",
                ),
            ],
            csv(&report.items),
        )
            .into_response(),
    })
}
/// External consumers only; always restricted to the calling consumer's own sessions.
pub async fn member(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Query(query): Query<SandboxUsageQuery>,
) -> Result<Json<SandboxUsageReport>, Error> {
    if c.actor.consumer.is_none() {
        return Err(Error::forbidden());
    }
    if !matches!(
        query.group_by,
        SandboxUsageGroup::Subject | SandboxUsageGroup::Project
    ) || query.format != UsageFormat::Json
    {
        return Err(Error::invalid(
            "Consumer usage supports groupBy=subject|project and JSON only",
        ));
    }
    Ok(Json(report(&s, &query, Some(&c.actor.consumer_key)).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Base 2026-11-14T10:00:00Z plus `millis`.
    fn at(millis: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_794_650_400)
            .unwrap_or_else(|_| unreachable!("valid timestamp"))
            + time::Duration::milliseconds(millis)
    }
    const MIN: i64 = 60_000;
    fn session(
        key: &str,
        created: OffsetDateTime,
        deleted: Option<OffsetDateTime>,
    ) -> SessionUsage {
        SessionUsage {
            key: key.into(),
            created_at: created,
            deleted_at: deleted,
            executions: 2,
        }
    }

    #[test]
    fn session_seconds_count_only_the_window_overlap() {
        let (from, to, now) = (at(0), at(60 * MIN), at(30 * MIN));
        let rows = aggregate(
            [
                // Starts before, ends inside: 15 minutes.
                session("a", at(-60 * MIN), Some(at(15 * MIN))),
                // Spans the whole window: 60 minutes.
                session("a", at(-120 * MIN), Some(at(120 * MIN))),
                // Still open: ends at now, 20 minutes.
                session("b", at(10 * MIN), None),
                // Entirely before the window: excluded.
                session("c", at(-120 * MIN), Some(at(-60 * MIN))),
                // Ends exactly at from: excluded.
                session("c", at(-60 * MIN), Some(from)),
            ],
            from,
            to,
            now,
        );
        assert_eq!(
            rows,
            vec![
                SandboxUsageRow {
                    key: "a".into(),
                    sessions: 2,
                    executions: 4,
                    session_seconds: 75 * 60
                },
                SandboxUsageRow {
                    key: "b".into(),
                    sessions: 1,
                    executions: 2,
                    session_seconds: 20 * 60
                },
            ]
        );
    }

    #[test]
    fn overlap_is_zero_when_disjoint_and_truncates_to_whole_seconds() {
        let (from, to) = (at(0), at(10_000));
        assert_eq!(overlap_millis(at(60 * MIN), at(120 * MIN), from, to), 0);
        let rows = aggregate([session("k", at(500), Some(at(2_000)))], from, to, to);
        assert_eq!(rows[0].session_seconds, 1);
    }

    #[test]
    fn csv_quotes_and_neutralises_formula_keys() {
        let text = csv(&[
            SandboxUsageRow {
                key: "tenant/a,b".into(),
                sessions: 1,
                executions: 0,
                session_seconds: 3,
            },
            SandboxUsageRow {
                key: "=cmd".into(),
                sessions: 1,
                executions: 1,
                session_seconds: 4,
            },
        ]);
        assert_eq!(
            text,
            "key,sessions,executions,sessionSeconds\n\"tenant/a,b\",1,0,3\n\"'=cmd\",1,1,4\n"
        );
    }
}

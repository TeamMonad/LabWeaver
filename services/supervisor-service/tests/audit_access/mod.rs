//! Audit, organization-administrator access and announcements through the
//! Supervisor API, plus the Keycloak login-event pull against the loopback realm.
use super::{Fixture, fake_keycloak::FakeKeycloak, service_token, subject_of};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use http::StatusCode;
use serde_json::{Value, json};
use supervisor_service::audit::pull_login_events;
use test_support::{TestResult, postgres};
use uuid::Uuid;

/// `(kind, actor_subject, client_id, client_ip, detail)` of a stored audit event.
type StoredEvent = (String, String, Option<String>, Option<String>, Value);

fn now_ms() -> i64 {
    i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX)
}
/// Now plus `offset`, as a millisecond UTC timestamp string.
fn at(offset: time::Duration) -> TestResult<String> {
    let value = time::OffsetDateTime::now_utc() + offset;
    let value = value.replace_nanosecond(value.nanosecond() / 1_000_000 * 1_000_000)?;
    Ok(contracts::UtcTimestamp::from_utc(value)?.to_string())
}
/// The client (`azp`) that issued a caller token.
fn client_of(token: &str) -> TestResult<String> {
    let payload = token.split('.').nth(1).ok_or("token payload")?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    Ok(claims["azp"].as_str().ok_or("azp")?.to_owned())
}
fn id_of(object: &Value) -> TestResult<Uuid> {
    Ok(Uuid::parse_str(object["id"].as_str().ok_or("id")?)?)
}
/// Posts a gateway terminal connection of `caller` (whose token names the client)
/// as the service identity; `actorKind` is left for the Supervisor to derive.
async fn connection(f: &Fixture, project: Uuid, caller: &str, object: &str) -> TestResult<Value> {
    let subject = subject_of(f, caller).await?;
    let event = json!({
        "eventId": Uuid::now_v7(), "at": at(time::Duration::ZERO)?, "kind": "terminal_connect",
        "actorIssuer": f.issuer, "actorSubject": subject, "actorClientId": client_of(caller)?,
        "actorKind": null, "clientIp": "10.1.2.3", "projectId": project, "resourceId": null,
        "object": object, "detail": {},
    });
    let (status, body) = f
        .request(
            &service_token()?,
            "POST",
            "/internal/v1/audit-events",
            None,
            None,
            event.clone(),
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    Ok(event)
}
fn items(page: &Value) -> TestResult<&Vec<Value>> {
    Ok(page["items"].as_array().ok_or("items")?)
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "three pulls over one cursor")]
async fn login_event_pull_advances_its_cursor_pages_and_records_last_login() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let kc = FakeKeycloak::start().await?;
        let admin = kc.admin(f.keys.clone()).await?;
        let subject_b = subject_of(&f, &f.b).await?;
        let now = now_ms();
        let event = |id: String, kind: &str, ms: i64| json!({
            "id": id, "time": ms, "type": kind, "realmId": "fake", "clientId": "labweaver-web",
            "userId": subject_b, "ipAddress": "10.0.0.7", "details": {"username": "user-b"},
        });
        let mut failed = event("failed".into(), "LOGIN_ERROR", now - 60_000);
        failed["error"] = json!("invalid_user_credentials");
        kc.with(|r| r.events.extend([
            // Before the first pull's one-day look-back.
            event("old".into(), "LOGIN", now - 30 * 3_600_000),
            event("login".into(), "LOGIN", now - 120_000),
            failed,
        ]));
        let before = now_ms();
        assert_eq!(pull_login_events(&pool, &admin, &f.issuer).await?, 2);
        let after = now_ms();
        let queries = kc.with(|r| r.event_queries.clone());
        let values = |query: &[(String, String)], key: &str| -> Vec<String> {
            query.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect()
        };
        assert_eq!(queries.len(), 1);
        assert_eq!(values(&queries[0], "type"), ["LOGIN", "LOGIN_ERROR", "LOGOUT", "UPDATE_PASSWORD"]);
        let from: i64 = values(&queries[0], "dateFrom").first().ok_or("dateFrom")?.parse()?;
        assert!((before - 86_400_000..=after - 86_400_000).contains(&from), "{from}");
        let stored: Vec<StoredEvent> = sqlx::query_as("SELECT kind,actor_subject,client_id,host(client_ip),detail FROM platform.audit_events ORDER BY at")
            .fetch_all(&pool).await?;
        let login = |kind: &str, detail: Value| (kind.to_owned(), subject_b.clone(), Some("labweaver-web".to_owned()), Some("10.0.0.7".to_owned()), detail);
        assert_eq!(stored, vec![
            login("auth.login", json!({"type": "LOGIN", "username": "user-b"})),
            login("auth.login_error", json!({"type": "LOGIN_ERROR", "username": "user-b", "error": "invalid_user_credentials"})),
        ]);
        let last_login = || {
            let pool = pool.clone();
            let (issuer, subject) = (f.issuer.clone(), subject_b.clone());
            async move {
                sqlx::query_scalar::<_, Option<i64>>("SELECT (extract(epoch FROM last_login_at)*1000)::bigint FROM platform.accounts WHERE issuer=$1 AND subject=$2")
                    .bind(issuer).bind(subject).fetch_one(&pool).await
            }
        };
        assert_eq!(last_login().await?, Some(now - 120_000));
        let cursor = || {
            let pool = pool.clone();
            async move { sqlx::query_scalar::<_, i64>("SELECT value FROM platform.worker_cursors WHERE name='keycloak_events'").fetch_one(&pool).await }
        };
        assert_eq!(cursor().await?, now - 60_000);

        // The next pull starts at the newest event time, so an event in the same
        // millisecond is kept and the overlapping one is not stored twice.
        kc.with(|r| r.events.push(event("relogin".into(), "LOGIN", now - 60_000)));
        assert_eq!(pull_login_events(&pool, &admin, &f.issuer).await?, 1);
        let queries = kc.with(|r| r.event_queries.clone());
        assert_eq!(values(&queries[1], "dateFrom"), [(now - 60_000).to_string()]);
        assert_eq!(last_login().await?, Some(now - 60_000));

        // More than one page: the pull reads on until a short page.
        kc.with(|r| r.events.extend((0..501).map(|i| event(format!("logout-{i}"), "LOGOUT", now - 30_000 + i))));
        assert_eq!(pull_login_events(&pool, &admin, &f.issuer).await?, 501);
        let queries = kc.with(|r| r.event_queries.clone());
        assert_eq!(queries.len(), 4);
        assert_eq!(queries[2..].iter().map(|q| values(q, "first")).collect::<Vec<_>>(), [["0"], ["500"]]);
        assert!(queries[2..].iter().all(|q| values(q, "dateFrom") == [(now - 60_000).to_string()]));
        assert_eq!(cursor().await?, now - 30_000 + 500);
        assert_eq!(last_login().await?, Some(now - 60_000));

        let (status, page) = f.request(&f.admin, "GET", "/api/v1/admin/audit?kind=auth.login", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let logins: Vec<(&str, &str)> = items(&page)?.iter().map(|e| (e["actorSubject"].as_str().unwrap_or(""), e["actorKind"].as_str().unwrap_or(""))).collect();
        assert_eq!(logins, [(subject_b.as_str(), "user"); 2]);
        let (status, _) = f.request(&f.b, "GET", "/api/v1/admin/audit?kind=auth.login", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn project_audit_is_visible_only_to_owners_and_platform_admins() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (subject_a, subject_b) = (subject_of(&f, &f.a).await?, subject_of(&f, &f.b).await?);
        let project = id_of(&f.create("audit-owned", "audit-owned").await?)?;
        let other = id_of(&f.create("audit-other", "audit-other").await?)?;
        let (status, _) = f
            .request(
                &f.a,
                "POST",
                &format!("/api/v1/projects/{project}/members"),
                Some("audit-viewer"),
                None,
                json!({"issuer": f.issuer, "subjectId": subject_b, "role": "viewer"}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let event = connection(&f, project, &f.b, "terminal-1").await?;
        // Gateway retries reuse the eventId and are stored once.
        let (status, _) = f
            .request(
                &service_token()?,
                "POST",
                "/internal/v1/audit-events",
                None,
                None,
                event,
            )
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        connection(&f, other, &f.a, "terminal-2").await?;

        let audit = format!("/api/v1/projects/{project}/audit");
        let (status, problem) = f
            .request(&f.b, "GET", &audit, None, None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        let (status, _) = f
            .request(
                &f.b,
                "GET",
                &format!("/api/v1/projects/{other}/audit"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        for token in [&f.a, &f.admin] {
            let (status, page) = f
                .request(token, "GET", &audit, None, None, Value::Null)
                .await?;
            assert_eq!(status, StatusCode::OK, "{page}");
            let events = items(&page)?;
            assert!(
                events.iter().all(|e| e["projectId"] == project.to_string()),
                "{page}"
            );
            let connects: Vec<(&str, &str, &str)> = events
                .iter()
                .filter(|e| e["kind"] == "terminal_connect")
                .map(|e| {
                    (
                        e["actorSubject"].as_str().unwrap_or(""),
                        e["actorKind"].as_str().unwrap_or(""),
                        e["clientIp"].as_str().unwrap_or(""),
                    )
                })
                .collect();
            assert_eq!(
                connects,
                [(subject_b.as_str(), "user", "10.1.2.3")],
                "{page}"
            );
            // Project changes made through the Supervisor are part of the project's audit.
            assert!(
                events
                    .iter()
                    .any(|e| e["kind"] == "operation" && e["actorSubject"] == subject_a.as_str()),
                "{page}"
            );
        }
        let (status, _) = f
            .request(&f.a, "GET", "/api/v1/admin/audit", None, None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, page) = f
            .request(
                &f.admin,
                "GET",
                "/api/v1/admin/audit?kind=terminal_connect",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(items(&page)?.len(), 2, "{page}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one organization administrator's lifecycle"
)]
async fn organization_admins_see_and_operate_org_projects_but_never_manage_them() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (subject_a, subject_b) = (subject_of(&f, &f.a).await?, subject_of(&f, &f.b).await?);
        let tag = Uuid::now_v7().simple().to_string();
        let (status, college) = f
            .request(
                &f.admin,
                "POST",
                "/api/v1/admin/organizations",
                Some("org-college"),
                None,
                json!({"parentId": null, "name": format!("学院 {tag}"), "kind": "college"}),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{college}");
        let college = id_of(&college)?;
        let (status, group) = f
            .request(
                &f.admin,
                "POST",
                "/api/v1/admin/organizations",
                Some("org-group"),
                None,
                json!({"parentId": college, "name": format!("课题组 {tag}"), "kind": "group"}),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{group}");
        let group = id_of(&group)?;
        let (status, problem) = f
            .request(
                &f.a,
                "POST",
                "/api/v1/projects",
                Some("org-outsider"),
                None,
                json!({"name": "org-project", "description": null, "organizationId": group}),
            )
            .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
        let (status, _) = f
            .request(
                &f.admin,
                "POST",
                &format!("/api/v1/admin/organizations/{group}/members"),
                Some("org-member-a"),
                None,
                json!({"issuer": f.issuer, "subjectId": subject_a}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        // B administers the parent college, which covers its groups.
        let (status, _) = f
            .request(
                &f.admin,
                "POST",
                &format!("/api/v1/admin/organizations/{college}/admins"),
                Some("org-admin-b"),
                None,
                json!({"issuer": f.issuer, "subjectId": subject_b}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, project) = f
            .request(
                &f.a,
                "POST",
                "/api/v1/projects",
                Some("org-project"),
                None,
                json!({"name": "org-project", "description": null, "organizationId": group}),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{project}");
        let project = id_of(&project)?;
        let personal = id_of(&f.create("org-personal", "org-personal").await?)?;
        let path = format!("/api/v1/projects/{project}");

        let (status, page) = f
            .request(
                &f.b,
                "GET",
                "/api/v1/projects?limit=100",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let listed: Vec<(&str, &Value)> = items(&page)?
            .iter()
            .map(|p| (p["id"].as_str().unwrap_or(""), &p["access"]))
            .collect();
        assert_eq!(
            listed,
            [(
                project.to_string().as_str(),
                &json!({"role": "org_admin", "viaOrganizationAdmin": true})
            )],
            "{page}"
        );
        let (status, _) = f
            .request(
                &f.b,
                "GET",
                &format!("/api/v1/projects/{personal}"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, body) = f
            .request(&f.b, "GET", &path, None, None, Value::Null)
            .await?;
        assert_eq!(
            (status, body["effectiveRole"].clone()),
            (StatusCode::OK, json!("org_admin")),
            "{body}"
        );
        let (status, members) = f
            .request(
                &f.b,
                "GET",
                &format!("{path}/members"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{members}");
        // Never members, deletion or the owner-only audit.
        let (status, problem) = f
            .request(
                &f.b,
                "POST",
                &format!("{path}/members"),
                Some("org-self-owner"),
                None,
                json!({"issuer": f.issuer, "subjectId": subject_b, "role": "owner"}),
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        let (status, problem) = f
            .request(
                &f.b,
                "DELETE",
                &path,
                Some("org-delete"),
                Some(1),
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        let (status, _) = f
            .request(
                &f.b,
                "GET",
                &format!("{path}/audit"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // A connection by an organization administrator is audited as such.
        connection(&f, project, &f.b, "org-console").await?;
        let (status, page) = f
            .request(
                &f.admin,
                "GET",
                "/api/v1/admin/audit?actorKind=org_admin",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let audited: Vec<(&str, &str)> = items(&page)?
            .iter()
            .map(|e| {
                (
                    e["actorSubject"].as_str().unwrap_or(""),
                    e["object"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(audited, [(subject_b.as_str(), "org-console")], "{page}");

        // A membership role wins; the organization path is still reported.
        let (status, _) = f
            .request(
                &f.a,
                "POST",
                &format!("{path}/members"),
                Some("org-viewer-b"),
                None,
                json!({"issuer": f.issuer, "subjectId": subject_b, "role": "viewer"}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = f
            .request(&f.b, "GET", &path, None, None, Value::Null)
            .await?;
        assert_eq!(
            body["access"],
            json!({"role": "viewer", "viaOrganizationAdmin": true}),
            "{body}"
        );
        let (status, _) = f
            .request(
                &f.a,
                "DELETE",
                &format!("{path}/members/{subject_b}?issuer={}", f.issuer),
                Some("org-viewer-gone"),
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = f
            .request(
                &f.admin,
                "DELETE",
                &format!(
                    "/api/v1/admin/organizations/{college}/admins/{subject_b}?issuer={}",
                    f.issuer
                ),
                Some("org-admin-gone"),
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = f
            .request(&f.b, "GET", &path, None, None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, page) = f
            .request(
                &f.b,
                "GET",
                "/api/v1/projects?limit=100",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert!(items(&page)?.is_empty(), "{page}");
        Ok(())
    })
    .await
}

/// Posts an announcement running from `hours.0` to `hours.1` hours from now.
async fn announce(
    f: &Fixture,
    token: &str,
    key: &str,
    hours: (i64, i64),
    disruptive: bool,
    reason: Option<&str>,
) -> TestResult<(StatusCode, Value)> {
    let body = json!({
        "title": format!("维护 {key}"), "body": "节点升级",
        "startsAt": at(time::Duration::hours(hours.0))?, "endsAt": at(time::Duration::hours(hours.1))?,
        "disruptive": disruptive, "emergencyReason": reason,
    });
    f.request(
        token,
        "POST",
        "/api/v1/admin/announcements",
        Some(key),
        None,
        body,
    )
    .await
}
/// IDs of the banners a user sees now, sorted.
async fn current_announcements(f: &Fixture) -> TestResult<Vec<String>> {
    let (status, list) = f
        .request(
            &f.a,
            "GET",
            "/api/v1/announcements",
            None,
            None,
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let mut ids: Vec<String> = list
        .as_array()
        .ok_or("announcements")?
        .iter()
        .filter_map(|a| a["id"].as_str().map(str::to_owned))
        .collect();
    ids.sort();
    Ok(ids)
}
#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one announcement window table")]
async fn disruptive_maintenance_needs_24_hours_notice_or_an_emergency_reason() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (subject_a, subject_b) = (subject_of(&f, &f.a).await?, subject_of(&f, &f.b).await?);
        let (status, problem) = announce(&f, &f.a, "ann-user", (30, 32), true, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        for (key, reason) in [("ann-short", None), ("ann-blank-reason", Some("  "))] {
            let (status, problem) = announce(&f, &f.admin, key, (1, 3), true, reason).await?;
            assert_eq!((status, problem["diagnosticCode"].clone()), (StatusCode::UNPROCESSABLE_ENTITY, json!("invalid_argument")), "{problem}");
            assert!(problem["detail"].as_str().is_some_and(|d| d.contains("24 hours")), "{problem}");
        }
        let (status, problem) = announce(&f, &f.admin, "ann-reversed", (30, 29), true, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
        let (status, emergency) = announce(&f, &f.admin, "ann-emergency", (1, 3), true, Some(" 存储故障 ")).await?;
        assert_eq!(status, StatusCode::CREATED, "{emergency}");
        assert_eq!(emergency["emergencyReason"], "存储故障");
        let (status, planned) = announce(&f, &f.admin, "ann-planned", (25, 27), true, None).await?;
        assert_eq!(status, StatusCode::CREATED, "{planned}");
        let (status, notice) = announce(&f, &f.admin, "ann-notice", (1, 3), false, None).await?;
        assert_eq!(status, StatusCode::CREATED, "{notice}");

        // Banners: upcoming disruptive maintenance shows ahead of time, other
        // notices only once they start.
        let mut expected: Vec<String> = [&emergency, &planned].iter().filter_map(|a| a["id"].as_str().map(str::to_owned)).collect();
        expected.sort();
        assert_eq!(current_announcements(&f).await?, expected);
        // Every active account is notified once per announcement; disabled accounts are not.
        let notified = |subject: String| {
            let pool = pool.clone();
            async move { sqlx::query_scalar::<_, i64>("SELECT count(*) FROM platform.notifications WHERE kind='announcement' AND subject=$1").bind(subject).fetch_one(&pool).await }
        };
        assert_eq!((notified(subject_a.clone()).await?, notified(subject_b.clone()).await?), (3, 3));
        let account_b: Uuid = sqlx::query_scalar("SELECT id FROM platform.accounts WHERE issuer=$1 AND subject=$2").bind(&f.issuer).bind(&subject_b).fetch_one(&pool).await?;
        let (status, _) = f.request(&f.admin, "POST", &format!("/api/v1/admin/accounts/{account_b}/disable"), Some("ann-disable-b"), None, Value::Null).await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        let (status, _) = announce(&f, &f.admin, "ann-after-disable", (48, 50), true, None).await?;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!((notified(subject_a).await?, notified(subject_b).await?), (4, 3));

        let withdraw = format!("/api/v1/admin/announcements/{}", emergency["id"].as_str().ok_or("id")?);
        let (status, withdrawn) = f.request(&f.admin, "DELETE", &withdraw, Some("ann-withdraw"), None, Value::Null).await?;
        assert_eq!(status, StatusCode::OK, "{withdrawn}");
        assert!(withdrawn["withdrawnAt"].is_string(), "{withdrawn}");
        let remaining = current_announcements(&f).await?;
        assert!(!remaining.contains(&emergency["id"].as_str().unwrap_or_default().to_owned()));
        assert!(remaining.contains(&planned["id"].as_str().unwrap_or_default().to_owned()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn organization_conflicts_have_specific_diagnostics() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool).await?;
        let tag = Uuid::now_v7().simple().to_string();
        let (status, college) = f.request(&f.admin, "POST", "/api/v1/admin/organizations", Some("conflict-college"), None,
            json!({"parentId": null, "name": format!("学院 {tag}"), "kind": "college"})).await?;
        assert_eq!(status, StatusCode::CREATED, "{college}");
        let (status, group) = f.request(&f.admin, "POST", "/api/v1/admin/organizations", Some("conflict-group"), None,
            json!({"parentId": id_of(&college)?, "name": format!("课题组 {tag}"), "kind": "group"})).await?;
        assert_eq!(status, StatusCode::CREATED, "{group}");
        let (college_id, group_id) = (id_of(&college)?, id_of(&group)?);
        let revision = college["revision"].as_u64().ok_or("revision")?;
        let (status, problem) = f.request(&f.admin, "DELETE", &format!("/api/v1/admin/organizations/{college_id}"), Some("conflict-delete"), Some(revision), Value::Null).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert_eq!(problem["diagnosticCode"], "organization_not_empty");
        assert_eq!(problem["violations"][0]["field"], "projectReference", "{problem}");
        assert_eq!(problem["violations"][0]["message"], format!("supervisor organization {group_id}"), "{problem}");
        let rule = json!({"attribute": "department", "value": format!("dept-{tag}")});
        let (status, created) = f.request(&f.admin, "POST", &format!("/api/v1/admin/organizations/{college_id}/rules"), Some("conflict-rule"), None, rule.clone()).await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let (status, problem) = f.request(&f.admin, "POST", &format!("/api/v1/admin/organizations/{group_id}/rules"), Some("conflict-rule-again"), None, rule).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert_eq!(problem["diagnosticCode"], "org_rule_duplicate");
        assert_eq!(problem["violations"][0], json!({"field": "value", "code": "org_rule_duplicate", "message": college_id.to_string()}));
        Ok(())
    })
    .await
}

//! Account commands and retention driven through `AccountWorker` against the
//! loopback Keycloak realm and Resource stand-in, with the real stage database.
use super::{Fixture, fake_keycloak::FakeKeycloak, register_cluster, subject_of};
use http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeSet;
use supervisor_service::accounts::AccountWorker;
use test_support::{TestResult, postgres};
use uuid::Uuid;

/// Runs the worker until nothing is due; a failed command is rescheduled into the future.
async fn drain(worker: &AccountWorker, pool: &PgPool) -> TestResult<usize> {
    let mut ran = 0;
    while worker.tick(pool).await? {
        ran += 1;
        if ran > 100 {
            return Err("account worker never became idle".into());
        }
    }
    Ok(ran)
}
/// Makes the pending commands of `operation` due now instead of after their backoff.
async fn due_now(pool: &PgPool, operation: Uuid) -> TestResult {
    sqlx::query("UPDATE platform.account_commands SET next_attempt_at=now() WHERE operation_id=$1 AND completed_at IS NULL")
        .bind(operation).execute(pool).await?;
    Ok(())
}
/// `(step, attempts, completed, last_error)` of the single command of `operation`.
async fn command(pool: &PgPool, operation: Uuid) -> TestResult<(i16, i32, bool, Option<String>)> {
    Ok(sqlx::query_as("SELECT step,attempts,completed_at IS NOT NULL,last_error FROM platform.account_commands WHERE operation_id=$1")
        .bind(operation).fetch_one(pool).await?)
}
fn operation_id(accepted: &Value) -> TestResult<Uuid> {
    Ok(Uuid::parse_str(
        accepted["operationId"].as_str().ok_or("operationId")?,
    )?)
}
fn username() -> String {
    format!("m8w{}", Uuid::now_v7().simple())
}
async fn account(pool: &PgPool, username: &str) -> TestResult<(Uuid, String, Option<String>)> {
    Ok(
        sqlx::query_as("SELECT id,status,subject FROM platform.accounts WHERE username=$1")
            .bind(username)
            .fetch_one(pool)
            .await?,
    )
}
async fn operation(f: &Fixture, token: &str, id: Uuid) -> TestResult<(StatusCode, Value)> {
    f.request(
        token,
        "GET",
        &format!("/api/v1/projects/operations/{id}"),
        None,
        None,
        Value::Null,
    )
    .await
}
/// Creates an account through the admin API and returns its operation.
async fn create_account(f: &Fixture, username: &str, role: &str) -> TestResult<Uuid> {
    let (status, accepted) = f
        .request(
            &f.admin,
            "POST",
            "/api/v1/admin/accounts",
            Some(&format!("create-{username}")),
            None,
            json!({"username": username, "displayName": "测试用户", "email": null, "role": role}),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    operation_id(&accepted)
}
async fn account_action(f: &Fixture, id: Uuid, action: &str, key: &str) -> TestResult<Uuid> {
    let (status, accepted) = f
        .request(
            &f.admin,
            "POST",
            &format!("/api/v1/admin/accounts/{id}/{action}"),
            Some(key),
            None,
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    operation_id(&accepted)
}

#[tokio::test]
async fn account_create_provisions_realm_user_with_teacher_role_and_reveals_password_once()
-> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let kc = FakeKeycloak::start().await?;
        let worker = kc.worker(f.keys.clone(), &f.issuer, false).await?;
        let name = username();
        let (status, accepted) = f.request(&f.admin, "POST", "/api/v1/admin/accounts", Some("w-create"), None,
            json!({"username": name, "displayName": "王老师", "email": "teacher@example.edu", "role": "teacher"})).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
        let op = operation_id(&accepted)?;
        assert_eq!(account(&pool, &name).await?.1, "provisioning");
        assert!(kc.with(|r| r.user_named(&name).is_none()));
        assert_eq!(drain(&worker, &pool).await?, 1);
        let (user, roles, passwords) = kc.with(|r| {
            let user = r.user_named(&name).cloned().unwrap_or(Value::Null);
            let id = user["id"].as_str().unwrap_or_default().to_owned();
            (user, r.roles.get(&id).cloned().unwrap_or_default(), r.passwords.clone())
        });
        let realm_id = user["id"].as_str().ok_or("realm user")?;
        assert_eq!((user["enabled"].clone(), user["requiredActions"].clone(), user["firstName"].clone(), user["email"].clone()),
            (json!(true), json!(["UPDATE_PASSWORD"]), json!("王老师"), json!("teacher@example.edu")), "{user}");
        assert_eq!(roles, BTreeSet::from(["teacher".to_owned()]));
        // Without realm SMTP the worker sets a one-time temporary password.
        assert_eq!(passwords.len(), 1);
        assert_eq!(passwords[0].0, realm_id);
        assert_eq!((passwords[0].1["type"].clone(), passwords[0].1["temporary"].clone()), (json!("password"), json!(true)));
        let password = passwords[0].1["value"].as_str().ok_or("password")?;
        assert!(kc.with(|r| r.action_emails.is_empty()));
        let (_, status, subject) = account(&pool, &name).await?;
        assert_eq!((status.as_str(), subject.as_deref()), ("active", Some(realm_id)));
        let (status, problem) = operation(&f, &f.a, op).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        let (status, first) = operation(&f, &f.admin, op).await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["status"], "succeeded", "{first}");
        let row = &first["result"]["rows"][0];
        assert_eq!((row["status"].clone(), row["delivery"].clone(), row["username"].clone()),
            (json!("accepted"), json!("temporary_password"), json!(name)), "{first}");
        assert_eq!(row["temporaryPassword"], password, "{first}");
        let (status, second) = operation(&f, &f.admin, op).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(second["result"]["rows"][0].get("temporaryPassword").is_none(), "{second}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn account_import_emails_links_with_smtp_and_rejects_foreign_realm_usernames() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let kc = FakeKeycloak::start().await?;
        let worker = kc.worker(f.keys.clone(), &f.issuer, true).await?;
        let (mailed, plain, foreign) = (username(), username(), username());
        // A realm user created before the import belongs to someone else.
        let foreign_id = Uuid::new_v4().to_string();
        kc.with(|r| r.seed_user(&foreign_id, &foreign, &[]));
        let csv = format!("username,name,email,role\n{mailed},Mailed,mailed@example.edu,student\n{plain},Plain,,student\n{foreign},Foreign,,teacher\n");
        let (status, body) = f.request(&f.admin, "POST", "/api/v1/admin/accounts/import", Some("w-import"), None, json!({"csv": csv})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let op = operation_id(&body)?;
        assert_eq!(drain(&worker, &pool).await?, 3);
        let (mailed_id, plain_id, emails, passwords, foreign_after, foreign_calls) = kc.with(|r| {
            let id = |name: &str| r.user_named(name).and_then(|u| u["id"].as_str()).unwrap_or_default().to_owned();
            let foreign_calls = r.calls.iter().filter(|c| c.contains(&foreign_id)).count();
            (id(&mailed), id(&plain), r.action_emails.clone(), r.passwords.clone(), r.users.get(&foreign_id).cloned(), foreign_calls)
        });
        // SMTP and an address: a 72-hour UPDATE_PASSWORD link, no password.
        assert_eq!(emails, vec![(mailed_id.clone(), Some("259200".into()), json!(["UPDATE_PASSWORD"]))]);
        // SMTP but no address: a temporary password.
        assert_eq!(passwords.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec![plain_id.as_str()]);
        // The foreign realm user is neither adopted nor changed, and its account row is gone.
        assert_eq!(foreign_after.ok_or("foreign user")?["createdTimestamp"], 0);
        assert_eq!(foreign_calls, 0);
        let foreign_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.accounts WHERE username=$1").bind(&foreign).fetch_one(&pool).await?;
        assert_eq!(foreign_rows, 0);
        let (status, result) = operation(&f, &f.admin, op).await?;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["status"], "succeeded");
        let rows: Vec<(i64, &str, Option<&str>, Option<&str>)> = result["result"]["rows"].as_array().ok_or("rows")?.iter()
            .map(|r| (r["row"].as_i64().unwrap_or(0), r["status"].as_str().unwrap_or(""), r["delivery"].as_str(), r["diagnosticCode"].as_str())).collect();
        assert_eq!(rows, vec![(1, "accepted", Some("email"), None), (2, "accepted", Some("temporary_password"), None), (3, "rejected", None, Some("conflict"))], "{result}");
        assert!(result["result"]["rows"][0].get("temporaryPassword").is_none());
        assert_eq!(result["result"]["rows"][1]["temporaryPassword"], passwords[0].1["value"]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn account_create_retry_adopts_the_realm_user_its_failed_attempt_created() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let kc = FakeKeycloak::start().await?;
        let worker = kc.worker(f.keys.clone(), &f.issuer, false).await?;
        let name = username();
        // The realm user is created, then the lookup of the new user fails.
        kc.with(|r| r.failures.push(("GET users".into(), 2)));
        let op = create_account(&f, &name, "student").await?;
        assert_eq!(drain(&worker, &pool).await?, 1);
        let (step, attempts, completed, error) = command(&pool, op).await?;
        assert_eq!((step, attempts, completed), (0, 1, false));
        assert!(error.is_some_and(|e| e.starts_with("cluster_unavailable")));
        assert_eq!(account(&pool, &name).await?.1, "provisioning");
        due_now(&pool, op).await?;
        assert_eq!(drain(&worker, &pool).await?, 1);
        let (realm_id, posts) = kc.with(|r| {
            (
                r.user_named(&name)
                    .and_then(|u| u["id"].as_str())
                    .map(str::to_owned),
                r.count("POST users"),
            )
        });
        assert_eq!(posts, 1);
        let (_, status, subject) = account(&pool, &name).await?;
        assert_eq!((status.as_str(), subject), ("active", realm_id));
        assert!(command(&pool, op).await?.2);
        Ok(())
    })
    .await
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one account through every administrator change"
)]
async fn account_reset_password_and_teacher_changes_follow_the_current_flag() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let kc = FakeKeycloak::start().await?;
        let worker = kc.worker(f.keys.clone(), &f.issuer, false).await?;
        let name = username();
        create_account(&f, &name, "student").await?;
        let (id, _, _) = account(&pool, &name).await?;
        let path = format!("/api/v1/admin/accounts/{id}");
        let set_teacher = |key: &'static str, revision: u64, teacher: bool| {
            let path = path.clone();
            let f = &f;
            async move {
                f.request(
                    &f.admin,
                    "PATCH",
                    &path,
                    Some(key),
                    Some(revision),
                    json!({"teacher": teacher}),
                )
                .await
            }
        };
        // Still provisioning: the create command applies the flag it finds.
        let (status, problem) = set_teacher("w-patch-provisioning", 1, true).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|d| d.contains("provisioned")),
            "{problem}"
        );
        assert_eq!(drain(&worker, &pool).await?, 1);
        let subject = account(&pool, &name).await?.2.ok_or("subject")?;
        let roles = || kc.with(|r| r.roles.get(&subject).cloned().unwrap_or_default());
        assert!(roles().is_empty());
        let (status, problem) = f
            .request(
                &f.a,
                "POST",
                &format!("{path}/reset-password"),
                Some("w-reset-user"),
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        let reset = account_action(&f, id, "reset-password", "w-reset").await?;
        assert_eq!(drain(&worker, &pool).await?, 1);
        let passwords = kc.with(|r| r.passwords.clone());
        assert_eq!(passwords.len(), 2);
        assert_ne!(passwords[0].1["value"], passwords[1].1["value"]);
        let (_, result) = operation(&f, &f.admin, reset).await?;
        assert_eq!(
            result["result"]["rows"][0]["temporaryPassword"], passwords[1].1["value"],
            "{result}"
        );

        let (status, current) = f
            .request(&f.admin, "GET", &path, None, None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::OK, "{current}");
        let revision = current["revision"].as_u64().ok_or("revision")?;
        let (status, body) = set_teacher("w-patch-on", revision, true).await?;
        assert_eq!(
            (status, body["teacher"].clone()),
            (StatusCode::OK, json!(true)),
            "{body}"
        );
        let (status, problem) = set_teacher("w-patch-stale", revision, false).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        let (status, body) = set_teacher("w-patch-off", revision + 1, false).await?;
        assert_eq!(
            (status, body["teacher"].clone()),
            (StatusCode::OK, json!(false)),
            "{body}"
        );
        // Both commands run after the flag went back to false: nothing is granted.
        assert_eq!(drain(&worker, &pool).await?, 2);
        assert!(roles().is_empty());
        assert_eq!(
            kc.with(|r| r.count(&format!("POST users/{subject}/role-mappings/realm"))),
            0
        );
        let (status, _) = set_teacher("w-patch-grant", revision + 2, true).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(drain(&worker, &pool).await?, 1);
        assert_eq!(roles(), BTreeSet::from(["teacher".to_owned()]));
        // An unchanged flag queues nothing.
        let (status, body) = set_teacher("w-patch-same", revision + 3, true).await?;
        assert_eq!(
            (status, body["revision"].as_u64()),
            (StatusCode::OK, Some(revision + 3)),
            "{body}"
        );
        assert_eq!(drain(&worker, &pool).await?, 0);
        let (status, _) = set_teacher("w-patch-revoke", revision + 3, false).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(drain(&worker, &pool).await?, 1);
        assert!(roles().is_empty());
        assert_eq!(
            kc.with(|r| r.count(&format!("DELETE users/{subject}/role-mappings/realm"))),
            1
        );

        // Commands other than disable give up after ten failed attempts.
        let attempts = kc.with(|r| r.count(&format!("PUT users/{subject}/reset-password")));
        kc.with(|r| {
            r.failures
                .push((format!("PUT users/{subject}/reset-password"), attempts + 1));
        });
        let failing = account_action(&f, id, "reset-password", "w-reset-failing").await?;
        sqlx::query("UPDATE platform.account_commands SET attempts=9 WHERE operation_id=$1")
            .bind(failing)
            .execute(&pool)
            .await?;
        assert_eq!(drain(&worker, &pool).await?, 1);
        assert!(command(&pool, failing).await?.2);
        let (_, result) = operation(&f, &f.admin, failing).await?;
        let row = &result["result"]["rows"][0];
        assert_eq!(
            (
                result["status"].clone(),
                row["status"].clone(),
                row["diagnosticCode"].clone()
            ),
            (
                json!("succeeded"),
                json!("rejected"),
                json!("cluster_unavailable")
            ),
            "{result}"
        );
        assert!(row.get("temporaryPassword").is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "disable, resume and re-enable of one account"
)]
async fn account_disable_runs_its_steps_in_order_resumes_and_enable_cancels_retention() -> TestResult
{
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let kc = FakeKeycloak::start().await?;
        let worker = kc.worker(f.keys.clone(), &f.issuer, false).await?;
        let subject_b = subject_of(&f, &f.b).await?;
        kc.with(|r| r.seed_user(&subject_b, "user-b", &["labweaver-web", "labweaver-cli"]));
        let member = json!({"issuer": f.issuer, "subjectId": subject_b, "role": "viewer"});
        let viewed = f.create("w-viewed", "w-viewed").await?;
        let co_owned = f.create("w-co-owned", "w-co-owned").await?;
        for (project, role, key) in [(&viewed, "viewer", "w-viewer"), (&co_owned, "owner", "w-owner")] {
            let mut body = member.clone();
            body["role"] = json!(role);
            let (status, _) = f.request(&f.a, "POST", &format!("/api/v1/projects/{}/members", project["id"].as_str().ok_or("id")?), Some(key), None, body).await?;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, own) = f.request(&f.b, "POST", "/api/v1/projects", Some("w-own"), None, json!({"name": "w-own", "description": null})).await?;
        assert_eq!(status, StatusCode::CREATED, "{own}");
        let own = Uuid::parse_str(own["id"].as_str().ok_or("id")?)?;
        let account: Uuid = sqlx::query_scalar("SELECT id FROM platform.accounts WHERE issuer=$1 AND subject=$2").bind(&f.issuer).bind(&subject_b).fetch_one(&pool).await?;
        let logout = format!("POST users/{subject_b}/logout");
        kc.with(|r| r.failures.extend([(logout.clone(), 1), (logout.clone(), 2)]));
        let op = account_action(&f, account, "disable", "w-disable").await?;
        // Enable is refused until the realm user is disabled and logged out everywhere,
        // so sessions and personal tokens issued before the disable can never revive.
        let enable_refused = |key: &'static str| {
            let f = &f;
            async move {
                let path = format!("/api/v1/admin/accounts/{account}/enable");
                let (status, problem) = f.request(&f.admin, "POST", &path, Some(key), None, Value::Null).await?;
                assert_eq!(status, StatusCode::CONFLICT, "{problem}");
                assert_eq!(problem["diagnosticCode"], "account_disabling");
                assert!(problem["detail"].as_str().is_some_and(|d| d.contains("sessions have not been ended")), "{problem}");
                TestResult::Ok(())
            }
        };
        enable_refused("w-enable-early").await?;

        // Step 1 (realm user disabled) is recorded before logout fails.
        assert_eq!(drain(&worker, &pool).await?, 1);
        assert_eq!(command(&pool, op).await?.0, 1);
        assert_eq!(kc.with(|r| r.users[&subject_b]["enabled"].clone()), json!(false));
        assert!(kc.with(|r| r.offboarded.is_empty()));
        enable_refused("w-enable-before-logout").await?;
        let status: String = sqlx::query_scalar("SELECT status FROM platform.accounts WHERE id=$1").bind(account).fetch_one(&pool).await?;
        assert_eq!(status, "disabled");
        // Offboarding never gives up, unlike the other commands.
        sqlx::query("UPDATE platform.account_commands SET attempts=9,next_attempt_at=now() WHERE operation_id=$1").bind(op).execute(&pool).await?;
        assert_eq!(drain(&worker, &pool).await?, 1);
        let (step, attempts, completed, _) = command(&pool, op).await?;
        assert_eq!((step, attempts, completed), (1, 10, false));
        due_now(&pool, op).await?;
        assert_eq!(drain(&worker, &pool).await?, 1);
        assert!(command(&pool, op).await?.2);
        let (calls, consents, offboarded) = kc.with(|r| (r.calls.clone(), r.consents[&subject_b].clone(), r.offboarded.clone()));
        let put = format!("PUT users/{subject_b}");
        assert_eq!(calls.iter().filter(|c| **c == put).count(), 1, "{calls:?}");
        assert_eq!(calls.iter().filter(|c| **c == logout).count(), 3, "{calls:?}");
        assert!(consents.is_empty());
        assert_eq!(offboarded, vec![json!({"issuer": f.issuer, "subject": subject_b})]);
        let position = |call: &str| calls.iter().rposition(|c| c == call).unwrap_or(usize::MAX);
        assert!(position(&put) < position(&logout));
        assert!(position(&logout) < position(&format!("DELETE users/{subject_b}/consents/labweaver-web")));
        assert!(position(&format!("DELETE users/{subject_b}/consents/labweaver-cli")) < position("POST internal/v1/subjects/offboard"));

        // Memberships are left except where the disabled user is the only owner,
        // and that project is kept for 90 days.
        let kept: Vec<(Uuid, String)> = sqlx::query_as("SELECT project_id,role FROM platform.memberships WHERE issuer=$1 AND subject_id=$2").bind(&f.issuer).bind(&subject_b).fetch_all(&pool).await?;
        assert_eq!(kept, vec![(own, "owner".to_owned())]);
        let retained: Vec<(Uuid, bool)> = sqlx::query_as("SELECT id,retain_until BETWEEN now()+interval '89 days' AND now()+interval '91 days' FROM platform.projects WHERE retain_until IS NOT NULL").fetch_all(&pool).await?;
        assert_eq!(retained, vec![(own, true)]);
        let (status, until): (String, bool) = sqlx::query_as("SELECT status,retain_until IS NOT NULL FROM platform.accounts WHERE id=$1").bind(account).fetch_one(&pool).await?;
        assert_eq!((status.as_str(), until), ("disabled", true));

        account_action(&f, account, "enable", "w-enable").await?;
        assert_eq!(drain(&worker, &pool).await?, 1);
        assert_eq!(kc.with(|r| r.users[&subject_b]["enabled"].clone()), json!(true));
        let retained: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.projects WHERE retain_until IS NOT NULL").fetch_one(&pool).await?;
        assert_eq!(retained, 0);
        let (status, until): (String, bool) = sqlx::query_as("SELECT status,retain_until IS NOT NULL FROM platform.accounts WHERE id=$1").bind(account).fetch_one(&pool).await?;
        assert_eq!((status.as_str(), until), ("active", false));
        let (status, _) = f.request(&f.b, "GET", "/api/v1/projects", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    })
    .await
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one retention timeline")]
async fn retention_warns_ahead_and_deletes_only_after_resource_purged_the_project() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let kc = FakeKeycloak::start().await?;
        let worker = kc.worker(f.keys.clone(), &f.issuer, false).await?;
        let (subject_b, subject_admin) = (subject_of(&f, &f.b).await?, subject_of(&f, &f.admin).await?);
        let mut ids = Vec::new();
        for name in ["w-expired", "w-expiring"] {
            let (status, project) = f.request(&f.b, "POST", "/api/v1/projects", Some(name), None, json!({"name": name, "description": null})).await?;
            assert_eq!(status, StatusCode::CREATED, "{project}");
            ids.push(Uuid::parse_str(project["id"].as_str().ok_or("id")?)?);
        }
        let (expired, expiring) = (ids[0], ids[1]);
        // The 90-day hold (set when the sole owner was disabled) has run out for
        // one project and ends in ten days for the other.
        sqlx::query("UPDATE platform.projects SET retain_until=now()-interval '1 minute' WHERE id=$1").bind(expired).execute(&pool).await?;
        sqlx::query("UPDATE platform.projects SET retain_until=now()+interval '10 days' WHERE id=$1").bind(expiring).execute(&pool).await?;
        // A stopped VM, written at Resource's persistence boundary.
        let (cluster, vm) = (register_cluster(&pool).await?, Uuid::now_v7());
        sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,lifecycle) VALUES($1,$2,$2,$3,'project',$2,'vm','stopped')").bind(vm).bind(expired).bind(cluster).execute(&pool).await?;
        let deleted = |id: Uuid| {
            let pool = pool.clone();
            async move { sqlx::query_scalar::<_, bool>("SELECT deleted_at IS NOT NULL FROM platform.projects WHERE id=$1").bind(id).fetch_one(&pool).await }
        };

        // Resource unreachable, then still deleting, then done while something
        // live remains: the project is kept every time.
        worker.retention(&pool, false).await?;
        assert!(!deleted(expired).await?);
        kc.with(|r| r.purge_replies.push_back(("running", 1)));
        worker.retention(&pool, false).await?;
        assert!(!deleted(expired).await?);
        kc.with(|r| r.purge_replies.push_back(("succeeded", 0)));
        worker.retention(&pool, false).await?;
        assert!(!deleted(expired).await?);
        // The administrators and the owner were warned once about the expiring project.
        let mut warned: Vec<(String, Option<String>)> = sqlx::query_as("SELECT subject,link FROM platform.notifications WHERE kind='project.retention'").fetch_all(&pool).await?;
        warned.sort();
        let mut expected = vec![(subject_admin, Some(format!("/projects/{expiring}"))), (subject_b, None)];
        expected.sort();
        assert_eq!(warned, expected);
        let titles: Vec<String> = sqlx::query_scalar("SELECT DISTINCT title FROM platform.notifications WHERE kind='project.retention'").fetch_all(&pool).await?;
        assert_eq!(titles.len(), 1);
        assert!(titles[0].contains("w-expiring"), "{titles:?}");

        // Resource finished: the VM is a tombstone and the purge succeeds.
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=$1").bind(vm).execute(&pool).await?;
        kc.with(|r| r.purge_replies.push_back(("succeeded", 0)));
        worker.retention(&pool, false).await?;
        assert!(deleted(expired).await?);
        assert!(!deleted(expiring).await?);
        assert_eq!(kc.with(|r| r.purges.clone()), vec![expired; 4]);
        let reason: Value = sqlx::query_scalar("SELECT result FROM platform.operations WHERE project_id=$1 AND action='deleteProject' AND status='succeeded' AND actor='supervisor'").bind(expired).fetch_one(&pool).await?;
        assert_eq!(reason["reason"], "retention_expired");
        let (status, _) = f.request(&f.b, "GET", &format!("/api/v1/projects/{expired}"), None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.notifications WHERE kind='project.retention'").fetch_one(&pool).await?;
        assert_eq!(notices, 2);
        Ok(())
    })
    .await
}

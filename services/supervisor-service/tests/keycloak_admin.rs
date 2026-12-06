//! Keycloak realm administration as the Supervisor account worker uses it, against
//! the loopback realm stand-in; no database or stage realm is involved.
use http::StatusCode;
use serde_json::json;
use std::collections::BTreeSet;
use supervisor_service::keycloak::KeycloakAdmin;
use test_support::TestResult;

#[allow(
    dead_code,
    reason = "the account worker parts serve the platform tests"
)]
#[path = "fake_keycloak/mod.rs"]
mod fake_keycloak;
use fake_keycloak::FakeKeycloak;

async fn realm() -> TestResult<(FakeKeycloak, KeycloakAdmin)> {
    let kc = FakeKeycloak::start().await?;
    // Account administration never encrypts; the ring only completes the client.
    let keys = auth::KeyRing::parse(
        "local".into(),
        "local:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
    )?;
    let admin = kc.admin(keys).await?;
    Ok((kc, admin))
}
fn now_ms() -> i64 {
    i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX)
}

#[tokio::test]
async fn realm_users_are_created_once_and_foreign_usernames_are_refused() -> TestResult {
    let (kc, admin) = realm().await?;
    kc.with(|r| r.seed_user("0e8d1f3a-0000-4000-8000-000000000001", "s2020001", &[]));
    let not_before = now_ms() - 60_000;
    let error = admin
        .create_user("s2020001", "旧用户", None, not_before)
        .await
        .err()
        .ok_or("a realm user older than the command must not be adopted")?;
    assert_eq!(
        (error.status, error.code.as_str()),
        (StatusCode::CONFLICT, "conflict")
    );
    let id = admin
        .create_user("s2020002", "新用户", Some("new@example.edu"), not_before)
        .await?;
    let user = kc
        .with(|r| r.users.get(&id).cloned())
        .ok_or("created user")?;
    assert_eq!(
        (
            &user["username"],
            &user["enabled"],
            &user["requiredActions"],
            &user["email"]
        ),
        (
            &json!("s2020002"),
            &json!(true),
            &json!(["UPDATE_PASSWORD"]),
            &json!("new@example.edu")
        )
    );
    // A retry after a lost answer adopts the user the earlier attempt created.
    assert_eq!(
        admin
            .create_user("s2020002", "新用户", None, not_before)
            .await?,
        id
    );
    assert_eq!(kc.with(|r| r.count("POST users")), 1);
    Ok(())
}

#[tokio::test]
async fn realm_role_changes_are_idempotent_and_unknown_roles_are_unavailable() -> TestResult {
    let (kc, admin) = realm().await?;
    let id = admin
        .create_user("t2020001", "教师", None, now_ms() - 60_000)
        .await?;
    let mappings = format!("users/{id}/role-mappings/realm");
    for _ in 0..2 {
        admin.grant_realm_role(&id, "teacher").await?;
    }
    assert_eq!(
        kc.with(|r| r.roles[&id].clone()),
        BTreeSet::from(["teacher".to_owned()])
    );
    assert_eq!(kc.with(|r| r.count(&format!("POST {mappings}"))), 1);
    for _ in 0..2 {
        admin.revoke_realm_role(&id, "teacher").await?;
    }
    assert!(kc.with(|r| r.roles[&id].is_empty()));
    assert_eq!(kc.with(|r| r.count(&format!("DELETE {mappings}"))), 1);
    let error = admin
        .grant_realm_role(&id, "lecturer")
        .await
        .err()
        .ok_or("an unconfigured realm role cannot be granted")?;
    assert_eq!(
        (error.status, error.code.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, "capability_unavailable")
    );
    Ok(())
}

#[tokio::test]
async fn offboarding_a_user_ends_sessions_and_tolerates_a_deleted_realm_user() -> TestResult {
    let (kc, admin) = realm().await?;
    let id = "0e8d1f3a-0000-4000-8000-000000000002";
    kc.with(|r| r.seed_user(id, "s2020003", &["labweaver-web", "labweaver-pat"]));
    admin.set_enabled(id, false).await?;
    admin.set_enabled(id, false).await?;
    assert_eq!(kc.with(|r| r.users[id]["enabled"].clone()), json!(false));
    assert_eq!(kc.with(|r| r.count(&format!("PUT users/{id}"))), 1);
    admin.logout_everywhere(id).await?;
    assert!(kc.with(|r| r.consents[id].is_empty()));
    // A realm user deleted in the console cannot sign in any more: done, not an error.
    let gone = "0e8d1f3a-0000-4000-8000-000000000003";
    admin.set_enabled(gone, false).await?;
    admin.logout_everywhere(gone).await?;
    let error = admin
        .set_enabled(gone, true)
        .await
        .err()
        .ok_or("a deleted realm user cannot be enabled")?;
    assert_eq!(
        (error.status, error.code.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, "cluster_unavailable")
    );
    Ok(())
}

#[tokio::test]
async fn realm_failures_are_retryable_and_odd_user_ids_never_reach_the_realm() -> TestResult {
    let (kc, admin) = realm().await?;
    let id = admin
        .create_user("s2020004", "学生", None, now_ms() - 60_000)
        .await?;
    kc.with(|r| r.failures.push((format!("POST users/{id}/logout"), 1)));
    let error = admin
        .logout_everywhere(&id)
        .await
        .err()
        .ok_or("a realm 503 must fail the step")?;
    assert_eq!(
        (error.status, error.code.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, "cluster_unavailable")
    );
    admin.logout_everywhere(&id).await?;
    let calls = kc.with(|r| r.calls.len());
    for odd in ["../clients", "a/b", "", "x?y=1"] {
        assert!(
            admin
                .set_temporary_password(odd, "Secret-12345")
                .await
                .is_err()
        );
    }
    assert_eq!(kc.with(|r| r.calls.len()), calls);
    // Password delivery: a 72-hour UPDATE_PASSWORD link, or a temporary password.
    admin.send_password_email(&id).await?;
    admin.set_temporary_password(&id, "Secret-12345").await?;
    let (emails, passwords) = kc.with(|r| (r.action_emails.clone(), r.passwords.clone()));
    assert_eq!(
        emails,
        vec![(
            id.clone(),
            Some("259200".into()),
            json!(["UPDATE_PASSWORD"])
        )]
    );
    assert_eq!(
        passwords,
        vec![(
            id,
            json!({"type": "password", "value": "Secret-12345", "temporary": true})
        )]
    );
    Ok(())
}

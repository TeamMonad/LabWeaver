//! Resource's copy of the Supervisor access feed in an isolated stage database:
//! a full snapshot replaces the copy, incremental snapshots replace only the
//! objects they carry, stale incremental ones are ignored, and sole owners and
//! SSH keys are answered from the copy.
use contracts::platform::AccessSnapshot;
use resource_service::access_sync::{apply, sole_owned};
use serde_json::{Value, json};
use test_support::{TestResult, postgres};
use uuid::Uuid;

const ISSUER: &str = "https://keycloak.example/realms/lw-dev";

fn member(subject: &str, role: &str) -> Value {
    json!({"issuer":ISSUER,"subjectId":subject,"role":role})
}
fn project(id: Uuid, deleted: bool, members: Value) -> Value {
    json!({"projectId":id,"organizationId":null,"deleted":deleted,"members":members})
}
fn snapshot(revision: u64, full: bool, projects: Value, subjects: Value) -> TestResult<AccessSnapshot> {
    Ok(serde_json::from_value(json!({
        "revision": revision, "full": full, "projects": projects,
        "organizations": [], "subjects": subjects,
    }))?)
}
async fn store(pool: &sqlx::PgPool, snapshot: &AccessSnapshot) -> TestResult {
    let mut tx = pool.begin().await?;
    apply(&mut tx, snapshot).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn access_feed_copy_tracks_full_and_incremental_snapshots() -> TestResult {
    postgres::run(|pool| async move {
        let ids: Vec<Uuid> = (0..6).map(|_| Uuid::now_v7()).collect();
        let key = Uuid::now_v7();
        store(&pool, &snapshot(7, true, json!([
            project(ids[0], false, json!([member("alice","owner"), member("bob","editor")])),
            project(ids[1], false, json!([member("alice","owner"), member("bob","owner")])),
            project(ids[2], false, json!([member("alice","editor"), member("bob","owner")])),
            project(ids[3], true, json!([])),
            project(ids[4], false, json!([member("alice","viewer")])),
            project(ids[5], false, json!([{"issuer":"https://other.example/realms/x","subjectId":"alice","role":"owner"}])),
        ]), json!([
            {"issuer":ISSUER,"subjectId":"alice","accountStatus":"active","sshKeys":[{"id":key,"publicKey":"ssh-ed25519 AAAA alice","fingerprint":"SHA256:a"}]},
            {"issuer":ISSUER,"subjectId":"bob","accountStatus":"active","sshKeys":[]},
        ]))?).await?;
        assert_eq!(sole_owned(&pool, ISSUER, "alice").await?, vec![ids[0]]);
        assert_eq!(sole_owned(&pool, ISSUER, "bob").await?, vec![ids[2]]);
        assert!(sole_owned(&pool, ISSUER, "carol").await?.is_empty());
        let keys: Vec<(Uuid, String)> = sqlx::query_as("SELECT id,subject_id FROM resource.access_ssh_keys")
            .fetch_all(&pool).await?;
        assert_eq!(keys, vec![(key, "alice".to_owned())]);

        // Bob leaves project 1 and project 0 is deleted; alice is disabled and loses her key.
        store(&pool, &snapshot(9, false, json!([
            project(ids[0], true, json!([])),
            project(ids[1], false, json!([member("alice","owner")])),
        ]), json!([
            {"issuer":ISSUER,"subjectId":"alice","accountStatus":"disabled","sshKeys":[]},
        ]))?).await?;
        assert_eq!(sole_owned(&pool, ISSUER, "alice").await?, vec![ids[1]]);
        assert_eq!(sole_owned(&pool, ISSUER, "bob").await?, vec![ids[2]]);
        let alice: Option<String> = sqlx::query_scalar("SELECT account_status FROM resource.access_subjects WHERE issuer=$1 AND subject_id='alice'")
            .bind(ISSUER).fetch_one(&pool).await?;
        assert_eq!(alice.as_deref(), Some("disabled"));
        let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.access_ssh_keys").fetch_one(&pool).await?;
        assert_eq!(keys, 0);

        // A concurrent sync's older incremental answer changes nothing.
        store(&pool, &snapshot(8, false, json!([
            project(ids[1], false, json!([member("alice","owner"), member("bob","owner")])),
        ]), json!([]))?).await?;
        assert_eq!(sole_owned(&pool, ISSUER, "alice").await?, vec![ids[1]]);
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM resource.access_cursor").fetch_one(&pool).await?;
        assert_eq!(revision, 9);

        // A full snapshot (also with a lower revision, after a restore) replaces the copy.
        store(&pool, &snapshot(3, true, json!([
            project(ids[4], false, json!([member("carol","owner")])),
        ]), json!([]))?).await?;
        assert!(sole_owned(&pool, ISSUER, "alice").await?.is_empty());
        assert!(sole_owned(&pool, ISSUER, "bob").await?.is_empty());
        assert_eq!(sole_owned(&pool, ISSUER, "carol").await?, vec![ids[4]]);
        let subjects: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.access_subjects").fetch_one(&pool).await?;
        assert_eq!(subjects, 0);
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM resource.access_cursor").fetch_one(&pool).await?;
        assert_eq!(revision, 3);
        Ok(())
    })
    .await
}

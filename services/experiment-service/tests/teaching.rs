//! Real `PostgreSQL` selection/isolation behavior; no testcontainers or fake JWTs.
#[path = "../../../crates/persistence/tests/support/mod.rs"]
mod support;
use contracts::{
    experiment::{EvaluationResult, PiModelSettings, PublishRelease},
    platform::ListQuery,
};
use experiment_service::{
    store::{Actor, Store},
    validation,
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::{BTreeMap, BTreeSet};
use support::TestResult;
use uuid::Uuid;

#[test]
fn rejects_pi_secret_fields_and_non_deterministic_scores() -> TestResult {
    for key in ["apiKey", "token", "oauth", "refreshToken", "credentials"] {
        let value = json!({"provider":"openai",key:"secret"});
        assert!(serde_json::from_value::<PiModelSettings>(value).is_err());
    }
    let mut r = result("80");
    validation::result(&r)?;
    r.score.earned = "101".into();
    assert!(validation::result(&r).is_err());
    r.score.earned = "NaN".into();
    assert!(validation::result(&r).is_err());
    r.score.earned = "-1".into();
    assert!(validation::result(&r).is_err());
    r.score.earned = "80".into();
    r.version = "2".into();
    assert!(validation::result(&r).is_err());
    Ok(())
}
fn result(earned: &str) -> EvaluationResult {
    EvaluationResult {
        version: "1".into(),
        verdict: contracts::experiment::Verdict::Partial,
        score: contracts::experiment::Score {
            earned: earned.into(),
            max: "100".into(),
        },
        tests: vec![],
        artifacts: vec![],
        feedback: "deterministic fixture result".into(),
    }
}
fn release() -> TestResult<PublishRelease> {
    Ok(serde_json::from_value(
        json!({"title":"Arithmetic","instructions":"Implement solution.py","materials":[],"templateVersionId":Uuid::now_v7(),"assignmentMode":"individual","opensAt":"2026-01-01T00:00:00.000Z","dueAt":"2026-02-01T00:00:00.000Z","lateUntil":"2026-02-03T00:00:00.000Z","piEnabled":true,"piModelSettings":{"provider":"openai","baseUrl":null,"model":"configured"},"grader":{"image":format!("example/grader@sha256:{}","a".repeat(64)),"argv":["python3","/opt/lw-grader.py"],"resources":{"cpu":"1","memory":"1Gi","gpu":null},"timeoutSeconds":60,"inputPaths":["solution.py"],"resultPath":"result.json"}}),
    )?)
}
#[test]
fn submission_deadline_is_exclusive_and_late_is_explicit() -> TestResult {
    let r = release()?;
    validation::release(&r)?;
    assert!(!validation::late(&r, "2026-01-31T23:59:59.999Z".parse()?)?);
    assert!(validation::late(&r, r.due_at)?);
    assert!(validation::late(&r, "2026-02-03T00:00:00.000Z".parse()?).is_err());
    assert!(validation::late(&r, "2025-12-31T23:59:59.999Z".parse()?).is_err());
    Ok(())
}
async fn signed_student(file: &str) -> TestResult<Actor> {
    let issuer = std::env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
    let ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
    let clients: BTreeSet<_> = std::env::var("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")?
        .split(',')
        .map(str::to_owned)
        .collect();
    let cfg = auth::ServiceAuthConfig::new(
        &issuer,
        "labweaver-api".into(),
        clients,
        BTreeSet::new(),
        BTreeSet::from(["RS256".into()]),
        600,
        5,
        auth::TransportSecurityMode::Strict,
    )?;
    let verifier = auth::caller::CallerTokenVerifier::discover(
        &cfg,
        auth::no_redirect_http_client(Some(&ca), auth::TransportSecurityMode::Strict)?,
    )
    .await?;
    let token = std::fs::read_to_string(std::env::var(file)?)?;
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::AUTHORIZATION,
        http::HeaderValue::from_str(&format!("Bearer {}", token.trim()))?,
    );
    let caller = verifier.authenticate(&headers).await?;
    if caller.platform_admin() {
        return Err("student fixture must not be platform_admin".into());
    }
    Ok(Actor {
        issuer: caller.issuer,
        subject: caller.claims.sub,
        client_id: caller.claims.azp.ok_or("missing client")?,
        admin: false,
        visible_projects: vec![],
        writable_projects: vec![],
        owned_projects: vec![],
        project_billings: BTreeMap::new(),
    })
}
struct Fixture {
    project: Uuid,
    assignment: Uuid,
    release: Uuid,
    experiment: Uuid,
    store: Store,
}
async fn fixture(pool: PgPool, a: &Actor, b: &Actor) -> TestResult<Fixture> {
    let project = Uuid::now_v7();
    let course = Uuid::now_v7();
    let lab = Uuid::now_v7();
    let release = Uuid::now_v7();
    let assignment = Uuid::now_v7();
    sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'teaching fixture',$1)").bind(project).execute(&pool).await?;
    for actor in [a, b] {
        sqlx::query("INSERT INTO platform.memberships(id,project_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,'editor')").bind(Uuid::now_v7()).bind(project).bind(&actor.issuer).bind(&actor.subject).execute(&pool).await?;
    }
    sqlx::query(
        "INSERT INTO experiment.courses(id,name,billing_project_id) VALUES($1,'course',$2)",
    )
    .bind(course)
    .bind(project)
    .execute(&pool)
    .await?;
    for actor in [a, b] {
        sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,'student')").bind(Uuid::now_v7()).bind(course).bind(&actor.issuer).bind(&actor.subject).execute(&pool).await?;
    }
    sqlx::query(
        "INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$2,$3,'lab')",
    )
    .bind(lab)
    .bind(course)
    .bind(project)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO experiment.releases(id,lab_id,version,snapshot) VALUES($1,$2,1,$3)")
        .bind(release)
        .bind(lab)
        .bind(json!(self::release()?))
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,cluster_id,subject_issuer,subject_id,status,billing_project_id) VALUES($1,$2,$3,$4,$5,$6,'ready',$3)").bind(assignment).bind(release).bind(project).bind(Uuid::now_v7()).bind(&a.issuer).bind(&a.subject).execute(&pool).await?;
    Ok(Fixture {
        project,
        assignment,
        release,
        experiment: lab,
        store: Store { pool },
    })
}
async fn submission(f: &Fixture, millis: i64, late: bool) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO experiment.submissions(id,assignment_id,release_id,artifact_id,manifest,status,late,created_at) VALUES($1,$2,$3,$4,'[]','frozen',$5,to_timestamp($6::double precision/1000))").bind(id).bind(f.assignment).bind(f.release).bind(Uuid::now_v7()).bind(late).bind(millis).execute(&f.store.pool).await?;
    Ok(id)
}
async fn attempt(f: &Fixture, s: Uuid, earned: Option<&str>, millis: i64) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    let result = earned.map(result);
    if let Some(r) = &result {
        validation::result(r)?;
    }
    sqlx::query("INSERT INTO experiment.evaluation_attempts(id,submission_id,source_release_id,target_release_id,status,result,created_at) VALUES($1,$2,$3,$3,$4,$5,to_timestamp($6::double precision/1000))").bind(id).bind(s).bind(f.release).bind(if earned.is_some(){"valid"}else{"infrastructure_failed"}).bind(result.map(|r|json!(r))).bind(millis).execute(&f.store.pool).await?;
    Ok(id)
}
async fn grade(f: &Fixture) -> TestResult<Value> {
    let row = sqlx::query(
        "SELECT to_jsonb(g) AS grade FROM experiment.latest_grades g WHERE assignment_id=$1",
    )
    .bind(f.assignment)
    .fetch_one(&f.store.pool)
    .await?;
    Ok(row.try_get("grade")?)
}
#[tokio::test]
async fn latest_valid_grade_survives_infra_failure_and_old_submission_regrade() -> TestResult {
    support::run(|pool| async move {
        let mut a = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let mut b = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let f = fixture(pool, &a, &b).await?;
        a.visible_projects.push(f.project);
        a.writable_projects.push(f.project);
        b.visible_projects.push(f.project);
        b.writable_projects.push(f.project);
        let s1 = submission(&f, 1000, false).await?;
        attempt(&f, s1, Some("80"), 1001).await?;
        let s2 = submission(&f, 2000, true).await?;
        attempt(&f, s2, None, 2001).await?;
        let g = grade(&f).await?;
        assert_eq!(g["score"]["earned"], "80");
        assert_eq!(g["pending"], true);
        attempt(&f, s2, Some("90"), 3000).await?;
        assert_eq!(grade(&f).await?["score"]["earned"], "90");
        attempt(&f, s1, Some("85"), 4000).await?;
        let g = grade(&f).await?;
        assert_eq!(g["score"]["earned"], "90");
        assert_eq!(g["pending"], false);
        let own = f
            .store
            .read(&a, "submissions", Some(s2), None, &ListQuery::default())
            .await?;
        assert_eq!(own["late"], true);
        let err = f
            .store
            .read(&b, "submissions", Some(s2), None, &ListQuery::default())
            .await
            .err()
            .ok_or("other student's submission leaked")?;
        assert_eq!(err.status, http::StatusCode::NOT_FOUND);
        let page = f
            .store
            .read(
                &b,
                "submissions",
                None,
                Some(f.experiment),
                &ListQuery::default(),
            )
            .await?;
        assert_eq!(page["items"], json!([]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn concurrent_evaluation_admission_replays_one_durable_attempt() -> TestResult {
    support::run(|pool| async move {
        let mut a = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let b = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let f = fixture(pool, &a, &b).await?;
        a.visible_projects.push(f.project);
        a.writable_projects.push(f.project);
        let other = submission(&f, 2000, false).await?;
        let submission = submission(&f, 1000, false).await?;
        let route = contracts::experiment_catalog::EXPERIMENT_ROUTES
            .iter()
            .find(|r| r.id == "experimentEvaluate")
            .ok_or("evaluation route missing")?;
        let body = json!({"submissionId":submission});
        let responses = futures_util::future::try_join_all((0..10).map(|_| {
            f.store
                .change(&a, route, None, None, "concurrent-evaluation", &body)
        }))
        .await?;
        let original = &responses.first().ok_or("no response")?.body;
        for response in &responses {
            assert_eq!(response.status, 202);
            assert_eq!(&response.body, original);
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM experiment.evaluation_attempts WHERE submission_id=$1",
        )
        .bind(submission)
        .fetch_one(&f.store.pool)
        .await?;
        assert_eq!(count, 1);
        let err = f
            .store
            .change(
                &a,
                route,
                None,
                None,
                "concurrent-evaluation",
                &json!({"submissionId":other}),
            )
            .await
            .err()
            .ok_or("changed request replayed")?;
        assert_eq!(err.code, "idempotency_conflict");
        let op = Uuid::parse_str(
            original["operationId"]
                .as_str()
                .ok_or("operation missing")?,
        )?;
        let value = f.store.operation(Some(&a), op).await?;
        assert_eq!(value["actorIssuer"], a.issuer);
        assert_eq!(value["scope"]["subject"], a.subject);
        assert_eq!(value["billingProjectId"], json!(f.project));
        assert!(value["intent"]["resourceRequests"].is_array());
        Ok(())
    })
    .await
}

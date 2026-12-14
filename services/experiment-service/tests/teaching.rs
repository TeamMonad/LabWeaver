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
use std::collections::BTreeMap;
use test_support::{TestResult, postgres};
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
        json!({"title":"Arithmetic","instructions":"Implement solution.py","materials":[],"templateVersionId":Uuid::now_v7(),"assignmentMode":"individual","opensAt":"2026-01-01T00:00:00.000Z","dueAt":"2026-02-01T00:00:00.000Z","lateUntil":"2026-02-03T00:00:00.000Z","piEnabled":true,"piModelSettings":{"provider":"openai","baseUrl":null,"model":"configured"},"graderTemplate":"io_cases","grader":{"image":format!("example/grader-reference@sha256:{}","a".repeat(64)),"argv":["python3","/opt/lw-grader.py"],"resources":{"cpu":"1","memory":"1Gi","gpu":null},"timeoutSeconds":60,"inputPaths":["solution.py"],"resultPath":"result.json"}}),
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
    let (caller, _) = test_support::verified_caller(file).await?;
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
    course: Uuid,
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
        course,
        project,
        assignment,
        release,
        experiment: lab,
        store: Store { pool },
    })
}
async fn submission(f: &Fixture, millis: i64, late: bool) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    let artifact = Uuid::now_v7();
    let source = b"import sys\nprint(sum(map(int, sys.argv[1:])))\n";
    let manifest = json!([{"artifactId":artifact,"path":"solution.py","size":source.len(),
        "sha256":persistence::Sha256Digest::of_bytes(source)}]);
    sqlx::query("INSERT INTO experiment.submissions(id,assignment_id,release_id,artifact_id,manifest,status,late,created_at,resource_id) VALUES($1,$2,$3,$4,$5,'frozen',$6,to_timestamp($7::double precision/1000),$8)")
        .bind(id).bind(f.assignment).bind(f.release).bind(artifact).bind(manifest)
        .bind(late).bind(millis).bind(Uuid::now_v7()).execute(&f.store.pool).await?;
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
    postgres::run(|pool| async move {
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
fn route(id: &str) -> &'static contracts::experiment_catalog::Route {
    contracts::experiment_catalog::EXPERIMENT_ROUTES.iter().find(|r| r.id == id).unwrap()
}

#[tokio::test]
async fn invite_rotation_and_enrollment_bind_the_actual_student_and_course() -> TestResult {
    postgres::run(|pool| async move {
        let learner = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let teacher = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let f = fixture(pool, &learner, &teacher).await?;
        sqlx::query("UPDATE experiment.course_memberships SET role='teacher' WHERE course_id=$1 AND issuer=$2 AND subject_id=$3")
            .bind(f.course).bind(&teacher.issuer).bind(&teacher.subject).execute(&f.store.pool).await?;
        sqlx::query("DELETE FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3")
            .bind(f.course).bind(&learner.issuer).bind(&learner.subject).execute(&f.store.pool).await?;
        let admin = route("experimentSetInvite");
        let settings = json!({"enabled":true,"reset":true});
        let first = f.store.change(&teacher, admin, Some(f.course), None, "first", &settings).await?;
        let replay = f.store.change(&teacher, admin, Some(f.course), None, "first", &settings).await?;
        assert!(replay.body.get("code").is_none());
        let second = f.store.change(&teacher, admin, Some(f.course), None, "second", &settings).await?;
        let member = route("experimentSetMember");
        let join = |invite: &Value, role: &str| json!({"role":role,"issuer":learner.issuer,
            "subjectId":learner.subject,"inviteCode":invite["code"]});
        assert!(f.store.change(&learner, member, Some(f.course), None, "stale", &join(&first.body,"student")).await.is_err());
        assert!(f.store.change(&learner, member, Some(f.course), None, "staff", &join(&second.body,"teacher")).await.is_err());
        let mut forged = join(&second.body, "student");
        forged["sectionIds"] = json!([Uuid::now_v7()]);
        assert_eq!(f.store.change(&learner, member, Some(f.course), None, "choose-class", &forged)
            .await.unwrap_err().status, http::StatusCode::FORBIDDEN);
        let q = ListQuery::default();
        assert!(f.store.read(&learner, "experiments", Some(f.experiment), None, &q).await.is_err());
        f.store.change(&learner, member, Some(f.course), None, "enroll", &join(&second.body,"student")).await?;
        let course = f.store.read(&learner, "courses", Some(f.course), None, &q).await?;
        assert!(course.get("inviteCodeSha256").is_none());
        let subject = contracts::experiment::Subject {
            issuer: learner.issuer.clone(),
            subject_id: learner.subject.clone(),
        };
        assert!(f.store.student_project_request(&learner, Uuid::now_v7(), f.release, Some(&subject), None).await.is_err());
        let project = f.store.student_project_request(&learner, f.experiment, f.release, Some(&subject), None).await?;
        assert_eq!(project["billingProjectId"], json!(f.project));
        assert!(project.get("members").is_none());
        let stranger = contracts::experiment::Subject {
            issuer: teacher.issuer.clone(),
            subject_id: teacher.subject.clone(),
        };
        assert!(f.store.student_project_request(&learner, f.experiment, f.release, Some(&stranger), None).await.is_err());
        Ok(())
    }).await
}

#[tokio::test]
async fn course_release_masks_every_grade_read_and_exports_the_adjusted_total() -> TestResult {
    postgres::run(|pool| async move {
        let mut learner = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let teacher = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let f = fixture(pool, &learner, &teacher).await?;
        sqlx::query("UPDATE experiment.course_memberships SET role='teacher' WHERE course_id=$1 AND issuer=$2 AND subject_id=$3")
            .bind(f.course).bind(&teacher.issuer).bind(&teacher.subject).execute(&f.store.pool).await?;
        let q = ListQuery::default();
        let labs = f.store.read(&learner, "experiments", None, None, &q).await?;
        assert_eq!(labs["items"][0]["id"], json!(f.experiment));
        let members = f.store.read(&learner, "members", None, Some(f.course), &q).await?;
        assert_eq!(members["items"].as_array().unwrap().len(), 1);
        assert!(members["items"][0]["subjectId"] == learner.subject);
        let publish = route("experimentReleaseGrades");
        let empty = f.store.change(&teacher, publish, Some(f.experiment),
            None, "empty", &Value::Null).await.unwrap_err();
        assert_eq!(empty.status, http::StatusCode::CONFLICT);
        let released: bool = sqlx::query_scalar("SELECT grades_released_at IS NOT NULL FROM experiment.labs WHERE id=$1")
            .bind(f.experiment).fetch_one(&f.store.pool).await?;
        assert!(!released);
        let rubric = json!([{"id":"style","label":"Style","max":"5"},{"id":"docs","label":"Documentation","max":"5"}]);
        sqlx::query("UPDATE experiment.releases SET rubric=$1 WHERE id=$2")
            .bind(rubric).bind(f.release).execute(&f.store.pool).await?;
        learner.visible_projects.push(f.project);
        learner.writable_projects.push(f.project);
        let submission = submission(&f, 1000, true).await?;
        let earlier = attempt(&f, submission, Some("60"), 1000).await?;
        let attempt = attempt(&f, submission, Some("76"), 1001).await?;
        let score = route("experimentSetRubricScores");
        let update = |id: &str, points: &str| json!({"attemptId":attempt,"items":[{"rubricItemId":id,"score":points}]});
        assert!(f.store.change(&learner, score, Some(f.experiment), None, "student", &update("style", "5")).await.is_err());
        f.store.change(&teacher, score, Some(f.experiment), None, "style", &update("style","4")).await?;
        let updated = f.store.change(&teacher, score, Some(f.experiment), None, "docs", &update("docs","2.5")).await?;
        assert_eq!(updated.body["manual"], "6.5");
        f.store.change(&teacher, route("experimentAdjustGrade"), Some(f.experiment), Some(attempt),
            "adjust", &json!({"earned":"80","reason":"Reviewed test case"})).await?;
        let grades = f.store.read(&learner, "grades", None, Some(f.experiment), &q).await?;
        let hidden = &grades["items"][0];
        assert!(hidden["score"].is_null() && hidden["manual"].is_null());
        assert_eq!(hidden["released"], false);
        for id in [None, Some(attempt)] {
            let page = f.store.read(&learner, "evaluations", id, None, &q).await?;
            let item = if id.is_some() { &page } else { &page["items"][0] };
            assert_eq!(item["id"], json!(attempt));
            assert!(item["result"].is_null());
        }
        let forbidden = f.store.change(&learner, route("experimentCancelEvaluation"), Some(attempt),
            None, "cancel-finished", &Value::Null).await.unwrap_err();
        assert_eq!(forbidden.status, http::StatusCode::CONFLICT);
        assert!(f.store.gradebook_csv(&learner, f.experiment).await.is_err());
        let csv = f.store.gradebook_csv(&teacher, f.experiment).await?;
        assert!(csv.starts_with('\u{feff}'));
        assert!(csv.ends_with(",80,4,2.5,86.5,true,\r\n"));
        f.store.change(&teacher, route("experimentReleaseGrades"), Some(f.experiment),
            None, "release", &Value::Null).await?;
        let grades = f.store.read(&learner, "grades", None, Some(f.experiment), &q).await?;
        let published = &grades["items"][0];
        assert_eq!(published["released"], true);
        assert_eq!(published["manual"], "6.5");
        assert_eq!(published["score"], json!({"earned":"86.5","max":"110"}));
        let first = f.store.read(&learner, "evaluations", Some(earlier), None, &q).await?;
        assert_eq!(first["result"]["score"]["earned"], "60");
        let detail = f.store.read(&learner, "evaluations", Some(attempt), None, &q).await?;
        assert_eq!(detail["result"]["score"]["earned"], "76");
        let repeated = f.store.change(&teacher, publish, Some(f.experiment),
            None, "already-published", &Value::Null).await.unwrap_err();
        assert_eq!(repeated.status, http::StatusCode::CONFLICT);
        f.store.change(&teacher, score, Some(f.experiment), None, "revised", &update("docs","3")).await?;
        let revised = f.store.read(&learner, "grades", None, Some(f.experiment), &q).await?;
        assert!(revised["items"][0]["score"].is_null());
        f.store.change(&teacher, publish, Some(f.experiment), None, "republish", &Value::Null).await?;
        let revised = f.store.read(&learner, "grades", None, Some(f.experiment), &q).await?;
        assert_eq!(revised["items"][0]["score"]["earned"], "87");
        let regrade = self::attempt(&f, submission, Some("88"), 1500).await?;
        let waiting = f.store.read(&learner, "evaluations", Some(regrade), None, &q).await?;
        assert!(waiting["result"].is_null());
        f.store.change(&teacher, publish, Some(f.experiment), None, "release-regrade", &Value::Null).await?;
        let completed = f.store.read(&learner, "evaluations", Some(regrade), None, &q).await?;
        assert_eq!(completed["result"]["score"]["earned"], "88");
        let later = self::submission(&f, 2000, false).await?;
        let later_attempt = self::attempt(&f, later, Some("90"), 2001).await?;
        let latest = f.store.read(&learner, "evaluations", Some(later_attempt), None, &q).await?;
        assert!(latest["result"].is_null());
        let latest = f.store.read(&learner, "grades", None, Some(f.experiment), &q).await?;
        assert_eq!(latest["items"][0]["released"], false);
        assert!(latest["items"][0]["score"].is_null());
        sqlx::query("UPDATE experiment.releases SET grade_visibility='immediate' WHERE id=$1")
            .bind(f.release).execute(&f.store.pool).await?;
        let immediate = f.store.read(&learner, "grades", None, Some(f.experiment), &q).await?;
        assert_eq!(immediate["items"][0]["score"]["earned"], "90");
        assert_eq!(immediate["items"][0]["released"], true);
        assert!(f.store.change(&teacher, publish, Some(f.experiment),
            None, "immediate-only", &Value::Null).await.is_err());
        Ok(())
    }).await
}

#[test]
fn release_rejects_custom_shell_and_teacher_supplied_vm_credentials() -> TestResult {
    use contracts::experiment::GraderTemplate;
    let mut r = release()?;
    r.grader_template = GraderTemplate::Custom;
    assert!(validation::release(&r).is_err());
    r.grader_template = GraderTemplate::VmProbe;
    r.grader.argv = vec!["python3".into(), "/opt/lw-probe.py".into()];
    r.grader.input_paths = vec!["report.txt".into()];
    r.materials.push(Uuid::from_u128(9));
    assert!(validation::release(&r).is_err());
    r.materials.clear();
    r.grader.argv.push("host".into());
    assert!(validation::release(&r).is_err());
    r.grader_template = GraderTemplate::ScriptTests;
    r.grader.argv = vec!["python3".into(), "/opt/lw-xv6-grader.py".into()];
    r.grader.input_paths = vec!["student.c".into()];
    validation::release(&r)?;
    r.grader.input_paths.push("test.sh".into());
    assert!(validation::release(&r).is_err());
    Ok(())
}

#[tokio::test]
async fn evidence_review_runtime_cannot_rewrite_or_delete_reports() -> TestResult {
    postgres::run(|pool| async move {
        let allowed: bool = sqlx::query_scalar(
            "SELECT has_table_privilege($1,$2,'SELECT') AND has_table_privilege($1,$2,'INSERT')
               AND NOT has_table_privilege($1,$2,'UPDATE,DELETE')
               AND has_column_privilege($1,$2,'notified_status','UPDATE')
               AND NOT EXISTS (
                 SELECT FROM pg_attribute
                 WHERE attrelid=$2::text::regclass AND attnum>0 AND NOT attisdropped
                   AND attname<>'notified_status' AND has_column_privilege($1,$2,attnum,'UPDATE')
               )",
        ).bind("lw_experiment_runtime").bind("experiment.evidence_reviews")
            .fetch_one(&pool).await?;
        assert!(allowed, "only notification delivery state may change after evidence is recorded");
        Ok(())
    }).await
}

#[tokio::test]
async fn evidence_review_has_no_score_until_staff_review_and_publication() -> TestResult {
    postgres::run(|pool| async move {
        let mut student = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let teacher = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let f = fixture(pool, &student, &teacher).await?;
        student.visible_projects.push(f.project);
        student.writable_projects.push(f.project);
        sqlx::query("UPDATE experiment.course_memberships SET role='teacher' WHERE course_id=$1 AND issuer=$2 AND subject_id=$3")
            .bind(f.course).bind(&teacher.issuer).bind(&teacher.subject).execute(&f.store.pool).await?;
        let sub = submission(&f, 1000, false).await?;
        let id = attempt(&f, sub, None, 1010).await?;
        sqlx::query("UPDATE experiment.evaluation_attempts SET status='manual_review',diagnostic_code='invalid_evidence' WHERE id=$1")
            .bind(id).execute(&f.store.pool).await?;
        let current = grade(&f).await?;
        assert!(current["score"].is_null() && current["attempt_id"].is_null());
        assert_eq!(current["pending"], true);
        let adjust = route("experimentAdjustGrade");
        let body = json!({"reason":"Verified routing exercise in class","earned":"7.125","max":"8"});
        assert!(f.store.change(&student, adjust, Some(f.experiment), Some(id), "student", &body).await.is_err());
        let first = f.store.change(&teacher, adjust, Some(f.experiment), Some(id), "review", &body).await?;
        assert!(first.body["previousGrade"].is_null());
        assert_eq!(first.body["max"], "8");
        assert_eq!(grade(&f).await?["pending"], false);
        let q = ListQuery::default();
        let review = f.store.read(&teacher, "evaluations", Some(id), None, &q).await?;
        assert_eq!(review["experimentId"], json!(f.experiment));
        assert_eq!(review["status"], "manually_graded");
        assert!(review["result"].is_null());
        let grades = f.store.read(&student, "grades", None, Some(f.experiment), &q).await?;
        assert!(grades["items"][0]["score"].is_null());
        f.store.change(&teacher, route("experimentReleaseGrades"), Some(f.experiment), None, "publish", &Value::Null).await?;
        let grades = f.store.read(&student, "grades", None, Some(f.experiment), &q).await?;
        assert_eq!(grades["items"][0]["score"], json!({"earned":"7.125","max":"8"}));
        assert!(f.store.change(&teacher, adjust, Some(f.experiment), Some(id), "rebase",
            &json!({"earned":"9","max":"10","reason":"New scale"})).await.is_err());
        let next = f.store.change(&teacher, adjust, Some(f.experiment), Some(id), "revise",
            &json!({"earned":"7.5","reason":"Additional work verified"})).await?;
        assert_eq!(next.body["previousGrade"], json!({"earned":"7.125","max":"8"}));
        let grades = f.store.read(&student, "grades", None, Some(f.experiment), &q).await?;
        assert!(grades["items"][0]["score"].is_null());
        assert_eq!(grades["items"][0]["released"], false);
        f.store.change(&teacher, route("experimentReleaseGrades"), Some(f.experiment), None, "republish", &Value::Null).await?;
        let grades = f.store.read(&student, "grades", None, Some(f.experiment), &q).await?;
        assert_eq!(grades["items"][0]["score"], json!({"earned":"7.5","max":"8"}));
        assert_eq!(grades["items"][0]["released"], true);

        sqlx::query("UPDATE experiment.releases SET grade_visibility='immediate' WHERE id=$1")
            .bind(f.release).execute(&f.store.pool).await?;
        let later = attempt(&f, sub, None, 1020).await?;
        sqlx::query("UPDATE experiment.evaluation_attempts SET status='manual_review',diagnostic_code='invalid_evidence' WHERE id=$1")
            .bind(later).execute(&f.store.pool).await?;
        f.store.change(&teacher, adjust, Some(f.experiment), Some(later), "immediate-review", &body).await?;
        let grades = f.store.read(&student, "grades", None, Some(f.experiment), &q).await?;
        assert_eq!(grades["items"][0]["score"], json!({"earned":"7.125","max":"8"}));
        assert_eq!(grades["items"][0]["released"], true);
        f.store.change(&teacher, adjust, Some(f.experiment), Some(later), "immediate-revise",
            &json!({"earned":"8","reason":"All requirements verified"})).await?;
        let grades = f.store.read(&student, "grades", None, Some(f.experiment), &q).await?;
        assert_eq!(grades["items"][0]["score"], json!({"earned":"8","max":"8"}));
        assert_eq!(grades["items"][0]["released"], true);
        Ok(())
    }).await
}

#[test]
fn reference_tasks_require_the_published_nonempty_source() -> TestResult {
    use contracts::experiment::GraderTemplate;
    use experiment_service::worker::task_request;
    let mut r = release()?;
    r.grader_template = GraderTemplate::IoCases;
    r.grader.argv.push("main.cpp".into());
    r.grader.input_paths = vec!["main.cpp".into()];
    validation::release(&r)?;
    let task = |files: &Value| task_request(Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), files, &r);
    let source = b"int main(){return 0;}";
    let mut inputs = json!([{"path":"main.cpp","artifactId":Uuid::now_v7(),"size":source.len(),
        "sha256":persistence::Sha256Digest::of_bytes(source)}]);
    let request = task(&inputs)?;
    assert_eq!(request.spec["inputArtifacts"], inputs);
    assert_eq!(request.spec["outputPaths"], json!(["result.json"]));
    inputs[0]["size"] = json!(0);
    assert!(task(&inputs).is_err());
    inputs[0]["size"] = json!(source.len());
    inputs[0]["path"] = json!("cases.json");
    assert!(task(&inputs).is_err());
    assert!(task(&json!([])).is_err());
    r.grader.argv = vec!["bash".into(), "student.sh".into()];
    assert!(validation::release(&r).is_err());
    Ok(())
}
#[tokio::test]
async fn section_transfer_revokes_assistant_history_and_privileged_replays() -> TestResult {
    postgres::run(|pool| async move {
        let learner = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let mut assistant = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let (caller, _) = test_support::verified_caller("LABWEAVER_TEST_ADMIN_TOKEN_FILE").await?;
        let teacher = Actor {
            admin: caller.platform_admin(),
            client_id: caller.client_id().to_owned(),
            issuer: caller.issuer,
            subject: caller.claims.sub,
            visible_projects: vec![],
            writable_projects: vec![],
            owned_projects: vec![],
            project_billings: BTreeMap::new(),
        };
        let f = fixture(pool, &learner, &assistant).await?;
        sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,'teacher')")
            .bind(Uuid::now_v7()).bind(f.course).bind(&teacher.issuer).bind(&teacher.subject)
            .execute(&f.store.pool).await?;
        let project = Uuid::now_v7();
        sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id,hidden) VALUES($1,'isolated course exercise',$2,true)")
            .bind(project).bind(f.project).execute(&f.store.pool).await?;
        sqlx::query("UPDATE experiment.assignments SET project_id=$1 WHERE id=$2")
            .bind(project).bind(f.assignment).execute(&f.store.pool).await?;
        // Keep the previous project snapshot deliberately: it must never
        // substitute for the current teaching relationship.
        assistant.visible_projects.push(project);
        assistant.writable_projects.push(project);
        let first = Uuid::now_v7();
        let other = Uuid::now_v7();
        sqlx::query("INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,'first'),($3,$2,'other')")
            .bind(first).bind(f.course).bind(other).execute(&f.store.pool).await?;
        let student = |section: Uuid| json!({"issuer":learner.issuer,"subjectId":learner.subject,
            "role":"student","sectionIds":[section]});
        let member = route("experimentSetMember");
        f.store.change(&teacher, member, Some(f.course), None, "assign-student", &student(first)).await?;
        let ta = json!({"issuer":assistant.issuer,"subjectId":assistant.subject,"role":"assistant","sectionIds":[first]});
        f.store.change(&teacher, member, Some(f.course), None, "assign-assistant", &ta).await?;
        let q = ListQuery::default();
        let submission = submission(&f, 1000, false).await?;
        let attempt = attempt(&f, submission, Some("60"), 1001).await?;
        let adjustment = route("experimentAdjustGrade");
        let body = json!({"earned":"70","reason":"Reviewed by assigned assistant"});
        f.store.change(&assistant, adjustment, Some(f.experiment), Some(attempt), "review", &body).await?;
        let appeal = route("experimentAppeal");
        assert_eq!(f.store.change(&assistant, appeal, Some(submission), None, "not-a-learner",
            &json!({"request":"not permitted"})).await.unwrap_err().status, http::StatusCode::FORBIDDEN);
        let learner_appeal = Uuid::now_v7();
        sqlx::query("INSERT INTO experiment.appeals(id,submission_id,actor,actor_issuer,status,request)
                     VALUES($1,$2,$3,$4,'open','Please review')")
            .bind(learner_appeal).bind(submission).bind(&learner.subject).bind(&learner.issuer)
            .execute(&f.store.pool).await?;
        let appeals = f.store.read(&assistant,"appeals",None,Some(submission),&q).await?;
        assert_eq!(appeals["items"][0]["id"], json!(learner_appeal));
        let visible = f.store.read(&assistant, "evaluations", Some(attempt), None, &q).await?;
        assert_eq!(visible["result"]["score"]["earned"], "60");
        assert!(f.store.gradebook_csv(&assistant, f.experiment).await?.contains(",70,70,false,"));
        let access = || sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT 1 FROM experiment.course_project_access WHERE project_id=$1 AND issuer=$2 AND subject_id=$3 AND role='assistant')"
        ).bind(project).bind(&assistant.issuer).bind(&assistant.subject).fetch_one(&f.store.pool);
        assert!(access().await?);
        let preview = json!({"releaseId":f.release,"clusterId":Uuid::now_v7()});
        assert!(f.store.change(&assistant, route("experimentPreview"), Some(f.experiment), None, "preview", &preview).await.is_err());
        let transfer = f.store.change(&teacher, member, Some(f.course), None, "transfer", &student(other)).await?;
        assert_eq!(transfer.body["sectionIds"], json!([other]));
        assert!(!access().await?);
        let appeals = f.store.read(&assistant,"appeals",None,Some(submission),&q).await?;
        assert_eq!(appeals["items"], json!([]));
        assert!(f.store.change(&assistant, route("experimentResolveAppeal"), Some(learner_appeal),
            None, "cannot-resolve", &json!({"response":"Reviewed","regrade":false})).await.is_err());
        for (kind, id) in [("assignments",f.assignment),("submissions",submission),("evaluations",attempt)] {
            assert!(f.store.read(&assistant, kind, Some(id), None, &q).await.is_err());
        }
        for kind in ["assignments","submissions","evaluations","grades"] {
            let page = f.store.read(&assistant, kind, None, Some(f.experiment), &q).await?;
            assert_eq!(page["items"], json!([]));
        }
        assert!(!f.store.gradebook_csv(&assistant, f.experiment).await?.contains(",70,70,false,"));
        assert!(f.store.change(&assistant, adjustment, Some(f.experiment), Some(attempt), "review", &body).await.is_err());
        assert!(f.store.change(&assistant, route("experimentRegrade"), Some(attempt), None, "regrade", &json!({})).await.is_err());
        assert!(f.store.change(&assistant, route("experimentResetAssignment"), Some(f.assignment), None, "reset", &json!({"confirm":true})).await.is_err());
        let remove = route("experimentRemoveMember");
        let subject = json!({"issuer":assistant.issuer,"subjectId":assistant.subject});
        f.store.change(&teacher, remove, Some(f.course), None, "remove", &subject).await?;
        assert!(f.store.gradebook_csv(&assistant, f.experiment).await.is_err());
        assert!(f.store.read(&assistant, "experiments", Some(f.experiment), None, &q).await.is_err());
        let last = json!({"issuer":teacher.issuer,"subjectId":teacher.subject});
        assert_eq!(f.store.change(&teacher, remove, Some(f.course), None, "remove-last", &last).await.unwrap_err().status,
            http::StatusCode::CONFLICT);
        Ok(())
    }).await
}

#[tokio::test]
async fn viewer_role_is_bound_to_each_verified_caller_and_course() -> TestResult {
    postgres::run(|pool| async move {
        let first = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let second = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let f = fixture(pool, &first, &second).await?;
        let another = Uuid::now_v7();
        sqlx::query("INSERT INTO experiment.courses(id,name,billing_project_id) VALUES($1,'other',$2)")
            .bind(another).bind(f.project).execute(&f.store.pool).await?;
        sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role)
                     VALUES($1,$2,$3,$4,'teacher'),($5,$2,$6,$7,'assistant')")
            .bind(Uuid::now_v7()).bind(another).bind(&first.issuer).bind(&first.subject)
            .bind(Uuid::now_v7()).bind(&second.issuer).bind(&second.subject).execute(&f.store.pool).await?;
        let q = ListQuery::default();
        for (actor, role) in [(&first,"teacher"),(&second,"assistant")] {
            let page = f.store.read(actor,"courses",None,None,&q).await?;
            let courses = page["items"].as_array().ok_or("missing courses")?;
            for (id,expected) in [(f.course,"student"),(another,role)] {
                let item = courses.iter().find(|entry| entry["id"] == json!(id)).ok_or("course missing")?;
                let detail = f.store.read(actor,"courses",Some(id),None,&q).await?;
                for view in [item,&detail] {
                    assert_eq!(view["viewerRole"], expected);
                    assert!(view.get("inviteCodeSha256").is_none());
                }
            }
        }
        f.store.change(&first, route("experimentRemoveMember"), Some(another), None, "revoke",
            &json!({"issuer":second.issuer,"subjectId":second.subject})).await?;
        assert!(f.store.read(&second,"courses",Some(another),None,&q).await.is_err());
        let page = f.store.read(&second,"courses",None,None,&q).await?;
        assert_eq!(page["items"].as_array().ok_or("missing courses")?.len(), 1);
        assert_eq!(page["items"][0]["id"], json!(f.course));
        Ok(())
    }).await
}

#[tokio::test]
async fn restoring_a_deleted_assignment_is_serialized_and_keeps_evidence() -> TestResult {
    postgres::run(|pool| async move {
        let mut student = signed_student("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let mut other = signed_student("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let f = fixture(pool, &student, &other).await?;
        for actor in [&mut student, &mut other] {
            actor.visible_projects.push(f.project);
            actor.writable_projects.push(f.project);
        }
        let ws = Uuid::now_v7();
        let origin = Uuid::now_v7();
        sqlx::query("UPDATE experiment.releases SET snapshot=snapshot||jsonb_build_object(
                    'opensAt','2000-01-01T00:00:00.000Z','dueAt','2099-01-01T00:00:00.000Z','lateUntil',NULL,
                    'evalLimit',1),eval_limit=1 WHERE id=$1")
            .bind(f.release).execute(&f.store.pool).await?;
        sqlx::query("UPDATE experiment.assignments SET workspace_id=$1 WHERE id=$2")
            .bind(ws).bind(f.assignment).execute(&f.store.pool).await?;
        sqlx::query("INSERT INTO workspace.workspaces(id,project_id,cluster_id,name,parameters,status,origin_service_client,origin_operation_id)
                     SELECT workspace_id,project_id,cluster_id,'exercise','{}','deleted','labweaver-experiment',$2
                     FROM experiment.assignments WHERE id=$1")
            .bind(f.assignment).bind(origin).execute(&f.store.pool).await?;
        sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status)
                     VALUES($1,$2,$3,$4,$5,$6,'experimentCreateAssignment','succeeded')")
            .bind(origin).bind(f.project).bind(&student.subject).bind(&student.issuer)
            .bind(&student.client_id).bind(f.assignment).execute(&f.store.pool).await?;
        sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload,completed_at)
                     VALUES($1,'workspace',$2,jsonb_build_object('workspaceId',$3::uuid),now())")
            .bind(origin).bind(f.assignment).bind(ws).execute(&f.store.pool).await?;
        let sub = submission(&f,1000,false).await?;
        let evaluation = attempt(&f,sub,Some("73"),1001).await?;
        sqlx::query("UPDATE experiment.evaluation_attempts SET published_at=now() WHERE id=$1")
            .bind(evaluation).execute(&f.store.pool).await?;
        let q = ListQuery::default();
        let detail = f.store.read(&student,"assignments",Some(f.assignment),None,&q).await?;
        let page = f.store.read(&student,"assignments",None,Some(f.experiment),&q).await?;
        assert_eq!(page["items"][0], detail);
        assert_eq!(detail["status"], "workspace_deleted");
        assert_eq!(detail["canRestore"], true);
        let reset = route("experimentResetAssignment");
        let args = json!({"confirm":true});
        let restore = |key| f.store.change(&student, reset, Some(f.assignment), None, key, &args);
        assert!(f.store.change(&other, reset, Some(f.assignment), None, "foreign", &args).await.is_err());
        assert!(f.store.change(&student, reset, Some(f.assignment), None, "switch",
            &json!({"confirm":true,"releaseId":Uuid::now_v7()})).await.is_err());
        let (a,b) = tokio::join!(restore("one"),restore("two"));
        let (accepted, rejected, key) = match (a,b) {
            (Ok(a),Err(b)) => (a,b,"one"),
            (Err(a),Ok(b)) => (b,a,"two"),
            _ => return Err("concurrent restore did not reserve exactly one operation".into()),
        };
        assert_eq!(rejected.status, http::StatusCode::CONFLICT);
        assert_eq!(restore(key).await?.body, accepted.body);
        assert_eq!(accepted.body["objectId"], json!(f.assignment));
        let op = Uuid::parse_str(accepted.body["operationId"].as_str().ok_or("missing operation")?)?;
        let facts = f.store.operation(None,op).await?;
        assert!(facts["intent"]["oldWorkspaceId"].is_null());
        let pending = f.store.read(&student,"assignments",Some(f.assignment),None,&q).await?;
        assert_eq!(pending["status"],"creating");
        assert_eq!(pending["canRestore"],false);
        assert_eq!(pending["releaseId"],json!(f.release));
        let grades = f.store.read(&student,"grades",None,Some(f.experiment),&q).await?;
        assert_eq!(grades["items"][0]["score"]["earned"],"73");
        assert_eq!(grades["items"][0]["released"],true);
        let frozen = f.store.read(&student,"submissions",Some(sub),None,&q).await?;
        assert_eq!(frozen["status"],"frozen");
        assert!(frozen["manifest"][0]["size"].as_u64().is_some_and(|n| n>0));
        let limit = f.store.change(&student,route("experimentEvaluate"),None,None,"retry",
            &json!({"submissionId":sub})).await.unwrap_err();
        assert_eq!(limit.code,"eval_limit_reached");
        Ok(())
    }).await
}

#[tokio::test]
async fn concurrent_evaluation_admission_replays_one_durable_attempt() -> TestResult {
    postgres::run(|pool| async move {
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
        assert!(value["intent"].is_null());
        let service = f.store.operation(None, op).await?;
        assert_eq!(service["intent"]["submissionId"], json!(submission));
        assert_eq!(service["intent"]["materialProjectId"], json!(f.project));
        let task = &service["intent"]["resourceRequests"][0]["body"];
        assert_eq!(task["owner"]["ownerId"], original["objectId"]);
        assert_eq!(task["spec"]["inputArtifacts"][0]["path"], "solution.py");
        assert_eq!(task["spec"]["evaluation"]["attemptId"], original["objectId"]);
        Ok(())
    })
    .await
}

//! Exercise the migrated projections and audit transaction in a disposable test database.
use contracts::{UtcTimestamp, platform::{AuditActorKind, ConnectionAuditEvent, ConnectionEventKind}};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use supervisor_service::audit::record_connection;
use test_support::{TestResult, postgres};
use uuid::Uuid;

async fn course(pool: &PgPool, project: Uuid, course: Uuid, section: Uuid) -> TestResult {
    let payer = Uuid::now_v7();
    let lab = Uuid::now_v7();
    let release = Uuid::now_v7();
    sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id,hidden) VALUES($1,'course',$1,true),($2,'assignment',$1,true)")
        .bind(payer).bind(project).execute(pool).await?;
    sqlx::query("INSERT INTO experiment.courses(id,name,billing_project_id) VALUES($1,'course',$2)")
        .bind(course).bind(payer).execute(pool).await?;
    sqlx::query("INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$2,$3,'lab')")
        .bind(lab).bind(course).bind(payer).execute(pool).await?;
    sqlx::query("INSERT INTO experiment.releases(id,lab_id,version,snapshot) VALUES($1,$2,1,'{}')")
        .bind(release).bind(lab).execute(pool).await?;
    sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,billing_project_id,subject_issuer,subject_id,status) \
                 VALUES($1,$2,$3,$4,'issuer','student','ready')")
        .bind(Uuid::now_v7()).bind(release).bind(project).bind(payer).execute(pool).await?;
    for (subject, role) in [("teacher", "teacher"), ("assistant", "assistant"), ("unassigned", "assistant"),
        ("student", "student"), ("admin", "teacher")] {
        sqlx::query("INSERT INTO platform.accounts(id,issuer,subject,username,status,platform_admin,created_by) \
                     VALUES($1,'issuer',$2,$2,'active',$3,'test')")
            .bind(Uuid::now_v7()).bind(subject).bind(subject == "admin").execute(pool).await?;
        sqlx::query("INSERT INTO platform.memberships(id,project_id,issuer,subject_id,role) VALUES($1,$2,'issuer',$3,'editor')")
            .bind(Uuid::now_v7()).bind(project).bind(subject).execute(pool).await?;
        sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,'issuer',$3,$4)")
            .bind(Uuid::now_v7()).bind(course).bind(subject).bind(role).execute(pool).await?;
    }
    sqlx::query("INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,'first')")
        .bind(section).bind(course).execute(pool).await?;
    sqlx::query("INSERT INTO experiment.section_members(section_id,issuer,subject_id) VALUES($1,'issuer','student')")
        .bind(section).execute(pool).await?;
    sqlx::query("INSERT INTO experiment.section_assistants(section_id,issuer,subject_id) VALUES($1,'issuer','assistant')")
        .bind(section).execute(pool).await?;
    Ok(())
}

#[tokio::test]
async fn staff_access_is_a_single_companion_to_authorized_machine_events() -> TestResult {
    postgres::run(|pool| async move {
        let project = Uuid::now_v7();
        let course_id = Uuid::now_v7();
        let section = Uuid::now_v7();
        course(&pool, project, course_id, section).await?;
        let cluster = Uuid::now_v7();
        let container = Uuid::now_v7();
        let vm = Uuid::now_v7();
        sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) \
                     VALUES($1,'audit','https://api.invalid','credential','ca','https://access.invalid')")
            .bind(cluster).execute(&pool).await?;
        for (resource, kind) in [(container, "container"), (vm, "vm")] {
            sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,lifecycle) \
                         VALUES($1,$2,$2,$3,'workspace',$4,$5,'ready')")
                .bind(resource).bind(project).bind(cluster).bind(Uuid::now_v7()).bind(kind).execute(&pool).await?;
        }
        let now = time::OffsetDateTime::now_utc();
        let at = UtcTimestamp::from_utc(now.replace_nanosecond(0)?)?;
        let mut event = ConnectionAuditEvent {
            event_id: Uuid::now_v7(), at, kind: ConnectionEventKind::TerminalConnect,
            actor_issuer: "issuer".into(), actor_subject: "teacher".into(),
            actor_client_id: "labweaver-web".into(), actor_kind: Some(AuditActorKind::User),
            project_id: Some(project), resource_id: Some(container), client_ip: Some("2001:db8::1".into()),
            object: Uuid::now_v7().to_string(), detail: json!({"role":"assistant","path":"private"}),
        };
        for (kind, expected, resource, subject) in [
            (ConnectionEventKind::TerminalConnect, "terminal_connect", container, "teacher"),
            (ConnectionEventKind::ConsoleConnect, "console_connect", vm, "assistant"),
            (ConnectionEventKind::TunnelConnect, "tunnel_connect", vm, "teacher"),
            (ConnectionEventKind::FileRead, "file_read", container, "assistant"),
            (ConnectionEventKind::FileWrite, "file_write", container, "teacher"),
        ] {
            event.event_id = Uuid::now_v7();
            event.kind = kind;
            event.resource_id = Some(resource);
            event.actor_subject = subject.into();
            if matches!(kind, ConnectionEventKind::FileRead | ConnectionEventKind::FileWrite) {
                event.project_id = None;
                event.actor_kind = None;
                event.object = resource.to_string();
            }
            record_connection(&pool, &event).await?;
            record_connection(&pool, &event).await?;
            let rows = sqlx::query("SELECT id,kind,detail,at,actor_issuer,actor_subject,host(client_ip) AS ip,project_id,object \
                FROM platform.audit_events WHERE id=$1 OR detail->>'sourceEventId'=$1::uuid::text ORDER BY kind='staff_access'")
                .bind(event.event_id).fetch_all(&pool).await?;
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].try_get::<String, _>("kind")?, expected);
            let row = &rows[1];
            assert_eq!(row.try_get::<String, _>("kind")?, "staff_access");
            assert_eq!(row.try_get::<String, _>("actor_issuer")?, "issuer");
            assert_eq!(row.try_get::<String, _>("actor_subject")?, subject);
            assert_eq!(row.try_get::<String, _>("ip")?, "2001:db8::1");
            assert_eq!(row.try_get::<time::OffsetDateTime, _>("at")?, at.get());
            assert_eq!(row.try_get::<Uuid, _>("project_id")?, project);
            assert_eq!(row.try_get::<String, _>("object")?, event.object);
            let detail: Value = row.try_get("detail")?;
            assert_eq!(detail["role"], subject);
            assert_eq!(detail["resourceId"], json!(resource));
            assert_eq!(detail["accessKind"], expected);
            assert_eq!(detail["courseId"], json!(course_id));
            assert_eq!(detail["resourceKind"], if resource == vm { "vm" } else { "container" });
            assert!(detail.get("path").is_none());
        }
        sqlx::query("DELETE FROM experiment.section_assistants WHERE section_id=$1")
            .bind(section).execute(&pool).await?;
        for subject in ["unassigned", "assistant", "student", "admin"] {
            event.actor_subject = subject.into();
            event.event_id = Uuid::now_v7();
            record_connection(&pool, &event).await?;
        }
        event.actor_subject = "teacher".into();
        event.event_id = Uuid::now_v7();
        event.actor_kind = Some(AuditActorKind::PlatformAdmin);
        record_connection(&pool, &event).await?;
        event.actor_kind = None;
        // Replaying after a role change must not turn the earlier event into a staff access.
        record_connection(&pool, &event).await?;
        event.event_id = Uuid::now_v7();
        event.project_id = Some(Uuid::now_v7());
        record_connection(&pool, &event).await?;
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.audit_events WHERE kind='staff_access'")
            .fetch_one(&pool).await?;
        assert_eq!(total, 5);
        Ok(())
    }).await
}

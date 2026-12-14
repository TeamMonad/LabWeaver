use contracts::resource::PutProjectLimits;
use resource_service::{Error, limits, network::ProjectLimits, pools::course_limits};
use sqlx::PgPool;
use test_support::{TestResult, postgres};
use uuid::Uuid;

async fn reserve(pool: &PgPool, machine: Uuid) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    course_limits::reserve_execution(&mut tx, machine).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn course_execution_is_approved_once_per_project_and_bounded_by_the_whole_chain() -> TestResult {
    postgres::run(|pool| async move {
        // The isolated fixture is not a service principal. Inspect the actual
        // runtime grants without requiring permission to impersonate that role.
        let (views_read_only, ledger_access, base_tables_private, course_columns): (bool, bool, bool, bool) =
            sqlx::query_as(
                "SELECT bool_and(has_schema_privilege('lw_resource_runtime',split_part(v,'.',1),'USAGE')
                            AND has_table_privilege('lw_resource_runtime',v,'SELECT')
                            AND NOT has_table_privilege('lw_resource_runtime',v,'INSERT,UPDATE,DELETE')),
                    has_table_privilege('lw_resource_runtime','resource.course_limit_approvals','SELECT')
                    AND has_table_privilege('lw_resource_runtime','resource.course_execution_reservations','SELECT')
                    AND has_table_privilege('lw_resource_runtime','resource.course_execution_reservations','INSERT')
                    AND has_table_privilege('lw_resource_runtime','resource.course_execution_reservations','UPDATE'),
                    NOT has_table_privilege('lw_resource_runtime','platform.projects','SELECT')
                    AND NOT has_table_privilege('lw_resource_runtime','experiment.assignments','SELECT')
                    AND NOT has_table_privilege('lw_resource_runtime','experiment.courses','SELECT'),
                    has_column_privilege('lw_resource_runtime','experiment.courses','id','SELECT')
                    AND has_column_privilege('lw_resource_runtime','experiment.courses','archived_at','SELECT')
                    AND has_column_privilege('lw_resource_runtime','experiment.courses','concurrency_cap','SELECT')
                    AND NOT has_column_privilege('lw_resource_runtime','experiment.courses','invite_code_sha256','SELECT')
                 FROM unnest(ARRAY['platform.course_quota_projects','experiment.course_quota_courses',
                                   'experiment.course_quota_projects','experiment.course_individual_projects']) AS views(v)",
            ).fetch_one(&pool).await?;
        assert!(views_read_only, "Resource needs read-only access to the quota views");
        assert!(ledger_access, "Resource cannot record or release its own reservations");
        assert!(base_tables_private, "quota access must not grant full project, assignment or course reads");
        assert!(course_columns, "course admission requires cap and lifecycle, never invite codes");
        let org = Uuid::now_v7();
        let course = Uuid::now_v7();
        let payer = Uuid::now_v7();
        let students = [Uuid::now_v7(), Uuid::now_v7()];
        let root = Uuid::now_v7();
        let defaults = ProjectLimits { cpu:"4".into(), memory:"8Gi".into(), storage_gib:50,
            gpu:0, vm_count:1, privileged_containers:false };
        sqlx::query("INSERT INTO platform.organizations(id,name,kind) VALUES($1,'teaching','college')")
            .bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO platform.projects(id,name,organization_id,billing_project_id,hidden)
            SELECT p,p::text,$1,$2,true FROM unnest($3::uuid[]) p")
            .bind(org).bind(payer).bind([payer,students[0],students[1]]).execute(&pool).await?;
        sqlx::query("INSERT INTO platform.operations(operation_id,project_id,object_id,action,status,actor,client_id)
            SELECT gen_random_uuid(),id,id,CASE WHEN id=billing_project_id THEN 'createCoursePayerProject'
            ELSE 'createCourseStudentProject' END,'succeeded',current_user,current_user FROM platform.projects WHERE organization_id=$1")
            .bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.courses(id,name,organization_id,billing_project_id,concurrency_cap)
            VALUES($1,'course',$2,$3,2)").bind(course).bind(org).bind(payer).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$1,$2,'lab')")
            .bind(course).bind(payer).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.releases(id,lab_id,version,snapshot) VALUES($1,$1,1,'{}')")
            .bind(course).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role)
            SELECT gen_random_uuid(),$1,current_user,p::text,'student' FROM unnest($2::uuid[]) p")
            .bind(course).bind([students[0],students[1],Uuid::now_v7()]).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,billing_project_id,subject_issuer,subject_id)
            SELECT gen_random_uuid(),$1,p,$2,current_user,p::text FROM unnest($3::uuid[]) p")
            .bind(course).bind(payer).bind(students).execute(&pool).await?;
        sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url)
            VALUES($1,'primary','https://localhost','ref','ca','https://localhost')").bind(root).execute(&pool).await?;
        sqlx::query("INSERT INTO resource.pools(id,kind,owner_id,parent_pool_id,cpu,memory,storage_gib,gpu,vm_count,credits_account_project_id)
            VALUES($1,'platform',NULL,NULL,'12','20Gi',144,'2',6,NULL),($2,'organization',$2,$1,'12','20Gi',144,'2',6,NULL),
                  ($3,'course',$3,$2,'6','10Gi',72,'0',3,$4)")
            .bind(root).bind(org).bind(course).bind(payer).execute(&pool).await?;
        sqlx::query("INSERT INTO resource.project_limits(project_id,cpu,memory,storage_gib,gpu,vm_count) VALUES($1,'4','8Gi',50,0,1)")
            .bind(payer).execute(&pool).await?;
        let snapshot = course_limits::snapshot(&pool,&defaults,course).await?;
        assert!(!snapshot.approved);
        assert_eq!(snapshot.missing_individual_projects,1);
        assert_eq!(snapshot.students.len(),2);
        let early=Uuid::now_v7();
        sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,course_id)
            VALUES($1,$2,$3,$4,'workspace',gen_random_uuid(),'vm',$5)")
            .bind(early).bind(students[0]).bind(payer).bind(root).bind(course).execute(&pool).await?;
        reserve(&pool,early).await?;
        assert!(course_limits::snapshot(&pool,&defaults,course).await?.students.iter().all(|s| !s.reserved));
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=$1")
            .bind(early).execute(&pool).await?;
        let approval = PutProjectLimits { cpu:"6".into(), memory:"10Gi".into(), storage_gib:72,
            vm_count:3,gpu:2,privileged_containers:true };
        limits::put_limits(&pool,payer,1,&approval).await?;
        assert!(limits::put_limits(&pool,payer,1,&approval).await.is_err());
        let snapshot = course_limits::snapshot(&pool,&defaults,course).await?;
        assert!(snapshot.approved && snapshot.students.iter().all(|s|!s.reserved));
        assert_eq!(snapshot.available.vm_count,Some(3));
        assert_eq!(snapshot.limits.gpu,0);
        assert!(!snapshot.limits.privileged_containers);
        sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,course_id)
            SELECT p,p,$1,$2,'workspace',gen_random_uuid(),'vm',$3 FROM unnest($4::uuid[]) p")
            .bind(payer).bind(root).bind(course).bind(students).execute(&pool).await?;
        let (a,b)=tokio::join!(reserve(&pool,students[0]),reserve(&pool,students[1]));
        let (won,lost,error)=match (a,b) {
            (Ok(()),Err(e)) => (students[0],students[1],e),
            (Err(e),Ok(())) => (students[1],students[0],e),
            other => panic!("expected one reservation: {other:?}"),
        };
        assert_eq!(error.code,"organization_pool_exhausted");
        reserve(&pool,won).await?;
        let peers=[Uuid::now_v7(),Uuid::now_v7()];
        sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,course_id)
            SELECT sibling,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,course_id
            FROM resource.resource_locations CROSS JOIN unnest($2::uuid[]) sibling WHERE resource_id=$1")
            .bind(won).bind(peers).execute(&pool).await?;
        for peer in peers { reserve(&pool,peer).await?; }
        let snapshot=course_limits::snapshot(&pool,&defaults,course).await?;
        assert_eq!(snapshot.available.vm_count,Some(0));
        assert!(!snapshot.overcommitted);
        assert_eq!(snapshot.students.iter().filter(|s|s.reserved).count(),1);
        let effective=limits::effective(&pool,&defaults,won).await?.0;
        assert_eq!((effective.vm_count,effective.storage_gib,effective.gpu,effective.privileged_containers),(3,72,0,false));
        assert_eq!(limits::effective(&pool,&defaults,lost).await?.0,defaults);
        sqlx::query("UPDATE platform.projects SET hidden=false WHERE id=$1").bind(won).execute(&pool).await?;
        assert_eq!(limits::effective(&pool,&defaults,won).await?.0,defaults);
        sqlx::query("UPDATE platform.projects SET hidden=true WHERE id=$1").bind(won).execute(&pool).await?;
        let mut tx=pool.begin().await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='stopped' WHERE resource_id=$1").bind(won).execute(&mut *tx).await?;
        course_limits::release_execution(&mut tx,won).await?;
        tx.commit().await?;
        assert_eq!(limits::effective(&pool,&defaults,won).await?.0.vm_count,3);
        let mut tx=pool.begin().await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=$1").bind(won).execute(&mut *tx).await?;
        course_limits::release_execution(&mut tx,won).await?;
        tx.commit().await?;
        assert_eq!(limits::effective(&pool,&defaults,won).await?.0.vm_count,3);
        let mut tx=pool.begin().await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=ANY($1)")
            .bind(peers).execute(&mut *tx).await?;
        course_limits::release_execution(&mut tx,peers[1]).await?;
        tx.commit().await?;
        assert_eq!(limits::effective(&pool,&defaults,won).await?.0,defaults);
        sqlx::query("UPDATE resource.pools SET vm_count=5 WHERE id=$1").bind(root).execute(&pool).await?;
        assert_eq!(reserve(&pool,lost).await.unwrap_err().code,"organization_pool_exhausted");
        assert!(course_limits::snapshot(&pool,&defaults,course).await?.overcommitted);
        sqlx::query("UPDATE resource.pools SET vm_count=6 WHERE id=$1").bind(root).execute(&pool).await?;
        reserve(&pool,lost).await?;
        sqlx::query("UPDATE resource.pools SET cpu='16',memory='28Gi',vm_count=7,storage_gib=194 WHERE id IN ($1,$2)")
            .bind(root).bind(org).execute(&pool).await?;
        let lower = PutProjectLimits { cpu:"4".into(), memory:"8Gi".into(), storage_gib:50,
            vm_count:1,gpu:0,privileged_containers:false };
        limits::put_limits(&pool,lost,0,&lower).await?;
        assert_eq!(limits::effective(&pool,&defaults,lost).await?,(defaults.clone(),1));
        let snapshot=course_limits::snapshot(&pool,&defaults,course).await?;
        assert_eq!(snapshot.available.vm_count,Some(2));
        assert_eq!(snapshot.students.iter().find(|s|s.project_id==lost).unwrap().limits.vm_count,1);
        sqlx::query("UPDATE platform.projects SET hidden=false WHERE id=$1").bind(payer).execute(&pool).await?;
        assert_eq!(limits::effective(&pool,&defaults,lost).await?.0,defaults);
        assert_eq!(course_limits::snapshot(&pool,&defaults,course).await.unwrap_err().status,http::StatusCode::NOT_FOUND);
        Ok(())
    }).await
}

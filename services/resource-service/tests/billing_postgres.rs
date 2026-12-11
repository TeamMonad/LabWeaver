use resource_service::billing::{
    self, BillingActor, BillingError, BillingStore, CreditOperation, MeterAllocation,
    ProjectionObservation,
};
use sqlx::PgPool;
use test_support::{TestResult, postgres};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
async fn actor() -> TestResult<BillingActor> {
    let (caller, _) = test_support::verified_caller("LABWEAVER_TEST_ADMIN_TOKEN_FILE").await?;
    Ok(BillingActor {
        scope: persistence::mutation::MutationScope::User {
            issuer: caller.issuer.clone(),
            client_id: caller.client_id().into(),
            subject: caller.claims.sub.clone(),
        },
        actor: caller.claims.sub.clone(),
        client_id: caller.client_id().into(),
        platform_admin: caller.platform_admin(),
    })
}
async fn project(pool: &PgPool) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'credits behavior case',$1)").bind(id).execute(pool).await?;
    Ok(id)
}
async fn grant(
    store: &BillingStore,
    actor: &BillingActor,
    project: Uuid,
    amount: &str,
    key: &str,
) -> TestResult<serde_json::Value> {
    Ok(store
        .admin_operation(
            actor,
            key,
            &CreditOperation::Grant {
                project_id: project,
                amount: amount.into(),
                reason: "test funded account".into(),
            },
        )
        .await?)
}
async fn resource(pool: &PgPool, project: Uuid, payer: Uuid) -> TestResult<Uuid> {
    let cluster = Uuid::now_v7();
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,$2,'https://api.invalid','credential','ca','https://access.invalid')").bind(cluster).bind(cluster.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind) VALUES($1,$2,$3,$4,'project',$2,'container')").bind(id).bind(project).bind(payer).bind(cluster).execute(pool).await?;
    Ok(id)
}
async fn enable_fixture(pool: &PgPool, at: OffsetDateTime) -> TestResult {
    sqlx::query("INSERT INTO resource.billing_settings(version,billing_enabled,effective_from) SELECT COALESCE(max(version),0)+1,true,$1 FROM resource.billing_settings").bind(at).execute(pool).await?;
    sqlx::query("INSERT INTO resource.rate_versions(id,meter,resource_class,credits_per_unit,unit,effective_from) VALUES($1,'vcpu_hour','container',1,'vcpu_hour',$2)").bind(Uuid::now_v7()).bind(at).execute(pool).await?;
    Ok(())
}
fn meter() -> MeterAllocation {
    MeterAllocation {
        meter: "vcpu_hour".into(),
        resource_class: "container".into(),
        allocated: "2.000000".into(),
    }
}
fn observation(id: Uuid, at: OffsetDateTime) -> ProjectionObservation {
    ProjectionObservation {
        resource_id: id,
        resource_uid: id.to_string(),
        incarnation: "pod-generation-1".into(),
        observed_at: at,
        known: true,
        component: "compute".into(),
        allocation: vec![meter()],
    }
}
#[tokio::test]
async fn exact_allocation_charge_replay_unknown_and_existing_debt() -> TestResult {
    postgres::run(|pool|async move {
        let actor=actor().await?;let source=project(&pool).await?;let payer=project(&pool).await?;let store=BillingStore::new(pool.clone());let id=resource(&pool,source,payer).await?;
        grant(&store,&actor,payer,"0.500000","fund").await?;
        let at=OffsetDateTime::now_utc()-Duration::hours(2);
        let at=at.replace_nanosecond(at.nanosecond()/1_000_000*1_000_000+400_000)?;enable_fixture(&pool,at-Duration::seconds(1)).await?;
        let mut tx=pool.begin().await?;billing::admit(&mut tx,payer,&[meter()],at).await?;tx.commit().await?;
        for i in 0..=60 {
            let observation=observation(id,at+Duration::seconds(i*30));
            store.observe(&observation).await?;
            store.observe(&observation).await?;
            store.observe(&self::observation(id,observation.observed_at+Duration::microseconds(50))).await?;
            if i>1 {store.observe(&self::observation(id,at+Duration::seconds((i-2)*30))).await?;}
        }
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM resource.usage_intervals WHERE resource_id=$1 ORDER BY sequence DESC").bind(id).fetch_all(&pool).await?;
        assert_eq!(ids.len(),60);
        for id in &ids {assert!(store.settle(*id).await?);assert!(!store.settle(*id).await?);}
        assert_eq!(store.account(payer).await?.balance,"-0.500000");
        assert_eq!(store.account(payer).await?.spent,"1.000000");
        let total:String=sqlx::query_scalar("SELECT sum(amount)::text FROM resource.charges WHERE project_id=$1 AND billing_project_id=$2").bind(source).bind(payer).fetch_one(&pool).await?;assert_eq!(total,"1.000000");
        let mut tx=pool.begin().await?;assert!(matches!(billing::admit(&mut tx,payer,&[meter()],at).await,Err(BillingError::InsufficientCredits)));tx.rollback().await?;
        let mut unknown=observation(id,at+Duration::seconds(1830));unknown.known=false;store.observe(&unknown).await?;store.settle_pending(200).await?;
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM resource.usage_intervals WHERE resource_id=$1 AND measurement_status='measurement_unknown' AND NOT settled").bind(id).fetch_one(&pool).await?;assert_eq!(count,1);
        assert_eq!(store.account(payer).await?.spent,"1.000000");
        let zero=project(&pool).await?;let mut tx=pool.begin().await?;assert!(matches!(billing::admit(&mut tx,zero,&[meter()],at).await,Err(BillingError::InsufficientCredits)));tx.rollback().await?;
        Ok(())
    }).await
}
#[tokio::test]
async fn gaps_never_block_deletion_but_pending_known_usage_freezes_its_price() -> TestResult {
    postgres::run(|pool| async move {
        let actor = actor().await?;
        let project = project(&pool).await?;
        let store = BillingStore::new(pool.clone());
        let id = resource(&pool, project, project).await?;
        let at = OffsetDateTime::now_utc();
        enable_fixture(&pool, at).await?;
        store.observe(&observation(id, at)).await?;
        store.observe(&observation(id, at + Duration::seconds(46))).await?;
        store.observe(&observation(id, at + Duration::seconds(76))).await?;
        let pending = "SELECT count(*) FROM resource.project_references \
                       WHERE project_id=$1 AND kind='usage_interval'";
        assert_eq!(sqlx::query_scalar::<_, i64>(pending).bind(project).fetch_one(&pool).await?, 1);
        let repricing = billing::RateVersion {
            id: Uuid::now_v7(),
            meter: "vcpu_hour".into(),
            resource_class: "container".into(),
            credits_per_unit: "2".into(),
            unit: "vcpu_hour".into(),
            effective_from: at + Duration::seconds(60),
            effective_until: None,
        };
        assert!(matches!(
            store.publish_rate(&actor, "reprice", &serde_json::to_value(repricing)?).await,
            Err(BillingError::Conflict)
        ));
        store.settle_pending(100).await?;
        store.settle_pending(100).await?;
        assert_eq!(store.account(project).await?.spent, "0.016666");
        assert_eq!(sqlx::query_scalar::<_, i64>(pending).bind(project).fetch_one(&pool).await?, 0);
        let gaps: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM resource.usage_intervals u LEFT JOIN resource.charges c ON c.interval_id=u.id \
             WHERE resource_id=$1 AND measurement_status='measurement_unknown' \
             AND NOT settled AND u.allocated IS NULL AND c.id IS NULL",
        ).bind(id).fetch_one(&pool).await?;
        assert_eq!(gaps, 1);
        Ok(())
    }).await
}
#[tokio::test]
async fn grant_transfer_replay_and_reverse_append_only() -> TestResult {
    postgres::run(|pool| async move {
        let actor = actor().await?;
        let from = project(&pool).await?;
        let to = project(&pool).await?;
        let store = BillingStore::new(pool.clone());
        let first = grant(&store, &actor, from, "5.000000", "grant").await?;
        let replay = grant(&store, &actor, from, "5.000000", "grant").await?;
        assert_eq!(first, replay);
        assert_eq!(store.account(from).await?.balance, "5.000000");
        let transfer = CreditOperation::Transfer {
            project_id: from,
            destination_project_id: to,
            amount: "2.000000".into(),
            reason: "transfer allowance".into(),
        };
        let first = store.admin_operation(&actor, "transfer", &transfer).await?;
        assert_eq!(
            store.admin_operation(&actor, "transfer", &transfer).await?,
            first
        );
        assert_eq!(store.account(from).await?.balance, "3.000000");
        assert_eq!(store.account(to).await?.balance, "2.000000");
        let before: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.credit_entries")
            .fetch_one(&pool)
            .await?;
        let entry: Uuid = serde_json::from_value(first["entryIds"][0].clone())?;
        let reverse = CreditOperation::Reverse {
            entry_id: entry,
            reason: "undo transfer".into(),
        };
        store.admin_operation(&actor, "reverse", &reverse).await?;
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.credit_entries")
            .fetch_one(&pool)
            .await?;
        assert_eq!(after, before + 2);
        assert_eq!(store.account(from).await?.balance, "5.000000");
        assert_eq!(store.account(to).await?.balance, "0.000000");
        assert!(matches!(
            store
                .admin_operation(&actor, "reverse-again", &reverse)
                .await,
            Err(BillingError::Conflict)
        ));
        assert!(
            sqlx::query("UPDATE resource.credit_entries SET amount=0 WHERE id=$1")
                .bind(entry)
                .execute(&pool)
                .await
                .is_err()
        );
        let changed = CreditOperation::Grant {
            project_id: from,
            amount: "6.000000".into(),
            reason: "test funded account".into(),
        };
        assert!(matches!(
            store.admin_operation(&actor, "grant", &changed).await,
            Err(BillingError::IdempotencyConflict)
        ));
        Ok(())
    })
    .await
}
#[tokio::test]
async fn rate_boundaries_and_retained_volume_keep_distinct_cursors() -> TestResult {
    postgres::run(|pool|async move {
        let actor=actor().await?; let project=project(&pool).await?;let store=BillingStore::new(pool.clone());let id=resource(&pool,project,project).await?;
        grant(&store,&actor,project,"1.000000","grant").await?;
        let at=OffsetDateTime::now_utc()-Duration::hours(2);enable_fixture(&pool,at-Duration::seconds(1)).await?;
        let rate=billing::RateVersion {id:Uuid::now_v7(),meter:"vcpu_hour".into(),resource_class:"container".into(),credits_per_unit:"2.000000".into(),unit:"vcpu_hour".into(),effective_from:at+Duration::seconds(15),effective_until:None};
        store.publish_rate(&actor,"next-rate",&serde_json::to_value(rate)?).await?;
        let storage=billing::RateVersion {id:Uuid::now_v7(),meter:"gib_storage_hour".into(),resource_class:"volume".into(),credits_per_unit:"1.000000".into(),unit:"gib_storage_hour".into(),effective_from:at-Duration::seconds(1),effective_until:None};
        store.publish_rate(&actor,"storage-rate",&serde_json::to_value(storage)?).await?;
        store.observe(&observation(id,at)).await?;store.observe(&observation(id,at+Duration::seconds(30))).await?;store.settle_pending(100).await?;
        assert_eq!(store.account(project).await?.spent,"0.025000");
        let mut volume=observation(id,at);volume.component="volume:pvc-one".into();volume.resource_uid=Uuid::now_v7().to_string();volume.incarnation="pvc-one".into();volume.allocation=vec![MeterAllocation {meter:"gib_storage_hour".into(),resource_class:"volume".into(),allocated:"5.000000".into()}];
        store.observe(&volume).await?;
        let mut stopped=observation(id,at+Duration::seconds(60));stopped.allocation.clear();store.observe(&stopped).await?;
        for seconds in [30,60,90] {volume.observed_at=at+Duration::seconds(seconds);store.observe(&volume).await?;}
        store.settle_pending(100).await?;
        let storage_count:i64=sqlx::query_scalar("SELECT count(*) FROM resource.usage_intervals WHERE resource_id=$1 AND meter='gib_storage_hour' AND settled").bind(id).fetch_one(&pool).await?;assert_eq!(storage_count,3);
        let charge_count:i64=sqlx::query_scalar("SELECT count(*) FROM resource.charges c JOIN resource.usage_intervals u ON u.id=c.interval_id WHERE u.resource_id=$1 AND u.meter='vcpu_hour' AND u.sequence=0").bind(id).fetch_one(&pool).await?;assert_eq!(charge_count,2);
        let mut tx=pool.begin().await?;
        let missing=MeterAllocation {meter:"gib_memory_hour".into(),resource_class:"container".into(),allocated:"2.000000".into()};
        assert!(matches!(billing::admit(&mut tx,project,&[missing],at).await,
            Err(BillingError::MissingMeter { meter, class }) if meter == "gib_memory_hour" && class == "container"));
        tx.rollback().await?;
        Ok(())
    }).await
}

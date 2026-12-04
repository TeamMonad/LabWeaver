//! Ported from 274bdeac Access persistence cases: real stage `PostgreSQL`, one DB per test.
use access_gateway::store;
use auth::{KeyRing, OidcTransaction, provider::BrowserTokens};
use sqlx::Row;
use test_support::{TestResult, postgres};
use uuid::Uuid;

fn keys() -> TestResult<KeyRing> {
    Ok(KeyRing::parse(
        "test".into(),
        "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    )?)
}
#[tokio::test]
async fn oidc_binding_is_checked_before_atomic_consumption_and_expiry() -> TestResult {
    postgres::run(|pool| async move {
        let keys=keys()?;
        let first=OidcTransaction::generate()?;
        let second=OidcTransaction::generate()?;
        store::save_transaction(&pool,&keys,&first).await?;
        store::save_transaction(&pool,&keys,&second).await?;
        assert!(store::consume_transaction::<OidcTransaction>(&pool,&keys,&first.state,&second.browser_binding).await.is_err());
        let (a,b)=tokio::join!(store::consume_transaction::<OidcTransaction>(&pool,&keys,&first.state,&first.browser_binding),store::consume_transaction::<OidcTransaction>(&pool,&keys,&first.state,&first.browser_binding));
        assert_eq!(usize::from(a.is_ok())+usize::from(b.is_ok()),1);
        // A login transaction never completes a personal-token grant, and is not consumed by trying.
        assert!(store::consume_transaction::<access_gateway::tokens::PatTransaction>(&pool,&keys,&second.state,&second.browser_binding).await.is_err());
        assert_eq!(store::consume_transaction::<OidcTransaction>(&pool,&keys,&second.state,&second.browser_binding).await?,second);
        assert!(store::consume_transaction::<OidcTransaction>(&pool,&keys,&second.state,&second.browser_binding).await.is_err());
        let expired=OidcTransaction::generate()?; store::save_transaction(&pool,&keys,&expired).await?;
        sqlx::query("UPDATE access.oidc_transactions SET expires_at=now()-interval '1 second' WHERE state_sha256=$1").bind(store::digest(&expired.state)).execute(&pool).await?;
        assert!(store::consume_transaction::<OidcTransaction>(&pool,&keys,&expired.state,&expired.browser_binding).await.is_err());
        Ok(())
    }).await
}
#[tokio::test]
async fn encrypted_session_absolute_lifetime_idle_bound_and_revocation() -> TestResult {
    postgres::run(|pool| async move {
        let keys=keys()?;
        let access=store::random()?; let refresh=store::random()?; let csrf=store::random()?;
        let cookie=store::create_session(&pool,&keys,store::NewSession {
            issuer:"https://issuer.example",subject:"opaque-subject",client:"browser",sid:Some("provider-session"),ttl:60,idle:120,
            secrets:store::Secrets {tokens:BrowserTokens {access_token:access.clone(),refresh_token:Some(refresh.clone())},csrf:csrf.clone(),logout_hint:store::random()?},
        }).await?;
        let session=store::load_session(&pool,&keys,&cookie,120).await?;
        let row=sqlx::query("SELECT encrypted_tokens,csrf_sha256,session_sha256,idle_expires_at<=expires_at AS bounded FROM access.browser_sessions WHERE id=$1").bind(session.id).fetch_one(&pool).await?;
        let ciphertext:Vec<u8>=row.get("encrypted_tokens");
        for secret in [&access,&refresh,&csrf,&cookie] { assert!(!ciphertext.windows(secret.len()).any(|bytes|bytes==secret.as_bytes())); }
        assert!(row.get::<bool,_>("bounded"));
        assert_eq!(row.get::<String,_>("csrf_sha256"),store::digest(&csrf));
        assert_eq!(row.get::<String,_>("session_sha256"),store::digest(&cookie));
        assert_eq!(session.secrets.tokens.refresh_token.as_deref(),Some(refresh.as_str()));
        assert!(store::claim_refresh(&pool,&session).await?);
        assert!(!store::claim_refresh(&pool,&session).await?);
        store::save_tokens(&pool,&keys,&session).await?;
        assert!(!store::claim_refresh(&pool,&session).await?,"stale ciphertext cannot redeem a rotated refresh credential");
        store::revoke(&pool,session.id).await?;
        assert!(store::load_session(&pool,&keys,&cookie,120).await.is_err());
        let expired=store::create_session(&pool,&keys,store::NewSession {issuer:"https://issuer.example",subject:"opaque-subject",client:"browser",sid:None,ttl:60,idle:60,secrets:session.secrets}).await?;
        sqlx::query("UPDATE access.browser_sessions SET idle_expires_at=now()-interval '1 second' WHERE session_sha256=$1").bind(store::digest(&expired)).execute(&pool).await?;
        assert!(store::load_session(&pool,&keys,&expired,60).await.is_err());
        Ok(())
    }).await
}
#[tokio::test]
async fn an_ended_session_still_names_its_subject_and_survives_cleanup_while_disabled() -> TestResult
{
    postgres::run(|pool| async move {
        let keys = keys()?;
        let subject = format!("subject-{}", Uuid::now_v7().simple());
        let cookie = store::create_session(
            &pool,
            &keys,
            store::NewSession {
                issuer: "https://issuer.example",
                subject: &subject,
                client: "browser",
                sid: None,
                ttl: 60,
                idle: 60,
                secrets: store::Secrets {
                    tokens: BrowserTokens {
                        access_token: store::random()?,
                        refresh_token: None,
                    },
                    csrf: store::random()?,
                    logout_hint: store::random()?,
                },
            },
        )
        .await?;
        let session = store::load_session(&pool, &keys, &cookie, 60).await?;
        // A secret that never had a row names nobody.
        assert_eq!(store::ended_session(&pool, &store::random()?).await?, None);
        store::revoke(&pool, session.id).await?;
        assert!(store::load_session(&pool, &keys, &cookie, 60).await.is_err());
        // Revoking ends the credential, not the association behind it.
        assert_eq!(
            store::ended_session(&pool, &cookie).await?,
            Some(("https://issuer.example".to_owned(), subject.clone()))
        );
        // Supervisor's disable sets `disabled_at` in the same statement as the status;
        // `accounts_check1` requires the two to agree.
        sqlx::query("INSERT INTO platform.accounts(id,issuer,subject,username,status,disabled_at,created_by) VALUES($1,$2,$3,$4,'disabled',now(),'gateway-test')")
            .bind(Uuid::now_v7())
            .bind("https://issuer.example")
            .bind(&subject)
            .bind(format!("gw-{}", Uuid::now_v7().simple()))
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE access.browser_sessions SET revoked_at=now()-interval '8 days' WHERE id=$1")
            .bind(session.id)
            .execute(&pool)
            .await?;
        store::cleanup(&pool).await?;
        assert_eq!(
            store::ended_session(&pool, &cookie).await?,
            Some(("https://issuer.example".to_owned(), subject.clone())),
            "a disabled account keeps its ended session"
        );
        // Enabling clears `disabled_at` in the same statement, as Supervisor's enable does.
        sqlx::query("UPDATE platform.accounts SET status='active',disabled_at=NULL WHERE issuer=$1 AND subject=$2")
            .bind("https://issuer.example")
            .bind(&subject)
            .execute(&pool)
            .await?;
        store::cleanup(&pool).await?;
        assert_eq!(store::ended_session(&pool, &cookie).await?, None);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn terminal_ticket_is_terminal_bound_expiring_and_one_use_under_concurrency() -> TestResult {
    postgres::run(|pool| async move {
        let keys=keys()?; let terminal=Uuid::now_v7(); let caller=store::random()?;
        let credentials=store::TicketCredentials::new(caller.clone(),&http::HeaderMap::new())?;
        let secret=store::issue_ticket(&pool,&keys,terminal,None,"issuer","subject","client",&credentials).await?;
        assert!(store::consume_ticket(&pool,&keys,Uuid::now_v7(),&secret).await.is_err());
        let (a,b)=tokio::join!(store::consume_ticket(&pool,&keys,terminal,&secret),store::consume_ticket(&pool,&keys,terminal,&secret));
        assert_eq!(usize::from(a.is_ok())+usize::from(b.is_ok()),1);
        let winner=a.or(b)?; assert_eq!(winner.credentials.token,caller);
        assert!(store::consume_ticket(&pool,&keys,terminal,&secret).await.is_err());
        let expired=store::issue_ticket(&pool,&keys,terminal,None,"issuer","subject","client",&credentials).await?;
        sqlx::query("UPDATE access.endpoint_handoffs SET expires_at=now()-interval '1 second' WHERE secret_sha256=$1").bind(store::digest(&expired)).execute(&pool).await?;
        assert!(store::consume_ticket(&pool,&keys,terminal,&expired).await.is_err());
        Ok(())
    }).await
}
#[test]
fn cookies_are_host_only_secure_http_only_and_duplicate_credentials_are_rejected() -> TestResult {
    let value =
        access_gateway::browser::cookie(access_gateway::browser::SESSION_COOKIE, "secret", 300)?;
    let text = value.to_str()?;
    for flag in ["Secure", "HttpOnly", "SameSite=Lax", "Path=/"] {
        assert!(text.contains(flag));
    }
    assert!(!text.to_ascii_lowercase().contains("domain="));
    let mut headers = http::HeaderMap::new();
    headers.append("cookie", "__Host-labweaver_session=first".parse()?);
    headers.append(
        "cookie",
        "unrelated=1; __Host-labweaver_session=second".parse()?,
    );
    assert!(
        access_gateway::browser::cookie_value(&headers, access_gateway::browser::SESSION_COOKIE)
            .is_err()
    );
    Ok(())
}

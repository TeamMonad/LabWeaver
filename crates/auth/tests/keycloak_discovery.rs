//! Read-only stage discovery/JWKS verification. Never administers a shared realm.
use auth::{ServiceAuthConfig, TransportSecurityMode, caller::CallerTokenVerifier};
use http::{HeaderMap, HeaderValue};
use serde_json::Value;
use std::{collections::BTreeSet, env, fs};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn configured_stage_discovery_and_real_access_token_are_valid() -> TestResult {
    let issuer = env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
    let ca = fs::read(env::var("LABWEAVER_TEST_CA_FILE")?)?;
    let clients: BTreeSet<String> = env::var("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")?
        .split(',')
        .map(str::to_owned)
        .collect();
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let metadata: Value = http
        .get(format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(metadata["issuer"].as_str(), Some(issuer.as_str()));
    let jwks_url = url::Url::parse(
        metadata["jwks_uri"]
            .as_str()
            .ok_or("discovery missing JWKS URI")?,
    )?;
    if jwks_url.scheme() != "https"
        || !jwks_url.username().is_empty()
        || jwks_url.password().is_some()
    {
        return Err("stage JWKS must use credential-free HTTPS".into());
    }
    let jwks: Value = http
        .get(jwks_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(jwks["keys"].as_array().is_some_and(|keys| !keys.is_empty()));
    let verifier = CallerTokenVerifier::discover(
        &ServiceAuthConfig::new(
            &issuer,
            "labweaver-api".into(),
            clients.clone(),
            BTreeSet::new(),
            BTreeSet::from(["RS256".into()]),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        http,
    )
    .await?;
    let token = fs::read_to_string(env::var("LABWEAVER_TEST_USER_A_TOKEN_FILE")?)?;
    let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.trim()))?;
    authorization.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(http::header::AUTHORIZATION, authorization);
    let caller = verifier.authenticate(&headers).await?;
    assert_eq!(caller.issuer, issuer);
    assert!(!caller.claims.sub.is_empty());
    assert!(clients.contains(caller.client_id()));
    Ok(())
}

#[cfg(test)]
mod rotation {
    // Only the external JWKS HTTP boundary is replaced. Keys and JWT signatures
    // are real, generated locally; this never touches the stage's Keycloak keys.
    use super::{
        CallerTokenVerifier, HeaderMap, HeaderValue, ServiceAuthConfig, TestResult,
        TransportSecurityMode,
    };
    use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use serde_json::{Value, json};
    use std::{collections::BTreeSet, sync::Arc, time::Duration};
    use tokio::sync::RwLock;

    #[derive(Clone)]
    struct Authority {
        issuer: String,
        jwks: Arc<RwLock<Option<Value>>>,
    }
    struct Key {
        kid: String,
        private: Vec<u8>,
        jwk: Value,
    }
    fn key(kid: &str) -> Result<Key, Box<dyn std::error::Error>> {
        let key = rcgen::KeyPair::generate()?;
        let public = key.public_key_raw();
        if public.len() != 65 || public[0] != 4 {
            return Err("expected uncompressed P-256 point".into());
        }
        Ok(Key {
            kid: kid.into(),
            private: key.serialize_der(),
            jwk: json!({"kid":kid,"kty":"EC","crv":"P-256","alg":"ES256","use":"sig","x":URL_SAFE_NO_PAD.encode(&public[1..33]),"y":URL_SAFE_NO_PAD.encode(&public[33..65])}),
        })
    }
    fn headers(
        key: &Key,
        issuer: &str,
        kid: &str,
    ) -> Result<HeaderMap, Box<dyn std::error::Error>> {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(kid.into());
        let token = encode(
            &header,
            &json!({"iss":issuer,"aud":"labweaver-api","sub":"external-jwks-test","azp":"unit-client","exp":time::OffsetDateTime::now_utc().unix_timestamp()+300}),
            &EncodingKey::from_ec_der(&key.private),
        )?;
        let mut headers = HeaderMap::new();
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        headers.insert(http::header::AUTHORIZATION, authorization);
        Ok(headers)
    }
    async fn metadata(State(state): State<Authority>) -> Json<Value> {
        Json(
            json!({"issuer":state.issuer,"jwks_uri":format!("{}/jwks",state.issuer),"authorization_endpoint":format!("{}/authorize",state.issuer),"token_endpoint":format!("{}/token",state.issuer),"response_types_supported":["code"],"subject_types_supported":["public"],"id_token_signing_alg_values_supported":["ES256"]}),
        )
    }
    async fn jwks(State(state): State<Authority>) -> Result<Json<Value>, StatusCode> {
        state
            .jwks
            .read()
            .await
            .clone()
            .map(Json)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)
    }

    #[tokio::test]
    async fn generated_jwks_rotation_accepts_new_key_and_rejects_retired_or_forged_key()
    -> TestResult {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let issuer = format!("http://{}/realms/unit", listener.local_addr()?);
        let first = key("initial")?;
        let rotated = key("rotated")?;
        let unknown = key("unknown")?;
        let state = Authority {
            issuer: issuer.clone(),
            jwks: Arc::new(RwLock::new(Some(json!({"keys":[first.jwk]})))),
        };
        let app = Router::new()
            .route(
                "/realms/unit/.well-known/openid-configuration",
                get(metadata),
            )
            .route("/realms/unit/jwks", get(jwks))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let verifier = CallerTokenVerifier::discover(
            &ServiceAuthConfig::new(
                &issuer,
                "labweaver-api".into(),
                BTreeSet::from(["unit-client".into()]),
                BTreeSet::new(),
                BTreeSet::from(["ES256".into()]),
                3600,
                1,
                TransportSecurityMode::InsecureTestOnly,
            )?,
            auth::no_redirect_http_client(None, TransportSecurityMode::InsecureTestOnly)?,
        )
        .await?;
        let original = headers(&first, &issuer, &first.kid)?;
        verifier.authenticate(&original).await?;
        *state.jwks.write().await = Some(json!({"keys":[rotated.jwk]}));
        tokio::time::sleep(Duration::from_millis(1100)).await;
        verifier
            .authenticate(&headers(&rotated, &issuer, &rotated.kid)?)
            .await?;
        assert!(verifier.authenticate(&original).await.is_err());
        assert!(
            verifier
                .authenticate(&headers(&unknown, &issuer, &rotated.kid)?)
                .await
                .is_err()
        );
        *state.jwks.write().await = None;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(
            verifier
                .authenticate(&headers(&unknown, &issuer, &unknown.kid)?)
                .await
                .is_err()
        );
        server.abort();
        Ok(())
    }
}

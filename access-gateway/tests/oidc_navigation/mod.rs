//! Stage Keycloak navigation, ported from the real OIDC lifecycle case at 274bdeac.
use super::*;
use axum::body::to_bytes;
use scraper::{Html, Selector};
use serde_json::Value;

pub(super) async fn provider_callback(
    client: &reqwest::Client,
    authorization: &str,
    callback_uri: &url::Url,
) -> TestResult<url::Url> {
    let authorization = url::Url::parse(authorization)?;
    let response = client.get(authorization.clone()).send().await?;
    let mut response = if response.status().is_redirection() {
        response
    } else {
        let page = response.error_for_status()?.text().await?;
        let action = {
            let document = Html::parse_document(&page);
            let selector =
                Selector::parse("form#kc-form-login").map_err(|_| "invalid login selector")?;
            let value = document
                .select(&selector)
                .next()
                .and_then(|form| form.value().attr("action"))
                .ok_or("Keycloak login form missing")?;
            url::Url::parse(value)?
        };
        if action.origin() != authorization.origin() {
            return Err("Keycloak form changed origin".into());
        }
        let username = test_support::var("LABWEAVER_TEST_USER_A_USERNAME")?;
        let password = secret("LABWEAVER_TEST_USER_A_PASSWORD_FILE")?;
        client
            .post(action)
            .form(&[
                ("username", username.as_str()),
                ("password", password.as_str()),
                ("credentialId", ""),
            ])
            .send()
            .await?
    };
    for _ in 0..8 {
        if !response.status().is_redirection() {
            return Err("Keycloak did not issue a callback redirect".into());
        }
        let location = url::Url::parse(
            response
                .headers()
                .get(header::LOCATION)
                .ok_or("Keycloak redirect missing")?
                .to_str()?,
        )?;
        if location.origin() == callback_uri.origin() && location.path() == callback_uri.path() {
            return Ok(location);
        }
        if location.origin() != authorization.origin() {
            return Err("Keycloak redirect changed origin".into());
        }
        response = client.get(location).send().await?;
    }
    Err("Keycloak exceeded bounded redirect limit".into())
}
pub(super) fn cookie_pair(value: &http::HeaderValue) -> TestResult<String> {
    Ok(value
        .to_str()?
        .split(';')
        .next()
        .ok_or("cookie pair missing")?
        .to_owned())
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one real OIDC journey protects binding, concurrent tabs, session rotation and logout"
)]
async fn real_oidc_preserves_browser_binding_tabs_pkce_replay_and_logout() -> TestResult {
    postgres::run(|pool| async move {
        let app = fixture(pool).await?;
        let routes = router(app.clone());
        let ca = std::fs::read(&app.config.ca_secret_ref)?;
        let mut builder = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(20));
        for cert in reqwest::Certificate::from_pem_bundle(&ca)? {
            builder = builder.add_root_certificate(cert);
        }
        let provider = builder.build()?;
        let callback_uri = app.config.portal_origin.join("auth/callback")?;
        let mut tabs = Vec::new();
        for target in ["/sandboxes?tab=first", "/sandboxes?tab=second"] {
            let path = format!(
                "/auth/login?{}",
                url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("return_to", target)
                    .finish()
            );
            let login = routes
                .clone()
                .oneshot(request(&app, Method::GET, &path).body(Body::empty())?)
                .await?;
            assert_eq!(login.status(), StatusCode::TEMPORARY_REDIRECT);
            let authorization = login
                .headers()
                .get(header::LOCATION)
                .ok_or("authorization URL missing")?
                .to_str()?;
            let authorization_url = url::Url::parse(authorization)?;
            assert!(
                authorization_url
                    .query_pairs()
                    .any(|(key, value)| key == "code_challenge_method" && value == "S256")
            );
            let cookie = cookie_pair(
                login
                    .headers()
                    .get(header::SET_COOKIE)
                    .ok_or("browser proof cookie missing")?,
            )?;
            let callback = provider_callback(&provider, authorization, &callback_uri).await?;
            tabs.push((
                format!(
                    "{}?{}",
                    callback.path(),
                    callback.query().ok_or("callback query missing")?
                ),
                cookie,
                target,
            ));
        }
        let wrong = routes
            .clone()
            .oneshot(request(&app, Method::GET, &tabs[0].0).body(Body::empty())?)
            .await?;
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM access.browser_sessions")
                .fetch_one(&app.pool)
                .await?,
            0
        );
        let mut previous = None;
        let mut current = String::new();
        for (path, cookie, target) in tabs {
            let cookies = if current.is_empty() {
                cookie.clone()
            } else {
                format!("{cookie}; {current}")
            };
            let response = routes
                .clone()
                .oneshot(
                    request(&app, Method::GET, &path)
                        .header(header::COOKIE, cookies)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
            assert_eq!(
                response
                    .headers()
                    .get(header::LOCATION)
                    .ok_or("return redirect missing")?
                    .to_str()?,
                app.config.portal_origin.join(target)?.as_str()
            );
            let session = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .find(|v| {
                    v.to_str()
                        .is_ok_and(|s| s.starts_with(&format!("{}=", browser::SESSION_COOKIE)))
                })
                .ok_or("session cookie missing")?;
            if !current.is_empty() {
                previous = Some(current);
            }
            current = cookie_pair(session)?;
            let replay = routes
                .clone()
                .oneshot(
                    request(&app, Method::GET, &path)
                        .header(header::COOKIE, cookie)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
        }
        let old = routes
            .clone()
            .oneshot(
                request(&app, Method::GET, "/api/v1/auth/session")
                    .header(header::COOKIE, previous.ok_or("previous session missing")?)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
        let csrf = routes
            .clone()
            .oneshot(
                request(&app, Method::GET, "/api/v1/auth/csrf")
                    .header(header::COOKIE, &current)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(csrf.status(), StatusCode::OK);
        let csrf: Value = serde_json::from_slice(&to_bytes(csrf.into_body(), 65_536).await?)?;
        let logout = routes
            .clone()
            .oneshot(
                request(&app, Method::POST, "/auth/logout")
                    .header(header::COOKIE, &current)
                    .header(
                        "x-csrf-token",
                        csrf["csrfToken"].as_str().ok_or("csrf missing")?,
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(logout.status(), StatusCode::OK);
        let logout: Value = serde_json::from_slice(&to_bytes(logout.into_body(), 65_536).await?)?;
        let provider_logout = provider
            .get(
                logout["logoutUrl"]
                    .as_str()
                    .ok_or("provider logout URL missing")?,
            )
            .send()
            .await?;
        assert!(provider_logout.status().is_redirection());
        let revoked = routes
            .oneshot(
                request(&app, Method::GET, "/api/v1/auth/session")
                    .header(header::COOKIE, current)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
        Ok(())
    })
    .await
}

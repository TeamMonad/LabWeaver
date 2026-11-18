//! Instant queries against the configured in-cluster Prometheus. It is plain HTTP
//! inside the cluster, so it never uses the TLS-only OIDC client.
use serde_json::Value;
use std::{sync::LazyLock, time::Duration};

/// Plain-HTTP client used only for the configured in-cluster Prometheus.
static CLIENT: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .ok()
});

/// Runs one instant query and returns the decoded response body. Transport and
/// HTTP failures are logged (without the query or any credential) and yield `None`.
pub async fn query(base: &url::Url, query: &str) -> Option<Value> {
    let Some(client) = CLIENT.as_ref() else {
        tracing::warn!(event = "resource.prometheus.client_unavailable");
        return None;
    };
    let Ok(target) = base.join("api/v1/query") else {
        tracing::warn!(event = "resource.prometheus.invalid_base");
        return None;
    };
    let response = match client.get(target).query(&[("query", query)]).send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(
                event = "resource.prometheus.request_failed",
                timeout = error.is_timeout(),
                connect = error.is_connect(),
                error = %error.without_url()
            );
            return None;
        }
    };
    if !response.status().is_success() {
        tracing::warn!(
            event = "resource.prometheus.request_failed",
            status = response.status().as_u16()
        );
        return None;
    }
    match response.json::<Value>().await {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(event = "resource.prometheus.invalid_response", error = %error.without_url());
            None
        }
    }
}

/// The single fresh (≤ 120 s old) finite sample of an instant-vector response.
#[must_use]
pub fn scalar(response: &Value, now_seconds: f64) -> Option<f64> {
    if response["status"] != "success" {
        return None;
    }
    let result = response["data"]["result"].as_array()?;
    if result.len() != 1 {
        return None;
    }
    let sample = &result[0]["value"];
    let value = sample[1].as_str()?.parse::<f64>().ok()?;
    let at = sample[0].as_f64()?;
    (value.is_finite() && now_seconds - at <= 120.0).then_some(value)
}

/// `query` + `scalar` at the current time: the path the metrics endpoint uses.
pub async fn fresh_scalar(base: &url::Url, promql: &str) -> Option<f64> {
    let response = query(base, promql).await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    scalar(&response, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A fake Prometheus over plain HTTP on loopback answers the instant query.
    #[tokio::test]
    async fn plain_http_prometheus_returns_fresh_samples() -> Result<(), Box<dyn std::error::Error>>
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = url::Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let app = axum::Router::new().route(
            "/api/v1/query",
            axum::routing::get(
                |axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| async move {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs_f64();
                    let value = if q.get("query").map(String::as_str) == Some("cpu") {
                        "0.25"
                    } else {
                        "1048576"
                    };
                    axum::Json(json!({"status":"success","data":{"resultType":"vector",
                        "result":[{"metric":{},"value":[now,value]}]}}))
                },
            ),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let (cpu, memory) = tokio::join!(fresh_scalar(&base, "cpu"), fresh_scalar(&base, "memory"));
        server.abort();
        assert_eq!(cpu, Some(0.25));
        assert_eq!(memory, Some(1_048_576.0));
        Ok(())
    }

    #[tokio::test]
    async fn unreachable_prometheus_is_none() -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = url::Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        drop(listener);
        assert_eq!(fresh_scalar(&base, "cpu").await, None);
        Ok(())
    }

    #[test]
    fn scalar_requires_one_fresh_finite_sample() {
        let at = |t: f64, v: &str| json!({"status":"success","data":{"result":[{"metric":{},"value":[t,v]}]}});
        assert_eq!(scalar(&at(1000.0, "2.5"), 1100.0), Some(2.5));
        assert_eq!(scalar(&at(1000.0, "2.5"), 1121.0), None);
        assert_eq!(scalar(&at(1000.0, "NaN"), 1000.0), None);
        assert_eq!(
            scalar(&json!({"status":"success","data":{"result":[]}}), 0.0),
            None
        );
        assert_eq!(scalar(&json!({"status":"error"}), 0.0), None);
    }
}

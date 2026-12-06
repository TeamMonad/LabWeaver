use serde_json::Value;
use std::{sync::LazyLock, time::Duration};
static CLIENT: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .ok()
});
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
pub async fn fresh_scalar(base: &url::Url, promql: &str) -> Option<f64> {
    let response = query(base, promql).await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    scalar(&response, now)
}

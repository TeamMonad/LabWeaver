//! `--mode access-audit`: NEW conntrack entries from the tailnet prefix into the
//! stage access block, batched to the Resource internal API. Runs beside the
//! stage router with NET_ADMIN; it never stores or logs packet contents.

use crate::tailnet;
use crate::Error;
use contracts::resource::{TailnetFlow, TailnetFlowBatch};
use http::HeaderMap;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

fn parse_timestamp(text: &str) -> Option<time::OffsetDateTime> {
    let seconds = text.parse::<f64>().ok()?;
    let whole = seconds.trunc() as i64;
    let nanos = (((seconds.fract()) * 1_000_000_000.0).round() as i64).clamp(0, 999_999_999) as u32;
    time::OffsetDateTime::from_unix_timestamp(whole)
        .ok()?
        .replace_nanosecond(nanos)
        .ok()
}
fn field<'a>(tokens: &'a [&'a str], name: &str) -> Option<&'a str> {
    tokens
        .iter()
        .find_map(|token| token.strip_prefix(name))
}
/// Parse one `conntrack -E -e NEW` line, keeping only tailnet-to-access-block
/// flows. The first direction is the original packet; the reply direction is
/// ignored.
pub fn parse_line(line: &str, block: &str) -> Option<TailnetFlow> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let new = tokens.iter().position(|token| *token == "[NEW]")?;
    let proto = *tokens.get(new + 1)?;
    let at = line
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .and_then(|(stamp, _)| parse_timestamp(stamp))
        .and_then(|value| crate::timestamp(value).ok())
        .or_else(|| crate::now().ok())?;
    let src = field(&tokens, "src=")?;
    let dst = field(&tokens, "dst=")?;
    let src_ip: std::net::IpAddr = src.parse().ok()?;
    let dst_ip: std::net::IpAddr = dst.parse().ok()?;
    if !crate::attached_network::contains("100.64.0.0/10", src_ip)
        || !crate::attached_network::contains(block, dst_ip)
    {
        return None;
    }
    let dst_port = field(&tokens, "dport=")
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(0);
    Some(TailnetFlow {
        at,
        src_ip: src.to_owned(),
        dst_ip: dst.to_owned(),
        dst_port,
        proto: proto.to_owned(),
    })
}
async fn flush(
    http: &reqwest::Client,
    tokens: &auth::ServiceTokenClient,
    target: &url::Url,
    batch: &mut Vec<TailnetFlow>,
) -> Result<(), Error> {
    if batch.is_empty() {
        return Ok(());
    }
    let flows = TailnetFlowBatch {
        flows: std::mem::take(batch),
    };
    let mut headers = HeaderMap::new();
    tokens
        .bearer_auth_for(
            &mut headers,
            "labweaver-resource",
            &BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::unavailable("Resource authentication unavailable"))?;
    let response = http
        .post(target.clone())
        .headers(headers)
        .json(&flows)
        .timeout(Duration::from_secs(20))
        .send()
        .await;
    match response {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(response) => {
            tracing::warn!(
                event = "resource.access_audit.rejected",
                status = response.status().as_u16(),
                flows = flows.flows.len()
            );
            Ok(())
        }
        Err(error) => {
            tracing::warn!(
                event = "resource.access_audit.unreachable",
                detail = %error,
                flows = flows.flows.len()
            );
            Ok(())
        }
    }
}
fn spawn_conntrack() -> Result<(Child, tokio::process::ChildStdout), Box<dyn std::error::Error>> {
    let mut child = Command::new("conntrack")
        .args(["-E", "-e", "NEW"])
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().ok_or("conntrack stdout is unavailable")?;
    Ok((child, stdout))
}
pub async fn run(config: crate::settings::Config) -> Result<(), Box<dyn std::error::Error>> {
    let access = config
        .access
        .clone()
        .ok_or("the access network is not configured")?;
    let base = tailnet::internal_base(&access)?;
    let target = base.join("internal/v1/tailnet/flows")?;
    let (http, tokens) = tailnet::sidecar_http(&config, "labweaver-resource").await?;
    loop {
        let (mut child, stdout) = match spawn_conntrack() {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(
                    event = "resource.access_audit.conntrack_unavailable",
                    detail = %error
                );
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        let mut lines = BufReader::new(stdout).lines();
        let mut batch = Vec::new();
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        if let Some(flow) = parse_line(&line, &access.network) {
                            batch.push(flow);
                        }
                        if batch.len() >= 500 {
                            flush(&http, &tokens, &target, &mut batch).await?;
                        }
                    }
                    Ok(None) | Err(_) => break,
                },
                _ = interval.tick() => flush(&http, &tokens, &target, &mut batch).await?,
            }
        }
        flush(&http, &tokens, &target, &mut batch).await?;
        let _ = child.wait().await;
        tracing::warn!(event = "resource.access_audit.conntrack_exited");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

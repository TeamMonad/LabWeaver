//! `--mode access-audit`: NEW conntrack entries from the tailnet prefix into the
//! stage access block, batched to the Resource internal API. Runs beside the
//! stage router with NET_ADMIN; it never stores or logs packet contents.

use crate::{Error, tailnet::sidecar::Client};
use contracts::resource::{TailnetFlow, TailnetFlowBatch};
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
/// Parse one `conntrack -E -e NEW` line, keeping only tailnet-to-access-block
/// flows. The first direction is the original packet; the reply direction is
/// ignored.
pub fn parse_line(line: &str, block: &str) -> Option<TailnetFlow> {
    let mut tokens = line.split_whitespace();
    tokens.find(|token| *token == "[NEW]")?;
    let proto = tokens.next()?;
    let src = tokens.find_map(|field| field.strip_prefix("src="))?;
    let mut original = tokens.take_while(|field| !field.starts_with("src="));
    let dst = original.find_map(|field| field.strip_prefix("dst="))?;
    let src_ip: std::net::IpAddr = src.parse().ok()?;
    let dst_ip: std::net::IpAddr = dst.parse().ok()?;
    if !crate::attached_network::contains("100.64.0.0/10", src_ip)
        || !crate::attached_network::contains(block, dst_ip)
    {
        return None;
    }
    let at = line
        .trim_start()
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .and_then(|(stamp, _)| parse_timestamp(stamp))
        .and_then(|value| crate::timestamp(value).ok())
        .or_else(|| crate::now().ok())?;
    let dst_port = original
        .find_map(|field| field.strip_prefix("dport="))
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
async fn flush(client: &Client, batch: &mut TailnetFlowBatch) -> Result<(), Error> {
    if batch.flows.is_empty() {
        return Ok(());
    }
    // A timeout may mean the batch already committed. Do not replay a POST
    // without a receipt, or include the request or packet contents in logs.
    match client.request().await?.json(batch).send().await {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => tracing::warn!(
            event = "resource.access_audit.rejected",
            status = response.status().as_u16(),
            flows = batch.flows.len()
        ),
        Err(_) => tracing::warn!(
            event = "resource.access_audit.unreachable",
            flows = batch.flows.len()
        ),
    }
    batch.flows.clear();
    Ok(())
}
fn spawn_conntrack() -> Result<(Child, tokio::process::ChildStdout), Box<dyn std::error::Error>> {
    let mut child = Command::new("conntrack")
        .args(["-E", "-e", "NEW", "-o", "timestamp"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().ok_or("conntrack stdout is unavailable")?;
    Ok((child, stdout))
}
pub(crate) async fn run(client: Client, network: String) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        let (mut child, stdout) = match spawn_conntrack() {
            Ok(value) => value,
            Err(_) => {
                tracing::warn!(event = "resource.access_audit.conntrack_unavailable");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        let mut lines = BufReader::new(stdout).lines();
        let mut batch = TailnetFlowBatch { flows: Vec::with_capacity(500) };
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        if let Some(flow) = parse_line(&line, &network) {
                            batch.flows.push(flow);
                        }
                        if batch.flows.len() >= 500 {
                            flush(&client, &mut batch).await?;
                        }
                    }
                    Ok(None) | Err(_) => break,
                },
                _ = interval.tick() => flush(&client, &mut batch).await?,
            }
        }
        flush(&client, &mut batch).await?;
        let _ = child.wait().await;
        tracing::warn!(event = "resource.access_audit.conntrack_exited");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::parse_line;

    #[test]
    fn only_original_tailnet_to_stage_flows_are_reported() {
        const NETWORK: &str = "10.4.0.0/16";
        let line = " [1700000000.250000] [NEW] tcp 6 120 SYN_SENT src=100.64.0.9 dst=10.4.1.7 \
                    sport=3010 dport=443 [UNREPLIED] src=10.4.1.7 dst=100.64.0.9 sport=443 dport=3010";
        let flow = parse_line(line, NETWORK).unwrap();
        assert_eq!(flow.at.get().unix_timestamp(), 1700000000);
        assert_eq!(flow.at.get().millisecond(), 250);
        assert_eq!(flow.src_ip, "100.64.0.9");
        assert_eq!(flow.dst_ip, "10.4.1.7");
        assert_eq!(flow.proto, "tcp");
        assert_eq!(flow.dst_port, 443);
        assert!(parse_line(line, "10.5.0.0/16").is_none());
        assert!(parse_line(&line.replace("[NEW]", "[UPDATE]"), NETWORK).is_none());
        assert!(parse_line(&line.replace("100.64.", "100.63."), NETWORK).is_none());
        assert!(parse_line(&line.replace("dst=10.4.1.7", ""), NETWORK).is_none());
        let no_port = parse_line(&line.replace("dport=443", ""), NETWORK).unwrap();
        assert_eq!(no_port.dst_port, 0);
    }
}

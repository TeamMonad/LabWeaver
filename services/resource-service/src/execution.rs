//! Typed, bounded `lw-runtime request` kube-exec transport. The runtime owns
//! execution lifetime; cancelling this HTTP/exec exchange never cancels a job.
//! JSON headers and binary bodies are framed separately and copied concurrently
//! with stderr, so a full stdout pipe cannot deadlock a large file upload.

use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kube::api::AttachParams;
use kube::{Api, Client};
use sandbox_runtime::protocol::{FileContent, FileWriteResult, Request, Response};
use serde::de::DeserializeOwned;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};

const MAX_REQUEST_LINE: usize = 65_536;
// A 1MiB text view can expand sixfold when JSON-escaping control characters.
const MAX_RESPONSE_LINE: usize = 8 * 1024 * 1024;
const MAX_STDERR: u64 = 64 * 1024;
/// Workload images do not carry lw-runtime and their PATH does not include the
/// read-only toolbox mount, so the toolbox binary is exec'd by absolute path.
const REQUEST_ARGV: [&str; 2] = [crate::container::RUNTIME_BINARY, "request"];

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ExecutionTarget {
    pub namespace: String,
    pub pod_name: String,
    pub pod_uid: String,
    pub container_id: String,
    pub restart_count: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("target container has disappeared")]
    ContainerGone,
    #[error("target pod/container generation changed")]
    GenerationChanged,
    #[error("target runtime container is not running")]
    ContainerNotRunning,
    #[error("runtime transport timed out")]
    Timeout,
    #[error("runtime framing error: {0}")]
    Framing(&'static str),
    #[error("runtime client exited unsuccessfully")]
    ClientFailed,
    #[error(transparent)]
    Kubernetes(#[from] kube::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Clone)]
pub struct ExecutionTransport {
    client: Client,
    timeout: Duration,
}

impl ExecutionTransport {
    #[must_use]
    pub fn new(client: Client, timeout: Duration) -> Self {
        Self { client, timeout }
    }

    fn pods(&self, target: &ExecutionTarget) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &target.namespace)
    }

    async fn verify_generation(&self, target: &ExecutionTarget) -> Result<(), TransportError> {
        let pod = self
            .pods(target)
            .get_opt(&target.pod_name)
            .await?
            .ok_or(TransportError::ContainerGone)?;
        if pod.metadata.uid.as_deref() != Some(&target.pod_uid) {
            return Err(TransportError::GenerationChanged);
        }
        let status = pod
            .status
            .as_ref()
            .and_then(|status| status.container_statuses.as_ref())
            .and_then(|statuses| statuses.iter().find(|status| status.name == "runtime"))
            .ok_or(TransportError::ContainerGone)?;
        if status.container_id.as_deref() != Some(&target.container_id)
            || status.restart_count != target.restart_count
        {
            return Err(TransportError::GenerationChanged);
        }
        if status
            .state
            .as_ref()
            .and_then(|state| state.running.as_ref())
            .is_none()
        {
            return Err(TransportError::ContainerNotRunning);
        }
        Ok(())
    }

    /// JSON-only operations. A business error is an ordinary typed envelope,
    /// not an exec transport failure. No command/shell supplied by the caller is
    /// ever used as the kube-exec executable.
    pub async fn request<T: DeserializeOwned>(
        &self,
        target: &ExecutionTarget,
        request: &Request,
    ) -> Result<Response<T>, TransportError> {
        if matches!(request, Request::FileWrite { .. })
            || matches!(request,Request::FileRead { view, .. } if view == "content")
        {
            return Err(TransportError::Framing(
                "binary operations require streaming methods",
            ));
        }
        self.exchange(
            target,
            request,
            &mut tokio::io::empty(),
            0,
            &mut tokio::io::sink(),
            |_| 0,
        )
        .await
    }

    pub async fn file_read<O: AsyncWrite + Unpin>(
        &self,
        target: &ExecutionTarget,
        path: String,
        output: &mut O,
    ) -> Result<Response<FileContent>, TransportError> {
        self.exchange(
            target,
            &Request::FileRead {
                path,
                view: "content".into(),
            },
            &mut tokio::io::empty(),
            0,
            output,
            |result: &FileContent| result.content_length,
        )
        .await
    }

    pub async fn file_write<I: AsyncRead + Unpin>(
        &self,
        target: &ExecutionTarget,
        path: String,
        content_length: u64,
        if_match: Option<String>,
        input: &mut I,
    ) -> Result<Response<FileWriteResult>, TransportError> {
        self.exchange(
            target,
            &Request::FileWrite {
                path,
                content_length,
                if_match,
            },
            input,
            content_length,
            &mut tokio::io::sink(),
            |_| 0,
        )
        .await
    }

    /// Relays an authorized runtime extension using the same bounded framing.
    pub async fn request_json<T: DeserializeOwned>(
        &self,
        target: &ExecutionTarget,
        request: &serde_json::Value,
    ) -> Result<Response<T>, TransportError> {
        self.exchange(
            target,
            request,
            &mut tokio::io::empty(),
            0,
            &mut tokio::io::sink(),
            |_| 0,
        )
        .await
    }

    async fn exchange<T: DeserializeOwned, I: AsyncRead + Unpin, O: AsyncWrite + Unpin>(
        &self,
        target: &ExecutionTarget,
        request: &impl serde::Serialize,
        input: &mut I,
        input_length: u64,
        output: &mut O,
        response_length: fn(&T) -> u64,
    ) -> Result<Response<T>, TransportError> {
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        if line.len() > MAX_REQUEST_LINE {
            return Err(TransportError::Framing("request header too large"));
        }
        self.verify_generation(target).await?;
        let params = AttachParams::default()
            .container("runtime")
            .stdin(true)
            .stdout(true)
            .stderr(true);
        let mut process = self
            .pods(target)
            .exec(&target.pod_name, REQUEST_ARGV, &params)
            .await
            .map_err(|error| {
                if matches!(&error, kube::Error::Api(response) if response.code == 404) {
                    TransportError::ContainerGone
                } else {
                    TransportError::Kubernetes(error)
                }
            })?;
        let mut stdin = process
            .stdin()
            .ok_or(TransportError::Framing("stdin missing"))?;
        let stdout = process
            .stdout()
            .ok_or(TransportError::Framing("stdout missing"))?;
        let stderr = process
            .stderr()
            .ok_or(TransportError::Framing("stderr missing"))?;
        let status = process
            .take_status()
            .ok_or(TransportError::Framing("exit status missing"))?;
        let transaction = async {
            let send = async {
                stdin.write_all(&line).await?;
                let copied =
                    tokio::io::copy(&mut (&mut *input).take(input_length), &mut stdin).await?;
                if copied != input_length {
                    return Err(TransportError::Framing("short upload"));
                }
                let mut extra = [0u8; 1];
                if input.read(&mut extra).await? != 0 {
                    return Err(TransportError::Framing("excess upload"));
                }
                stdin.shutdown().await?;
                Ok::<_, TransportError>(())
            };
            let receive = async {
                let mut reader = BufReader::new(stdout);
                let response: Response<T> = read_response(&mut reader).await?;
                validate_envelope(&response)?;
                let length = response.result.as_ref().map_or(0, response_length);
                let copied = tokio::io::copy(&mut (&mut reader).take(length), output).await?;
                if copied != length {
                    return Err(TransportError::Framing("short download"));
                }
                let mut extra = [0u8; 1];
                if reader.read(&mut extra).await? != 0 {
                    return Err(TransportError::Framing("excess response body"));
                }
                Ok::<_, TransportError>(response)
            };
            let drain = async {
                let copied =
                    tokio::io::copy(&mut stderr.take(MAX_STDERR + 1), &mut tokio::io::sink())
                        .await?;
                if copied > MAX_STDERR {
                    return Err(TransportError::Framing("stderr limit exceeded"));
                }
                Ok::<_, TransportError>(())
            };
            let status = async {
                let status = status.await.ok_or(TransportError::ClientFailed)?;
                if status.status.as_deref() != Some("Success") {
                    return Err(TransportError::ClientFailed);
                }
                Ok::<_, TransportError>(())
            };
            let ((), response, (), ()) = tokio::try_join!(send, receive, drain, status)?;
            Ok::<_, TransportError>(response)
        };
        let result = match tokio::time::timeout(self.timeout, transaction).await {
            Ok(result) => result,
            Err(_) => Err(TransportError::Timeout),
        };
        if result.is_err() {
            process.abort();
        }
        if let Err(error) = process.join().await {
            self.verify_generation(target).await?;
            if result.is_ok() {
                return Err(TransportError::Io(std::io::Error::other(error)));
            }
        }
        // Rechecking also fences a restart between GET and exec establishment.
        self.verify_generation(target).await?;
        result
    }
}

fn validate_envelope<T>(response: &Response<T>) -> Result<(), TransportError> {
    if (response.ok && response.result.is_some() && response.error.is_none())
        || (!response.ok && response.result.is_none() && response.error.is_some())
    {
        Ok(())
    } else {
        Err(TransportError::Framing("invalid response envelope"))
    }
}

async fn read_response<T: DeserializeOwned>(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> Result<T, TransportError> {
    let mut line = Vec::new();
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Err(TransportError::Framing("response header missing LF"));
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let count = newline.map_or(chunk.len(), |position| position + 1);
        if line.len() + count > MAX_RESPONSE_LINE {
            return Err(TransportError::Framing("response header too large"));
        }
        line.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if newline.is_some() {
            return Ok(serde_json::from_slice(&line)?);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn header_parser_preserves_binary_body_and_rejects_partial_line()
    -> Result<(), TransportError> {
        let bytes =
            b"{\"ok\":true,\"result\":{\"path\":\"data\",\"contentLength\":3}}\n\x00\xff\x01";
        let mut reader = BufReader::new(bytes.as_slice());
        let response: Response<FileContent> = read_response(&mut reader).await?;
        validate_envelope(&response)?;
        assert_eq!(response.result.map(|result| result.content_length), Some(3));
        let mut binary = Vec::new();
        reader.read_to_end(&mut binary).await?;
        assert_eq!(binary, [0, 255, 1]);
        assert!(
            read_response::<Response<FileContent>>(&mut BufReader::new(b"{}".as_slice()))
                .await
                .is_err()
        );
        Ok(())
    }
}

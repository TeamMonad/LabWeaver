#![allow(dead_code)]
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use test_support::{TestResult, https};
use uuid::Uuid;
const TOKEN_TTL: Duration = Duration::from_mins(2);
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Principal {
    UserA,
    Admin,
}
struct Cached {
    token: String,
    minted: Instant,
}
pub struct Cluster {
    http: reqwest::Client,
    resource: url::Url,
    supervisor: url::Url,
    token_endpoint: String,
    auth: Value,
    user_a: Mutex<Cached>,
    admin: Mutex<Cached>,
    created: Mutex<Vec<(Uuid, String)>>,
    pub project: Uuid,
    project_revision: u64,
    pub primary: Uuid,
}
pub async fn run<F, Fut>(suite: &str, body: F) -> TestResult
where
    F: FnOnce(Arc<Cluster>) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let cluster = Arc::new(Cluster::new(suite).await?);
    let result = AssertUnwindSafe(body(Arc::clone(&cluster)))
        .catch_unwind()
        .await;
    let cleanup = cluster.cleanup().await;
    match result {
        Ok(result) => {
            result?;
            cleanup
        }
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
impl Cluster {
    async fn new(suite: &str) -> TestResult<Self> {
        let http = test_support::http()?;
        let issuer = test_support::issuer()?;
        let auth = test_support::verification_auth(&issuer)?;
        let cached = |variable: &str| -> TestResult<Mutex<Cached>> {
            Ok(Mutex::new(Cached {
                token: test_support::secret(variable)?,
                minted: Instant::now(),
            }))
        };
        let mut cluster = Self {
            http,
            resource: https("LABWEAVER_TEST_RESOURCE_BASE_URL")?,
            supervisor: https("LABWEAVER_TEST_SUPERVISOR_BASE")?,
            token_endpoint: format!("{issuer}/protocol/openid-connect/token"),
            auth,
            user_a: cached("LABWEAVER_TEST_USER_A_TOKEN_FILE")?,
            admin: cached("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?,
            created: Mutex::new(Vec::new()),
            project: Uuid::nil(),
            project_revision: 0,
            primary: Uuid::nil(),
        };
        let (status, clusters) = cluster
            .request(Principal::UserA, "GET", "/api/v1/clusters", &[], None)
            .await?;
        if status != 200 {
            return Err(format!("GET /api/v1/clusters: {status} {clusters}").into());
        }
        let items = clusters["items"].as_array().or_else(|| clusters.as_array());
        cluster.primary = items
            .and_then(|items| items.iter().find(|c| c["name"] == "primary"))
            .and_then(|c| c["id"].as_str())
            .ok_or_else(|| format!("No primary cluster registered: {clusters}"))?
            .parse()?;
        let name = format!(
            "cluster-{suite}-{}",
            &Uuid::now_v7().simple().to_string()[24..]
        );
        let (status, project) = cluster
            .request(
                Principal::UserA,
                "POST",
                "/api/v1/projects",
                &[],
                Some(&json!({"name":name,"description":null})),
            )
            .await?;
        if !(200..300).contains(&status) {
            return Err(format!("Project creation failed: {status} {project}").into());
        }
        cluster.project = project["id"]
            .as_str()
            .ok_or_else(|| format!("Project ID missing: {project}"))?
            .parse()?;
        cluster.project_revision = project["revision"]
            .as_u64()
            .ok_or_else(|| format!("Project revision missing: {project}"))?;
        Ok(cluster)
    }
    async fn mint(&self, principal: Principal) -> TestResult<String> {
        let user = match principal {
            Principal::UserA => &self.auth["users"][0],
            Principal::Admin => &self.auth["admin"],
        };
        test_support::password_grant(&self.http, &self.token_endpoint, &self.auth, user).await
    }
    async fn token(&self, principal: Principal) -> TestResult<String> {
        let slot = match principal {
            Principal::UserA => &self.user_a,
            Principal::Admin => &self.admin,
        };
        {
            let cached = slot.lock().map_err(|_| "Token cache poisoned")?;
            if cached.minted.elapsed() < TOKEN_TTL {
                return Ok(cached.token.clone());
            }
        }
        let token = self.mint(principal).await?;
        let mut cached = slot.lock().map_err(|_| "Token cache poisoned")?;
        cached.token.clone_from(&token);
        cached.minted = Instant::now();
        Ok(token)
    }
    pub async fn request(
        &self,
        principal: Principal,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: Option<&Value>,
    ) -> TestResult<(u16, Value)> {
        let base = if path.starts_with("/api/v1/projects") {
            &self.supervisor
        } else {
            &self.resource
        };
        let method = reqwest::Method::from_bytes(method.as_bytes())?;
        let mut request = self
            .http
            .request(method.clone(), base.join(path)?)
            .bearer_auth(self.token(principal).await?);
        if method != reqwest::Method::GET {
            request = request.header("Idempotency-Key", Uuid::now_v7().to_string());
        }
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        if let Some(body) = body {
            request = request
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(body)?);
        }
        let response = request.send().await?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        Ok((status, value))
    }
    pub async fn raw(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        chunked: bool,
    ) -> TestResult<(u16, Vec<u8>)> {
        let method = reqwest::Method::from_bytes(method.as_bytes())?;
        let mut request = self
            .http
            .request(method.clone(), self.resource.join(path)?)
            .bearer_auth(self.token(Principal::UserA).await?);
        if method != reqwest::Method::GET {
            request = request
                .header("Idempotency-Key", Uuid::now_v7().to_string())
                .header("Content-Type", "application/octet-stream");
            request = if chunked {
                let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
                    body.chunks(7).map(|c| Ok(c.to_vec())).collect();
                request.body(reqwest::Body::wrap_stream(futures_util::stream::iter(
                    chunks,
                )))
            } else {
                request.body(body)
            };
        }
        let response = request.send().await?;
        Ok((response.status().as_u16(), response.bytes().await?.to_vec()))
    }
    pub async fn json(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> TestResult<(u16, Value)> {
        self.request(Principal::UserA, method, path, &[], body.as_ref())
            .await
    }
    pub async fn mcp(&self, name: &str, arguments: &Value, failed: bool) -> TestResult<Value> {
        let (status, reply) = self
            .request(
                Principal::UserA,
                "POST",
                "/mcp/resources",
                &[
                    ("Accept", "application/json, text/event-stream".into()),
                    ("MCP-Protocol-Version", "2025-06-18".into()),
                ],
                Some(&json!({
                    "jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":name,"arguments":arguments}
                })),
            )
            .await?;
        assert_eq!(status, 200, "MCP {name}");
        let result = &reply["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .ok_or("MCP tool result missing")?;
        let body: Value = serde_json::from_str(text)?;
        assert_eq!(
            result["isError"].as_bool().unwrap_or(false), failed,
            "MCP {name}: diagnosticCode={}", body["diagnosticCode"]
        );
        Ok(body)
    }
    pub async fn try_create(&self, kind: &str, spec: Value) -> TestResult<(u16, Value)> {
        let project = self.project;
        let body = json!({"projectId":project,"clusterId":self.primary,"owner":{"projectId":project,"ownerService":"project","ownerId":project},"kind":kind,"spec":spec});
        self.json("POST", "/api/v1/resources", Some(body)).await
    }
    pub async fn create(&self, kind: &str, spec: Value) -> TestResult<Uuid> {
        let (status, accepted) = self.try_create(kind, spec).await?;
        if status != 202 {
            return Err(format!("Create {kind} returned {status}: {accepted}").into());
        }
        self.track_creation(kind, &accepted).await
    }
    pub async fn track_creation(&self, kind: &str, accepted: &Value) -> TestResult<Uuid> {
        let operation = accepted["operationId"]
            .as_str()
            .ok_or_else(|| format!("Missing operationId: {accepted}"))?;
        let (status, op) = self
            .json(
                "GET",
                &format!("/api/v1/resources/operations/{operation}"),
                None,
            )
            .await?;
        if status != 200 {
            return Err(format!("Operation lookup returned {status}: {op}").into());
        }
        let id: Uuid = op["resourceId"]
            .as_str()
            .ok_or_else(|| format!("Missing resourceId: {op}"))?
            .parse()?;
        self.created
            .lock()
            .map_err(|_| "Created list poisoned")?
            .push((id, kind.to_owned()));
        Ok(id)
    }
    pub async fn wait_status(
        &self,
        id: Uuid,
        wanted: &str,
        timeout: Duration,
    ) -> TestResult<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let (status, resource) = self
                .json("GET", &format!("/api/v1/resources/{id}"), None)
                .await?;
            if status == 404 && wanted == "deleted" {
                return Ok(Value::Null);
            }
            if status != 200 {
                return Err(format!("GET resource {id} returned {status}: {resource}").into());
            }
            let current = resource["status"].as_str().unwrap_or_default();
            if current == wanted {
                return Ok(resource);
            }
            if current == "failed" || Instant::now() >= deadline {
                return Err(format!("Resource {id} did not reach {wanted}: {resource}").into());
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    pub async fn action(&self, id: Uuid, action: &str) -> TestResult<Uuid> {
        let (status, body) = self
            .json(
                "POST",
                &format!("/api/v1/resources/{id}/{action}"),
                Some(Value::Null),
            )
            .await?;
        if status != 202 {
            return Err(format!("{action} {id} returned {status}: {body}").into());
        }
        Ok(body["operationId"]
            .as_str()
            .ok_or_else(|| format!("{action} {id}: missing operationId: {body}"))?
            .parse()?)
    }
    pub async fn wait_operation(&self, operation: Uuid, timeout: Duration) -> TestResult {
        let deadline = Instant::now() + timeout;
        loop {
            let (status, op) = self
                .json(
                    "GET",
                    &format!("/api/v1/resources/operations/{operation}"),
                    None,
                )
                .await?;
            if status != 200 {
                return Err(format!("Operation {operation} returned {status}: {op}").into());
            }
            match op["status"].as_str() {
                Some("succeeded") => return Ok(()),
                Some("failed" | "cancelled") => {
                    return Err(format!("Operation {operation} ended: {op}").into());
                }
                _ if Instant::now() >= deadline => {
                    return Err(format!("Operation {operation} did not finish: {op}").into());
                }
                _ => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        }
    }
    pub async fn try_delete(&self, id: Uuid) -> TestResult<(u16, Value)> {
        self.json(
            "DELETE",
            &format!("/api/v1/resources/{id}"),
            Some(Value::Null),
        )
        .await
    }
    pub async fn delete_and_wait(&self, id: Uuid) -> TestResult {
        let (status, body) = self.try_delete(id).await?;
        match status {
            404 => return Ok(()),
            202 => {}
            _ => return Err(format!("Delete {id} returned {status}: {body}").into()),
        }
        let operation: Uuid = body["operationId"]
            .as_str()
            .ok_or_else(|| format!("Delete {id}: missing operationId: {body}"))?
            .parse()?;
        if let Err(error) = self
            .wait_operation(operation, Duration::from_mins(10))
            .await
        {
            self.wait_status(id, "deleted", Duration::from_secs(1))
                .await
                .map_err(|_| error)?;
        }
        Ok(())
    }
    pub async fn exec(&self, id: Uuid, argv: &[&str]) -> TestResult<(i32, String)> {
        let (status, execution) = self
            .json(
                "POST",
                &format!("/api/v1/resources/{id}/executions?waitSeconds=10"),
                Some(json!({"argv":argv,"shell":null,"cwd":"/workspace","timeoutSeconds":120})),
            )
            .await?;
        if status != 202 {
            return Err(format!("Execution returned {status}: {execution}").into());
        }
        let eid = execution["executionId"]
            .as_str()
            .ok_or_else(|| format!("Missing executionId: {execution}"))?
            .to_owned();
        let deadline = Instant::now() + Duration::from_mins(3);
        let mut execution = execution;
        while matches!(execution["state"].as_str(), Some("queued" | "running")) {
            if Instant::now() >= deadline {
                return Err(format!("Execution {eid} remained active: {execution}").into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            let (status, body) = self
                .json(
                    "GET",
                    &format!("/api/v1/resources/{id}/executions/{eid}"),
                    None,
                )
                .await?;
            if status != 200 {
                return Err(format!("Execution lookup returned {status}: {body}").into());
            }
            execution = body;
        }
        let code = execution["exitCode"]
            .as_i64()
            .and_then(|code| i32::try_from(code).ok())
            .ok_or_else(|| format!("Execution ended without exit code: {execution}"))?;
        Ok((
            code,
            execution["stdout"]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        ))
    }
    pub async fn image(&self, kind: &str, name: Option<&str>) -> TestResult<Uuid> {
        let (status, list) = self
            .json(
                "GET",
                &format!("/api/v1/images?kind={kind}&projectId={}", self.project),
                None,
            )
            .await?;
        if status != 200 {
            return Err(format!("GET /api/v1/images returned {status}: {list}").into());
        }
        list["items"]
            .as_array()
            .and_then(|items| {
                items.iter().find(|i| {
                    i["status"] == "ready"
                        // The routing lab disk needs a signed course enrollment.
                        // Use a catalogued general-purpose Ubuntu guest for this journey.
                        && (kind != "vm_disk"
                            || (i["source"].get("upload").is_some()
                                && i["vmCapabilities"]["defaultUser"] == "ubuntu"))
                        && name.is_none_or(|name| i["name"] == name)
                })
            })
            .and_then(|i| i["imageId"].as_str())
            .ok_or_else(|| {
                format!(
                    "No ready {kind} image{} is visible to the project; import one first: {list}",
                    name.map(|n| format!(" named {n}")).unwrap_or_default()
                )
            })?
            .parse()
            .map_err(Into::into)
    }
    #[must_use]
    pub fn container_spec(
        image: Uuid,
        interfaces: &Value,
        gpu: Option<&Value>,
        node_group: Option<&str>,
    ) -> Value {
        json!({"env":{},"ports":[],"interfaces":interfaces,"maxExpiresAt":null,"profile":{
            "name":"cluster-test","imageId":image,"cpu":"1","memory":"1Gi","diskGiB":5,
            "sudo":false,"dockerMode":"none","gpu":gpu,"nodeGroup":node_group,
            "egressPolicy":"offline","maxTimeoutSeconds":600}})
    }
    pub async fn set_gpu_limit(&self, gpu: u32) -> TestResult {
        // Project creation already materializes the default project_limits row, so
        // the revision is not zero; read it before replacing the row.
        let path = format!("/api/v1/admin/project-limits/{}", self.project);
        let (status, current) = self
            .request(Principal::Admin, "GET", &path, &[], None)
            .await?;
        if status != 200 {
            return Err(format!("Project limits GET returned {status}: {current}").into());
        }
        let revision = current["revision"]
            .as_u64()
            .ok_or_else(|| format!("Project limits GET lost its revision: {current}"))?;
        let body = json!({"cpu":"4","memory":"8Gi","storageGiB":50,"gpu":gpu,"vmCount":1,"privilegedContainers":false});
        let (status, limits) = self
            .request(
                Principal::Admin,
                "PUT",
                &path,
                &[("If-Match", revision.to_string())],
                Some(&body),
            )
            .await?;
        if status != 200 {
            return Err(format!("Project limits PUT returned {status}: {limits}").into());
        }
        Ok(())
    }
    async fn cleanup(&self) -> TestResult {
        let created = self
            .created
            .lock()
            .map_err(|_| "Created list poisoned")?
            .clone();
        let mut first: Option<Box<dyn std::error::Error + Send + Sync>> = None;
        let ordered = created
            .iter()
            .rev()
            .filter(|(_, kind)| kind != "network")
            .chain(created.iter().rev().filter(|(_, kind)| kind == "network"));
        for (id, _) in ordered {
            let (status, resource) = self
                .json("GET", &format!("/api/v1/resources/{id}"), None)
                .await?;
            if status == 404 || resource["status"] == "deleted" {
                continue;
            }
            if let Err(error) = self.delete_and_wait(*id).await {
                first.get_or_insert(error);
            }
        }
        let (status, body) = self
            .request(
                Principal::UserA,
                "DELETE",
                &format!("/api/v1/projects/{}", self.project),
                &[("If-Match", self.project_revision.to_string())],
                None,
            )
            .await?;
        if !(200..300).contains(&status) {
            first.get_or_insert_with(|| {
                format!(
                    "Project {} deletion returned {status}: {body}",
                    self.project
                )
                .into()
            });
        }
        first.map_or(Ok(()), Err)
    }
}
pub const IPV4_OF: &str = "import fcntl,socket,struct,sys\ns=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)\nprint(socket.inet_ntoa(fcntl.ioctl(s.fileno(),0x8915,struct.pack('256s',sys.argv[1][:15].encode()))[20:24]))";
pub const PING3: &str = "import socket,sys,time\ns=socket.socket(socket.AF_INET,socket.SOCK_DGRAM,socket.IPPROTO_ICMP)\ns.settimeout(2)\nok=0\nfor i in range(3):\n    s.sendto(bytes([8,0,0,0,0,0,0,i])+b'labweaver',(sys.argv[1],0))\n    try:\n        d,_=s.recvfrom(1024)\n        ok+=d[0]==0\n    except OSError:\n        pass\n    time.sleep(0.5)\nsys.exit(0 if ok else 1)";

//! HTTPS client for the dedicated `cluster_{vm,gpu,network}` suites.
//!
//! These suites exercise the deployed stage: the per-case database of the
//! in-process `RuntimeFixture` never holds verified catalog images (builtins are
//! seeded only by the stage-global worker, VM disks only by admin imports), so the
//! suites call the real resource-service and Supervisor over TLS with real
//! verification tokens. A fresh project is created through the Supervisor API and
//! deleted afterwards; the cluster is the deployment's registered `primary`.
#![allow(dead_code)]
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Keycloak access tokens default to 5 minutes; re-mint well before that.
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

fn protected(path: &Path) -> TestResult<String> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err("Verification secrets must be protected".into());
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .into())
}

fn https(variable: &str) -> TestResult<url::Url> {
    let url = url::Url::parse(&std::env::var(variable)?)?;
    if url.scheme() != "https" {
        return Err(format!("{variable} must use TLS").into());
    }
    Ok(url)
}

/// Runs `body` against a fresh project and always cleans up what it created.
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
        let ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
        let http = auth::no_redirect_http_client(Some(&ca), auth::TransportSecurityMode::Strict)?;
        let issuer = std::env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
        let auth: Value = serde_json::from_slice(&std::fs::read(std::env::var(
            "LABWEAVER_VERIFICATION_AUTH_FILE",
        )?)?)?;
        if auth["issuer"].as_str() != Some(issuer.as_str()) {
            return Err("Verification realm mismatch".into());
        }
        let cached = |variable: &str| -> TestResult<Mutex<Cached>> {
            Ok(Mutex::new(Cached {
                token: protected(Path::new(&std::env::var(variable)?))?,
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
        let client = &self.auth["passwordClient"];
        let field = |value: &Value, name: &str| -> TestResult<String> {
            Ok(value[name]
                .as_str()
                .ok_or_else(|| format!("Verification auth lacks {name}"))?
                .to_owned())
        };
        let form = [
            ("grant_type", "password".to_owned()),
            ("client_id", field(client, "clientId")?),
            ("client_secret", field(client, "clientSecret")?),
            ("username", field(user, "username")?),
            ("password", field(user, "password")?),
        ];
        let response: Value = self
            .http
            .post(&self.token_endpoint)
            .form(&form)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response["access_token"]
            .as_str()
            .ok_or("Token response lacks access_token")?
            .to_owned())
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

    /// Sends one request; mutations always carry a fresh `Idempotency-Key`.
    /// `/api/v1/projects*` goes to the Supervisor, everything else to Resource.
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

    /// User A request with a raw body; `chunked` streams it without Content-Length
    /// (as the CLI does through the proxies). Returns status and raw response bytes.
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

    /// User A request with an optional JSON body.
    pub async fn json(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> TestResult<(u16, Value)> {
        self.request(Principal::UserA, method, path, &[], body.as_ref())
            .await
    }

    /// Raw create: returns status and body so callers can assert refusals.
    pub async fn try_create(&self, kind: &str, spec: Value) -> TestResult<(u16, Value)> {
        let project = self.project;
        let body = json!({"projectId":project,"clusterId":self.primary,"owner":{"projectId":project,"ownerService":"project","ownerId":project},"kind":kind,"spec":spec});
        self.json("POST", "/api/v1/resources", Some(body)).await
    }

    /// Creates a resource (202 required) and returns its resourceId.
    pub async fn create(&self, kind: &str, spec: Value) -> TestResult<Uuid> {
        let (status, accepted) = self.try_create(kind, spec).await?;
        if status != 202 {
            return Err(format!("Create {kind} returned {status}: {accepted}").into());
        }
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

    /// Polls `GET /api/v1/resources/{id}` until `wanted`; `failed` aborts early.
    /// For `deleted`, a 404 also counts as reached.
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

    /// `POST /api/v1/resources/{id}/{action}` (start/stop), 202 required; returns the
    /// operation. The projected status can show `stopped` before the operation commits
    /// the lifecycle, so fences that depend on it must wait for the operation.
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

    /// Polls a Resource operation until `succeeded`; `failed`/`cancelled` abort.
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

    /// Raw delete: returns status and body (a 202 body carries `operationId`) so
    /// callers can assert refusals.
    pub async fn try_delete(&self, id: Uuid) -> TestResult<(u16, Value)> {
        self.json(
            "DELETE",
            &format!("/api/v1/resources/{id}"),
            Some(Value::Null),
        )
        .await
    }

    /// Deletes and waits for the delete *operation* to succeed: only its commit sets
    /// the lifecycle the project and network delete fences read. 404 means already
    /// gone. A repeated delete queues behind the first one; if that later operation
    /// does not succeed, it is accepted only when the resource really is gone.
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

    /// Runs `argv` in a container and returns `(exitCode, stdout)`.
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

    /// A ready image of `kind` visible to the project, optionally by name.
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
                // LXC-imported VM disks are refused at VM create (no sshd, UEFI-only).
                items.iter().find(|i| {
                    i["status"] == "ready"
                        && (kind != "vm_disk" || i["source"].get("lxc").is_none())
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

    /// Container spec in the current contract shape (owner-independent profile).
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

    /// Admin override of the project's limits (first write: `If-Match: 0`).
    pub async fn set_gpu_limit(&self, gpu: u32) -> TestResult {
        let body = json!({"cpu":"4","memory":"8Gi","storageGiB":50,"gpu":gpu,"vmCount":1,"privilegedContainers":false});
        let (status, limits) = self
            .request(
                Principal::Admin,
                "PUT",
                &format!("/api/v1/admin/project-limits/{}", self.project),
                &[("If-Match", "0".into())],
                Some(&body),
            )
            .await?;
        if status != 200 {
            return Err(format!("Project limits PUT returned {status}: {limits}").into());
        }
        Ok(())
    }

    /// Deletes every live resource it created (networks last), then the project.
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

/// Prints the IPv4 address of interface `argv[1]` (the image has no iproute2).
pub const IPV4_OF: &str = "import fcntl,socket,struct,sys\ns=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)\nprint(socket.inet_ntoa(fcntl.ioctl(s.fileno(),0x8915,struct.pack('256s',sys.argv[1][:15].encode()))[20:24]))";
/// Three ICMP echoes over an unprivileged ping socket (the image has no ping);
/// exits 0 when at least one reply arrives, like `ping -c3`.
pub const PING3: &str = "import socket,sys,time\ns=socket.socket(socket.AF_INET,socket.SOCK_DGRAM,socket.IPPROTO_ICMP)\ns.settimeout(2)\nok=0\nfor i in range(3):\n    s.sendto(bytes([8,0,0,0,0,0,0,i])+b'labweaver',(sys.argv[1],0))\n    try:\n        d,_=s.recvfrom(1024)\n        ok+=d[0]==0\n    except OSError:\n        pass\n    time.sleep(0.5)\nsys.exit(0 if ok else 1)";

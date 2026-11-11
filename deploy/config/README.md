# Deployment configuration bundle

The portable application Bundle uses one `config/bundle.yaml` model and encrypts its
complete directory with age. See [the encrypted Bundle procedure](../../docs/deployment/encrypted-bundle.md)
for validation, file references, derived inputs, recovery and the current scope.
The archive includes a Control managed version. Its settings import uses the existing
conditional administrator update. The Bundle also supplies the complete workload
environment map. Helm reads that map without filling values from the legacy environment.
First installs can prepare an unsaved zero-revision request with `settings-init`.
The optional Resource profile uses the same archive and version lock, while keeping
its existing renderer, independent Helm release, and unchanged capacity inputs.
Do not edit the derived ConfigMap/Secret, Helm values or Ansible vars.

The layout below is the existing object renderer's input contract. The encrypted
entrypoint reuses that renderer internally. Existing local development and credential
issuance callers still use the primitive renderer until their deployment entrypoints
adopt the portable Bundle.

`platform-bundle-manifest.json` is the exact ConfigMap and Secret input contract for the
application deployment. Prepare values only under an ignored private
directory using this layout:

```text
.private/platform-input/
├── configmaps/<object-name>/<required-key>
└── secrets/<object-name>/<required-key>
```

Every object and key declared by the manifest is required. Extra objects, extra keys, symlinks,
empty files and files larger than 1 MiB are rejected. Generate the private bundle with:

```sh
python tools/render_platform_bundle.py \
  --input .private/platform-input \
  --output .private/platform-configuration-bundle.yaml
```

The command creates the output exclusively with mode `0600`, prints only its SHA-256 and object
count, and never logs Secret values. Both paths must be inside a `.private` directory, and the
command refuses to overwrite an existing bundle. The application role validates the resulting
object and key set before server-side applying only those application-owned objects. It does not
delete a namespace, database schema, NATS stream, MinIO bucket, Harbor project, Keycloak realm, or
existing infrastructure component.

The checked-in `*.example` files document non-secret runtime configuration fields. They are not a
deployable bundle and must not contain credentials.

Control list cursors require `secrets/control-service-secrets/cursor-signing-key-current`,
containing at least 32 cryptographically random bytes. The manifest requires this Secret,
the workload mounts it read-only, and `LABWEAVER_CURSOR_SIGNING_KEY_CURRENT_FILE` names the
mounted file. Missing, unreadable or short keys fail startup before opening external connections;
Control has no built-in/default signing key. Local Kind rendering also generates random bytes.
Keep the same Secret on all Control replicas and preserve it across ordinary restarts.

For rotation, put the former bytes in the optional `cursor-signing-key-previous` Secret key and
set Control `application.workloadInputs.control-service.env.LABWEAVER_CURSOR_SIGNING_KEY_PREVIOUS_FILE`
to `/etc/labweaver/secrets/cursor-signing-key-previous` in the reviewed Bundle while installing a new
current key. New cursors use only the current
key; verification accepts current and explicitly mounted previous keys. Once the previous key is
removed, its cursors return HTTP 400 and clients must reload the first page. Key files never enter
ConfigMaps, source control or logs. Do not override the mounted key path with an inline secret.

Evaluation 任务历史采用同一密钥模式：为 `evaluation-service-secrets` 提供必需的
`cursor-signing-key-current`（至少 32 个随机字节），以及轮换时可选的
`cursor-signing-key-previous`；Helm 挂载、环境变量名和轮换步骤与 Control 相同，
Bundle 的 workloadInputs 使用 `evaluation-service`。缺失、不可读或过短时，在连接外部服务前启动失败。
所有 Evaluation 副本必须共享并在普通重启时保留密钥；本地 Kind 生成随机密钥。
Agent 任务历史复用 Agent 已有的 current/previous Secret，不增加第二组密钥。
本地一次性 Kind 输入只生成 current，不提供 previous 或轮换开关；重新生成输入后旧游标可能失效。
生产轮换按上面的 Bundle/Helm 流程操作；不要将本地重新生成 Secret 当作轮换窗口验证。

For the bounded existing-namespace Container Work profile, see
[Environment lifecycle](../../docs/contracts/environment-lifecycle-v1.md#既有-namespace-运行落点).
`container-placement.json.example` contains synthetic identifiers. To include this profile in
an encrypted Bundle, add `container-placement-config: {profile.json: config/runtime/container-placement/profile.json}`
under `application.configMaps`, and put the reviewed JSON at that referenced path. The optional
ConfigMap is rendered from the same archive; its presence derives the single Helm value
`containerPlacementProfileConfigMap` for Environment and the Container executor. Omit the object
to retain dedicated namespaces. Do not override that Helm value or either workload's placement
file environment variable. The profile does not grant RBAC or change namespace policy. Do not
copy a live namespace, UID, project identifier or credential into the checked-in example.

The Control upload lifetime is configured only by the reviewed
`control-service-config/config.yaml` document in the bundle. Keep
`object_store.uploadTtlSeconds` and `control.uploadTtlSeconds` equal; the checked-in Control
profile uses `14400` seconds (four hours) for new signed archive uploads. This is the maximum session
age and does not extend sessions that were already persisted. The Helm chart does not provide a
second upload-TTL override: `deploymentIdentity.configurationBundleSha256` is the chart key that
rolls workloads after the bundle changes, and the Ansible application role applies the supplied
bundle verbatim.

The Container provider entry must set both `workspaceStorageClassName` and
`workspaceAccessMode`. The access mode is passed through to the workspace PVC and accepts only
the Kubernetes values `ReadWriteOnce` and `ReadWriteMany`; the production NFS example uses
`ReadWriteMany`, while the local Kind example uses `ReadWriteOnce` so the runtime and freeze
workers can share their single node.

Copy and specialize the examples as follows:

- `control-plane.yaml.example` → `control-service-config/config.yaml`
- `access-gateway.yaml.example` → stage Gateway YAML (`LABWEAVER_GATEWAY_CONFIG`)
 - `agent-control-plane.yaml.example` → `agent-service-config/config.yaml`
 - `anthropic-model` → `agent-service-config/anthropic-model` (copy exactly)
 - `model-gateway-upstream-url`, `model-gateway-upstream-key`, `model-gateway-signing-key` → `agent-service-secrets/` (mode `0600`)
- `environment-providers.json.example` → `environment-service-config/providers.json`
- `runtime-executor.yaml.example` → both runtime executor `config.yaml` files
- `evaluation-service.yaml.example` → `evaluation-service-config/config.yaml`
- `resource-service.yaml.example` → `resource-service-config/http.yaml`
- `resource-capacity.json.example` → `resource-service-config/capacity.json`
- `web-deployment.json.example` → `web-config/deployment.json`

The KubeVirt provider's `gatewayNamespace` must match the
`platform_application_namespace` used for the Helm release because the bundled
`openssh-gateway` is deployed in that namespace. The default application
namespace is `labweaver-system`; `gatewayPodLabel` remains `openssh-gateway`.

The v3 Gateway and owning services use server-authenticated TLS and dual JWTs:
`Authorization` is the Gateway's target-audience client-credentials token and
`X-Labweaver-Caller-Token` is the original verified `labweaver-api` access token.
Inbound caller-token, Cookie, CSRF and forwarding headers are stripped. No HMAC
user-delegation key or unsigned actor header is used by the v3 Gateway.

The Agent service owns the Anthropic-compatible egress gateway. Put its upstream URL, upstream API
key and HMAC signing key only in the three mounted Secret files named above. The worker receives
only `ANTHROPIC_MODEL` statically; each run/attempt receives a short-lived scoped
`ANTHROPIC_API_KEY` and the gateway URL. Missing files fail startup. The authoring sandbox
NetworkPolicy permits the gateway Service and does not permit the provider endpoint directly.

Authoring sandboxes use only `model_gateway.public_base_url` on port 9460, with the full Service
DNS name when the authoring namespace differs from the Agent namespace. No second provider
transport or provider credential is mounted in the sandbox. The gateway checks the original
session, current object permission, immutable policy, exact execution lease and cancellation /
deadline before classifying every decoded JSON key and value. Only permitted input reaches
Resource admission and the upstream. A pre-send refusal releases an acquired hold with a known
zero observation; it does not invent zero usage after a possibly sent request. Per-tool hooks use
the same signed capability and gateway authorization endpoint.

Agent detailed model diagnostics expire after 30 days. The Agent retention worker deletes only
separate diagnostic rows and marked, abandoned model temporary directories; durable usage, grades,
business checkpoints and user volumes are not retention targets. Apply the migration catalog
before starting an Agent binary that uses the diagnostic endpoint.

The administrator image catalog binds exactly one platform registry. Put the operator-provided CA,
robot username and robot password values in
`secrets/agent-service-secrets/{harbor-ca.crt,harbor-username,harbor-password}` with mode `0600`;
`agent-control-plane.yaml.example` reads them through `platform_registry.ca_file`,
`platform_registry.username_file` and `platform_registry.password_file` and accepts no other
registry host than `platform_registry.registry`. The robot account needs pull on the reviewed base
images and push on the import target project. Startup fails closed when the mounted files are
missing, and a deployment without the `platform_registry` block keeps catalog writes disabled with
`LW_PLATFORM_IMAGE_REGISTRY_NOT_CONFIGURED`.

Environment-specific Helm values must explicitly bind existing infrastructure names and VIPs. This
includes reviewed `hostAliases`, matching `/32` entries under
`network.externalServiceEndpoints`, an opt-in `portalRoute`, and the reviewed shared MetalLB VIP
for `sshGatewayService`. The portal route creates only the application HTTPRoute and
ReferenceGrant; it does not replace the existing Gateway. OpenSSH uses a dedicated TCP/2222
`LoadBalancer` Service on the same reviewed VIP because the Cilium Gateway API controller
does not reconcile TCPRoute. `platform-application` fails unless the HTTPRoute is `Accepted` and
`ResolvedRefs` and the OpenSSH Service owns the exact shared VIP and port.
The portal authority is installed only in the router system trust so controller-side
verification never disables TLS validation.
When browser uploads are enabled, `objectStoreRoute` adds the bucket path to the same HTTPS
origin. The existing Web Nginx workload preserves the signed Host and path, disables request
buffering, and validates MinIO TLS with the reviewed internal CA. This avoids depending on
`BackendTLSPolicy`, which the Cilium Gateway controller does not reconcile. In that
profile, only Control signs the portal origin; workers continue to use the cluster-internal MinIO
endpoint. The mounted proxy configuration is an additive application object and does not replace
or reconfigure the existing MinIO service.
The HTTPS listener accepts routes only from namespaces labeled
`labweaver.io/gateway-routes=allowed`; the role adds that label to the reviewed portal namespace,
and the Container provider adds it to Environment-owned namespaces as part of the immutable plan.

The Container executor receives one mounted Harbor pull configuration and server-side applies it
as the fixed `harbor-course-pull` Secret inside each Environment-owned namespace before creating
the runtime ServiceAccount and Deployment. The credential is not included in an Environment plan,
NATS message, database row, report, or log. Missing, oversized, empty, or malformed Docker config
blocks the apply operation.

The private Keycloak representation is imported when the realm is absent. For an existing realm,
the role uses `partialImport` with `ifResourceExists=SKIP`, then reads back the required client,
roles and users. Existing identities are not overwritten or deleted.

The controller resolves existing headless PostgreSQL, NATS and MinIO endpoints from EndpointSlice
objects on every run and owns one bounded `/etc/hosts` block for those service DNS names plus the
reviewed Harbor and Keycloak VIPs. Administrative clients use explicit CA files and isolated
configuration directories; they do not disable TLS verification or depend on ambient credentials.

## Reviewed GPU capacity and class catalog

`resource-capacity.json.example` ships `gpuObservers: []` because an observer binds
deployment-specific credentials and node selectors; JSON has no comment syntax, so the required
shape is documented here instead. Each entry is
`{providerBinding, apiServer, bearerTokenFile, clusterCaFile, requestTimeoutMilliseconds,
observationTtlSeconds, maxNodes, maxPods}` with an HTTPS API server, absolute credential paths, a
bounded timeout, an observation TTL of at most 300 seconds and non-zero node/pod bounds. Without an
observer for a GPU provider binding, a GPU request fails closed with `GpuObservationStale` rather
than being admitted against an unobserved capacity.

`clusterCaFile` contains a PEM certificate bundle (decoded to DER for the Kubernetes client).
The read-only observer performs bounded paginated lists and a watch with `sendInitialEvents` and
`resourceVersionMatch=NotOlderThan`. The API server must support streaming initial events and
the `k8s.io/initial-events-end` bookmark; list completion or watch HTTP headers alone do not
authorize admission. A missing/failed synchronization barrier remains unavailable.

Node and Pod apply/delete events update the shared snapshot without a per-request cluster list.
The durable deadline is based on the older source observation of the two streams, not the time
the worker reads the cache. Admission checks the same live observer epoch as the persisted row;
disconnect, source expiry, changed-but-not-persisted snapshots, shutdown and process restart
cannot reuse an earlier observation. Reconnects, including successful empty watch responses,
have a cancellable 100 ms minimum backoff. Shutdown waits for both observation tasks to exit.

Both new allocations and suspended Environment reactivation validate the same observation's
deadline, process generation and live Node/Pod revision inside the admission transaction.
Observations are stored uniquely by `(entry_id, observer_generation, observed_at)` and each
replica selects only its own generation. Equal-millisecond writes from different replicas
coexist; they cannot overwrite each other or invalidate a healthy peer merely by being newer.
Capacity reservations are still counted across all replicas under the shared admission lock.
A restarted replica must synchronize and persist its own observation before admitting or
reactivating GPU capacity.

If the initial-events bookmark never arrives, EOF, stream failure or the 10-second sync
deadline emits `resource.gpu_capacity.watch_failed` with stable
`LW_RESOURCE_GPU_OBSERVATION_STALE`, `reason="initial-events bookmark missing"`,
`provider_binding`, and `stream` (`Node` or `Pod`). The reconciliation log also retains the
specific stale reason. Check streaming-initial-events support and API/proxy watch handling;
do not bypass the barrier or extend old observations to restore service.

`deploy/versions.lock.yml` `platform_gpu_classes` is the reviewed starting catalog
(`class`, `mode`, `provider_binding`, `capacity_units`, `allocation_binding`). The
`resource_application` role renders it into `resource-service-config/capacity.json`
(`gpuCatalogSeed`) and fails closed with `PLATFORM_APPLICATION_GPU_CLASS_CATALOG_MISMATCH` unless
the rendered catalog is non-empty, claims positive capacity units, and agrees exactly with the
lock. It must stay within the provider's observed capacity: an entry that claims more units than
the observer reports is refused instead of being silently trimmed. Production must set real GPU
classes through the admin catalog API or by rendering this list; the checked-in values are the
reviewed local example.

## Reviewed container base images

`deploy/versions.lock.yml` `platform_container_images` lists the container base images the
deployment registers in the Agent platform image catalog (`platform_registry.seed_images`). The
repository ships no image-copy tooling, so the operator mirrors each reviewed `reviewed_digest`
into the configured Harbor project; the application role proves the exact digest is present there
and renders `seed_images` from the lock, failing with
`PLATFORM_APPLICATION_CONTAINER_IMAGE_DIGEST_ABSENT` or
`PLATFORM_APPLICATION_CONTAINER_IMAGE_SEED_MISMATCH` when it cannot. Each entry pins the exact
upstream digest the operator imported, so a later tag move cannot change what authoring sees; a
seed that cannot be resolved or registered is logged with `LW_PLATFORM_IMAGE_SEED_FAILED` and
stays absent from the catalog.
## Evaluation freeze with existing resources

`evaluation-freeze-existing-profile.yaml.example` is a synthetic configuration fragment.
Set `coordinator.workerProfile.mode` to `existing` only in the reviewed isolated deployment.
Use the exact existing namespace, Secret, ServiceAccount, NetworkPolicy and ResourceQuota names.
No name in this example identifies a real cluster resource.
The normal managed profile remains the default when `workerProfile` is omitted.

The existing profile supports Container/PVC sources. VM/SFTP sources fail explicitly.
Environment must return a real eligible binding in the configured namespace.
Evaluation keeps the existing actor, release, lease, revision and Ready checks.
It records the binding's namespace and profile on the existing command JSON before any Kubernetes write.
Public request identity and replay semantics exclude this internal dispatch record.
No new table, migration, public contract or generated SDK is needed.

The coordinator creates only its immutable command ConfigMap and its Job.
It references the existing Secret and ServiceAccount and uses `imagePullPolicy: Never`.
Use optional `nodeName` to select the approved hostname with the exact imported image.
If it is omitted, every eligible scheduler target must already have that digest.
This value is retained with the dispatch profile; the coordinator does not import images or configure nodes.
It does not create or patch a Secret, account, policy, namespace, quota or RBAC object.
Set `workerSecretFiles` to an empty map. Existing mode does not read or copy those credential files.
It requests [Secret metadata only](https://kubernetes.io/docs/reference/using-api/api-concepts/#metadata-only-fetches).
It does not negotiate a full Secret response when partial metadata is unavailable.
The worker still requires the reviewed credential and CA file keys at its configured paths.

Named policies must exist and select the actual worker labels.
Their declared types must cover ingress and egress. Named ingress policies must admit no worker ingress.
The operator must review the effective union of namespace policies and approve required destinations.
Reference checks do not prove database or object-store connectivity.
This profile supplies no egress changes.

Use existing rights to get the named Job, ConfigMap, account, policy and quota,
and to fetch Secret metadata. Job failure observation also needs list access to Pods.
Only Job/ConfigMap create and UID-conditional delete are used for mutations.
Metadata negotiation still requires the normal Secret GET permission.
This change supplies no Role, RoleBinding or service-identity scope grant.

Each named quota must be unscoped and report observed hard and used values for requests and limits
of CPU and memory. The check adds the worker budget to namespace usage, which includes the running Work.
Missing usage, unknown quantities, scoped quotas and an unobserved hard-limit change block scheduling.
Supported quantities are decimal CPU or millicores, byte counts, Ki/Mi/Gi/Ti and K/M/G memory units.
Hard values round down and usage rounds up. Overflow and unsupported forms do not become zero.
An optional Pod-count quota also needs room for one worker.
Kubernetes admission remains the final quota fence if concurrent workloads change usage.
Budgets cannot exceed the previous worker ceiling of one CPU and 1Gi memory.
The example budget is not proof of actual memory use or available quota.
Keep the approved Work, worker and other test Pods within the existing aggregate ceiling.

Insufficient quota, unknown quota status and missing referenced resources retry until the command deadline.
The stable diagnostics are `LW_COLLECT_QUOTA_EXCEEDED`, `LW_COLLECT_QUOTA_UNAVAILABLE`
and `LW_COLLECT_PROFILE_RESOURCE_UNAVAILABLE`.
Invalid binding or admission remains a terminal rejection. No weaker fallback is used.

Retries observe the same Job and preserve the original immutable ConfigMap.
Cleanup refreshes the persisted dispatch rather than resolving a now-expired environment.
It verifies ownership and uses UID deletion preconditions for this command's Job and ConfigMap only.
It retains the referenced Secret, account, policies, quota, namespace, source PVC and frozen object versions.
Legacy in-flight commands without dispatch provenance require a still-valid real binding for cleanup.
If that source is unavailable, cleanup stays blocked; do not guess a namespace or hand-edit the database.

The frozen `f6e16444ddfaefc3b63c058a40a42393201d253a` worker logic can be reused.
Record the coordinator and Environment profile commits separately in combined validation.
This configuration does not establish a pure unchanged-f6 full-chain result.
Image build/import, real Secret configuration, policy changes and deployment need separate approval.

## v3 HTTP/BFF/WS Gateway

`access-gateway` replaces the former Access HTTP process and SSH-only gateway.
Use `access-gateway.yaml.example` with stage-specific origins, service URLs and
Secret references. The browser client must be confidential, support authorization
code + PKCE, and have the exact HTTPS `/auth/callback` redirect. Configure its
access tokens for audience `labweaver-api`; the Gateway service client needs
`invoke` on each configured target audience. Credentials and the encryption
keyring must be shared across Gateway replicas, mounted as protected regular
files, and never placed in this YAML. Keyring format is `key-id:base64url-32-byte-key`
(one key per line); retain previous keys while their encrypted sessions remain.

Only the configured Portal Host serves authentication, APIs, MCP and terminal
handoffs. Runtime application domains are distinct (`dev.runtime.…`,
`test.runtime.…`, `runtime.…`); they never receive a Domain-scoped platform cookie
or Portal APIs. Unknown/runtime Hosts are rejected without setting platform
cookies. The V0 Gateway has no arbitrary runtime-HTTP target/proxy facility.

Routes are configured as HTTPS origin + audience + path prefixes + enabled flag.
Projects/client administration/user-operations go to Supervisor; resources,
artifacts and terminals go to Resource; sandboxes/profiles/MCP go to Sandbox.
Workspace and Experiment prefixes remain disabled until deployed. SSE, file
uploads/downloads and redirect responses stream without collecting the body.
Protected-resource OAuth metadata and unauthenticated MCP challenges are passed
through to Sandbox without manufacturing caller identity.

Browser sessions retain encrypted access/refresh tokens and logout hints only in
`access`; random session/CSRF/handoff secrets are stored as SHA-256 digests outside
the encrypted payload. Cookie flags are `__Host-`, Secure, HttpOnly, Path=/,
SameSite=Lax, with no Domain. Writes require exact Origin and a session-specific
`X-CSRF-Token`. `/api/v1/auth/session` and `/api/v1/auth/csrf` expose the same stable
issuer/subject-derived actorId, preserving the Web client's session epoch fence;
cookie rotation never accepts the previous session's CSRF token. Refresh is
claimed in a short DB update, performed outside the transaction, and checks the
same issuer/subject/client before replacing the encrypted credential.

`POST /api/v1/terminals/{id}/connect` authorizes with Resource and issues a 30-second,
single-use host-only cookie. `/connect/terminals/{id}` consumes it atomically and
re-authorizes before opening Resource's TLS WS stream. No token appears in URLs.
Binary input and validated resize frames pass through; ping/attach/resize never
renew Sandbox idle time. Resource owns genuine-input activity persistence and
the bounded callback to Sandbox. Resource authorization is rechecked every
three seconds; loss of project rights, deletion or BFF logout closes the bridge.
The old SSH authorized-keys utility, grant database and Access-only suites are
removed; persistent tmux sessions remain Resource-owned.

Gateway tests compile locally and run only in a stage test Job with
`LABWEAVER_TEST_DATABASE_URL`/`LABWEAVER_TEST_DATABASE_TEMPLATE=lw_test_template`.
The template must contain catalog migrations including access migration 2.
`sessions.rs` ports baseline `274bdeac` browser-binding/concurrent redemption,
expiry, encrypted credential storage and revocation behavior to the new schema.
`gateway.rs` additionally needs `LABWEAVER_TEST_GATEWAY_CONFIG`, real user A/B token
files, a viewer token file and `LABWEAVER_TEST_VIEWER_TERMINAL_ID` naming a real
terminal in that viewer's project. It verifies dual-JWT replacement, CSRF/actor
rotation, missing/forbidden terminal handoffs, and runtime-host separation.
The real Keycloak navigation case also needs `LABWEAVER_TEST_USER_A_USERNAME` and
`LABWEAVER_TEST_USER_A_PASSWORD_FILE`; it completes the actual authorization-code
exchange (PKCE), wrong-browser rejection, two-tab rotation, replay and RP logout.

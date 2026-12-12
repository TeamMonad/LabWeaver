# Sandbox REST client (`lw`)

This ESM reference client uses the single `@labweaver/client-sdk` transport. It does not run a model loop. Build the generated SDK first, then install/build this package:

```sh
pnpm --dir packages/client-sdk build
pnpm --dir packages/pi-labweaver install --frozen-lockfile --ignore-scripts
npm ci --prefix examples/sandbox-client
npm run build --prefix examples/sandbox-client
export PATH="$PWD/examples/sandbox-client:$PATH"
# The package contains dist/lw.mjs and the standalone dist/pi-labweaver.mjs extension.
# `cargo xtask cluster build` publishes the npm tarball and checksum at /downloads.
```

Set `LABWEAVER_BASE_URL` to the stage's HTTPS portal and `LABWEAVER_OAUTH_CONFIG` to a JSON file containing `{"issuer":"https://<identity-host>/realms/<stage>"}`. Use `NODE_EXTRA_CA_CERTS` for the stage CA; TLS verification is never disabled. `lw login` uses Device Authorization Grant with public client `labweaver-cli`; the URL and user code go to stderr. Token/refresh credentials are stored at `$XDG_CONFIG_HOME/labweaver/tokens.json` (or `$HOME/.config/labweaver/tokens.json`), mode 0600, with a mode 0700 directory. `lw logout` removes that file. For a provisioned external consumer, `LABWEAVER_CREDENTIALS_FILE` may identify a mode0600 JSON file with `issuer,clientId,clientSecret`; each process obtains a fresh short-lived API token. Do not commit this file.

A personal access token (created on the portal's account token page, shown once, format `lwpat_…`) is selected with `LABWEAVER_TOKEN=lwpat_…`: every API call, file download and `lw vm tunnel`/`lw vm ssh` then sends `Authorization: Bearer lwpat_…` and no OAuth flow runs (`LABWEAVER_OAUTH_CONFIG` is not needed). Credential precedence:

- `LABWEAVER_TOKEN` and `LABWEAVER_CREDENTIALS_FILE` both set (non-empty): every command fails with `Set either LABWEAVER_TOKEN or LABWEAVER_CREDENTIALS_FILE, not both`; nothing is guessed.
- Exactly one of them set: that credential is used, and a stored `lw login` token is ignored (not deleted).
- Neither set: the stored `lw login` token.

`LABWEAVER_TOKEN` must match `lwpat_[A-Za-z0-9_-]+`; any other value (for example a raw JWT) is refused without echoing it. A revoked or deleted token yields HTTP 401 `unauthenticated`, an expired one 401 `token_expired`; create a new token in the portal. Prefer `LABWEAVER_TOKEN="$(cat token-file)"` to typing the value on the command line. `npm test --prefix examples/sandbox-client` checks this selection offline.

For local BYOK, install native `@earendil-works/pi-coding-agent@1.5.2`, configure your own qengine provider and model `qwen4-35b-a3b` in native pi, and start `lw pi --config /absolute/path/to/workspace.json`. The owner-only JSON file contains `baseUrl` (the HTTPS portal origin), `projectId`, `workspaceId`, and `tokenFile` (an absolute path to a separate owner-only file holding your personal access token). Never put the model key in either file or in a shared workspace. This command loads only the bundled LabWeaver extension, without local shell or file tools. Pipe a prompt to `lw pi --config FILE --json` for native JSON events.

Ordinary API commands print JSON (download commands write bytes to a new `--output` file). Examples:

```sh
lw login
lw sandbox create --project PROJECT_UUID --external-session ui:UNIQUE_ID --profile ubuntu-24.04 --wait
lw sandbox create --project PROJECT_UUID --profile ubuntu-24.04 --env MODE=train --env SEED=1 --secret-env API_TOKEN=@./token.txt
lw sandbox list --limit 50
lw sandbox get SANDBOX_UUID
lw sandbox renew SANDBOX_UUID --idle 1800
lw files put SANDBOX_UUID input.csv --file ./input.csv
lw files list SANDBOX_UUID .
lw files read SANDBOX_UUID report.md
lw files write SANDBOX_UUID report.md --file ./report.md --if-match SHA256
lw files get SANDBOX_UUID input.csv --output ./downloaded.csv
lw exec --sandbox SANDBOX_UUID --wait -- python /workspace/process.py
lw exec --sandbox SANDBOX_UUID --wait --shell 'printf hello'
lw exec get EXECUTION_UUID --sandbox SANDBOX_UUID
lw exec cancel EXECUTION_UUID --sandbox SANDBOX_UUID
lw artifacts publish SANDBOX_UUID summary.csv chart.png report.md
lw artifacts get ARTIFACT_UUID
lw artifacts download ARTIFACT_UUID --output ./chart.png
lw sandbox delete SANDBOX_UUID --wait
lw vm list --project PROJECT_UUID
lw vm create --project PROJECT_UUID --image VM_IMAGE_UUID --cpu 2 --memory 4Gi --disk 20 --ssh-key-file ~/.ssh/id_ed25519.pub --start --wait
lw vm start|stop|get|delete RESOURCE_UUID [--wait]
lw ssh RESOURCE_UUID -- uname -a
lw vm ssh RESOURCE_UUID -- uname -a
lw task create --project PROJECT_UUID --image IMAGE_UUID --cpu 1 --memory 2Gi --timeout 600 --output-path out/model.pt -- python3 train.py
lw task get RESOURCE_UUID
lw task logs RESOURCE_UUID --tail 200
lw task cancel RESOURCE_UUID --wait
lw images list --kind container --project PROJECT_UUID
lw images upload --file ./image.tar --format docker_archive --name my-image --project PROJECT_UUID
lw devices list
lw devices list --json
lw devices delete DEVICE_ID
lw logout
```

Use `--idempotency-key KEY` to retain the same mutation key across process retries. Create generates an external session ID if omitted; explicitly retain `--external-session` when wanting reuse across commands. `--wait` observes the persisted operation; it does not cancel on client disconnect. `--wait-timeout SECONDS` bounds CLI observation (default create/delete600, execution3700). The HTTP create/execute observation is at most60 seconds per request; create retains its 202 acceptance semantics. Non-success execution states remain JSON facts, not fabricated shell success; scripts must inspect `state` and `exitCode`.

`--env NAME=VALUE` and `--secret-env NAME=@FILE` repeat. Plain `env` values are returned by reads; secret values are read only from files (a single trailing newline is stripped), never accepted on the command line, and never returned — reads show `secretEnvNames`. `vm create`/`task create` need `--project`; `--cluster` defaults to the only visible cluster. `--spec FILE` sends a full native `VmResourceSpec`/`TaskResourceSpec` instead of the flag-built one. VM flags: `--image --cpu --memory --disk --firmware bios|uefi --ssh-key-file F (repeat) --interface NAME=NETWORK_UUID (repeat) --gpu-passthrough --node-group --egress --start`. Task flags: `--image --cpu --memory --gpu exclusive|time_slice [--gpu-count N] --timeout --env --input ARTIFACT_UUID=PATH (repeat) --output-path P (repeat) --node-group --egress (default offline) --class batch|build`, then `-- ARGV`. `task logs` prints text/plain verbatim; `task cancel` is Resource stop. GPU tasks currently return 409 `capability_unavailable` (gVisor, no runc fallback).

`--output-path` names a regular file relative to `/workspace` (no leading `/`, no `.`/`..`, at most 96 bytes, up to 16 paths); each becomes a task artifact when the task finishes. Task artifacts are listed with `GET /api/v1/resources/{id}/artifacts` and downloaded with `lw artifacts download`. A finished task resource is removed with the generic `DELETE /api/v1/resources/{id}` (for example `lw vm delete TASK_UUID`).

`./scripts/csv-two-rounds.sh` is the executable CSV scenario (requires installed `lw`, jq and sha256sum). Set `LABWEAVER_PROJECT_ID` for an interactive user; consumer callers use Supervisor's mapped project. It uploads the four specified CSV rows, computes A=6/B=3, publishes a real PNG/CSV/Markdown, then reads the same CSV without reuploading and computes Jan=2/Feb=7 plus an archive. It checks execution state and downloaded artifact SHA-256. The EXIT trap explicitly deletes and waits for cleanup. This script is not a substitute for the native pi/real-model MCP test.

## Sandbox service deployment contract

`LABWEAVER_SANDBOX_CONFIG` points to YAML with `bindAddress,issuer,allowedClientIds,allowedServiceClientIds,resourceServiceClientIds,jwtAlgorithms,caSecretRef,certificateSecretRef,privateKeySecretRef,databaseUrlSecretRef,serviceClientId,serviceClientSecretRef,supervisorBase,resourceBase,publicBase,defaultClusterId,migrationsRoot,builtinProfiles,idempotencyHmacKeyRef,secretKeyringRef,activeSecretKeyId`. Secrets are protected file references; all three base URLs use HTTPS. The service requires its `sandbox` migration history to be ready. `builtinProfiles` (`ubuntu-24.04`, `ubuntu-24.04-docker`) name Resource builtin catalog images, resolved through `GET /internal/v1/images/builtin/{name}` and validated by `POST /internal/v1/container-profiles/validate`; they are seeded once and `/readyz` fails until every builtin exists. Later deployment config never overwrites administrators' immutable revisions. Profile create/patch relays Resource's validation 422/409 unchanged. `diskGiB` is the requested workspace volume capacity. `secretEnv` values enter idempotency digests, intents and sessions only as `HMAC-SHA256(idempotencyHmacKeyRef, value)`; clear values are sealed with `secretKeyringRef` (associated data = sandbox ID) only until Resource accepts the create. Usage: `GET /api/v1/admin/sandbox-usage?from&to&groupBy=consumer|project|subject|profile&format=json|csv` (admin) and `GET /api/v1/sandbox-usage?from&to&groupBy=subject|project` (calling consumer only); `sessionSeconds` counts only overlap with `[from, to)`.

Public routes are in generated OpenAPI: profile list/create/get/patch, Sandbox list/create/get/delete/renew, executions/list/get/events/cancel, files, artifact publication/list, terminals and `/api/v1/sandboxes/operations/{id}`. Resource owns artifact metadata/download endpoints even when Sandbox is not deployed; Sandbox also exposes delegating reads. Gateway owns `/api/v1/terminals/{id}/connect` and `/connect/terminals/{id}` with a one-time cookie. Actual terminal stdin writes cause Resource's service-authenticated activity callback; attach/resize/ping do not.

`/mcp/sandbox` is official rmcp3.9.0 Streamable HTTP with the fixed eleven V0 tools. OAuth protected-resource metadata lives at `/.well-known/oauth-protected-resource/mcp/sandbox`; unauthenticated calls receive a Bearer challenge referencing it. Tools have no trusted principal arguments, use the same REST handlers, default to30-second create/execute observation and cap returned text at64KiB. Large/binary transfer and renewal use REST. Shell/terminal commands share `/workspace` but not interpreter memory.

Background continuation never saves raw caller tokens. Resource verifies its service JWT and `X-Labweaver-On-Behalf-Of-Operation` against Sandbox's persisted exact `intent.resourceRequests`. Claims, child IDs and Resource's idempotency allow restart recovery. Session deletion cancels queued/running executions with `session_deleted` or `max_lifetime`, then waits for authoritative Resource deletion (including dedicated volumes). Published artifacts remain independently retained. Operation projection to Supervisor is retryable and does not block cleanup.

GET, file reads and SSE do not refresh idle. Successful file writes, observed execution start/end, real terminal input and explicit renew do. Idle is clamped to the immutable absolute `maxExpiresAt` passed into Resource/runtime; renew cannot extend maximum lifetime. Running execution defers idle cleanup, not maximum lifetime. Unknown Resource observations remain `resourceStatus:"unknown"`, not permanent session failure.

## Transaction tests and cluster verification

`services/sandbox-service/tests/sessions.rs` compiles locally with `cargo test -p sandbox-service --no-run`; behavior runs only in the stage test Job. It uses the existing per-case database helper with `LABWEAVER_TEST_DATABASE_URL` and `LABWEAVER_TEST_DATABASE_TEMPLATE=lw_test_template`, never testcontainers or a business database. Signed identity prerequisites are `LABWEAVER_TEST_OIDC_ISSUER`, `LABWEAVER_TEST_ALLOWED_CLIENT_IDS`, `LABWEAVER_TEST_CA_FILE`, and protected `LABWEAVER_TEST_USER_A_TOKEN_FILE`. Consumer quota coverage additionally uses protected `LABWEAVER_TEST_CONSUMER_A_TOKEN_FILE`, `LABWEAVER_TEST_SUPERVISOR_SERVICE_TOKEN_FILE`, and HTTPS `LABWEAVER_TEST_SUPERVISOR_BASE`. The real verification consumer must permit delegation, allow `ubuntu-24.04`, have an allowed tenant, and set `maxActiveSandboxes=2`.

These transaction tests cover concurrent single-generation acceptance, exact key replay, profile/deleting conflicts, recreation with previous ID/workspace reset, old-key replay, queued cancellation/operation status, deletion reason, immutable profiles, bounded renewal, read-only inactivity, ordinary-user delegation rejection, and cross-subject consumer limits. Their isolated database fixtures do not claim to verify Kubernetes cleanup. The integrated `cargo xtask cluster test --stage dev --suite sandbox` must separately exercise real Resource/runtime creation, dispatch, recovery, terminal input, TTL cleanup, artifact retention and both CSV rounds. Browser and native pi/model verification remain separate suites.

## SSH and the tailnet device list

`lw ssh <resource id>` is the top-level form of `lw vm ssh <id>`; both drive the same
`POST /api/v1/resources/{id}/tunnels {port:22}` plus `/connect/tunnels/<tunnelId>` stream,
and both work for VM and container resources (other kinds answer `execution_unsupported`).
They require Node.js 22.19 or newer: they use Node's built-in `WebSocket` (undici), which
accepts the custom request headers the tunnel needs, so no extra dependency is installed.
They work with `lw login` tokens, `LABWEAVER_CREDENTIALS_FILE` and `LABWEAVER_TOKEN`, and
trust `NODE_EXTRA_CA_CERTS` like every other command.

`lw devices list` prints the tailnet devices registered for your account (hostname, IP,
last seen); `--json` prints the raw `TailnetDeviceList`, whose `id` is what
`lw devices delete DEVICE_ID` removes.

```sh
lw vm ssh VM_RESOURCE_UUID -- -l ubuntu
lw vm ssh VM_RESOURCE_UUID -- -l ubuntu uname -a
lw vm ssh VM_RESOURCE_UUID -- -l ubuntu -L 8080:localhost:80 -N
lw vm tunnel VM_RESOURCE_UUID   # raw TCP stream to the VM's port 22 on stdin/stdout
```

`lw vm tunnel` requests a one-time ticket (`POST /api/v1/resources/{id}/tunnels {port:22}`, valid 30 s, owner/editor only), then opens `wss://<LABWEAVER_BASE_URL host>/connect/tunnels/<tunnelId>` with `Authorization: Bearer` and `X-Labweaver-Tunnel-Ticket`. It copies stdin to binary frames and binary frames to stdout, and never prints the token or ticket. It exits 0 when the server closes normally (1000). Any other close prints a JSON error on stderr and exits 1: `tunnel_unauthenticated` (4401), `tunnel_forbidden` (4403), `tunnel_gone` (4404), `tunnel_upstream_unavailable` (1011, the platform could not reach the VM's SSH port; retry once the VM is running), or `tunnel_connect_failed` (1006, a rejected upgrade or dropped connection; the WebSocket API exposes no HTTP status). Ticket request failures use the usual HTTP error JSON. WebSocket has no half-close, so EOF on stdin stops sending but the tunnel stays open until the server closes it or the process is terminated, which is what ssh does to a ProxyCommand.

Long sessions keep the Gateway's periodic reauthorization valid. When 60% of the current access token's lifetime (`exp - iat`, read from the JWT payload without verifying it) has passed, the tunnel gets a new token, using the refresh token for `lw login` or a new client-credentials grant for `LABWEAVER_CREDENTIALS_FILE`. It sends that token as the text control frame `{"type":"token","token":"…"}` and repeats for as long as the tunnel is open. With `LABWEAVER_TOKEN` there is nothing to refresh: the Gateway reauthorizes the same personal access token for the life of the tunnel, and revoking or expiring it ends the tunnel with `tunnel_unauthenticated` (4401). If a refresh fails, the tunnel closes and exits 1 with `tunnel_token_refresh_failed`. If the Gateway rejects a control frame, the error is `tunnel_unauthenticated` (4401) or `tunnel_protocol_error` (1008).

`lw vm ssh` runs the system `ssh` with `-o ProxyCommand='<node>' '<this CLI>' vm tunnel <id>`, `-o HostKeyAlias=lw-<id>` and the placeholder host `lw-<id>`, then appends everything after `--` unchanged. It inherits stdio and exits with ssh's exit code. The VM's host key is stored in your `known_hosts` under `lw-<id>`, so it stays stable across tunnels. The login user is whatever the image uses (for example `-l ubuntu`). You can use the same ProxyCommand in `~/.ssh/config` for VS Code Remote-SSH or `scp`.

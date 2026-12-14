# LabWeaver Agent Codebase Map

Compact index for fast navigation and low-token edits. Always read this before grepping across the repo.

## 1. Six Service Domains (Strict Single-Writer PG Schemas)

| Service / Binary | PG Schema | Entry & Router | Store / Worker / Key Modules |
|---|---|---|---|
| `access-gateway` | `access` | `access-gateway/src/{main,lib,config,public_listener}.rs` | `browser.rs` (OIDC BFF), `store.rs` (sessions/PATs), `relay.rs` (HTTP/WS/SSE proxy), `supervisor.rs` |
| `supervisor-service` | `platform` | `services/supervisor-service/src/{main,api,foundation_api}.rs` | `store.rs`, `accounts.rs`, `mutations.rs`, `identity.rs`, `keycloak.rs`, `audit.rs`, `m9.rs` |
| `resource-service` | `resource` | `services/resource-service/src/{main,api}.rs`, `api/mcp.rs` | `worker/{mod,operations,containers,executions,governance}.rs`, `controllers.rs` (K8s Watch), `container.rs`, `vm/{mod,placement,lifecycle,observe}.rs`, `tasks.rs`, `data/{mod,files,artifacts,terminal,worker_ops}.rs`, `console.rs` (VNC/tunnel), `pools/{mod,reserve,api,windows,course_limits}.rs`, `networks.rs`, `attached_network.rs`, `tailnet.rs`, `catalog.rs`, `catalog_import.rs`, `requests.rs`, `billing/`, `identity.rs`, `store.rs` |
| `sandbox-service` | `sandbox` | `services/sandbox-service/src/{main,api,mcp}.rs` | `store.rs`, `worker.rs`, `upstream.rs`, `usage.rs` |
| `workspace-service` | `workspace` | `services/workspace-service/src/main.rs`, `api/{mod,workspaces,batch,resources}.rs`, `templates_api.rs`, `mcp.rs` | `store.rs`, `worker.rs`, `upstream.rs` |
| `experiment-service` | `experiment` | `services/experiment-service/src/{main,api}.rs` | `store/{mod,auth,mutations,course_mutations,grading_mutations,roster}.rs`, `worker.rs`, `enrollment.rs`, `client.rs`, `validation.rs` |

## 2. Shared Crates (`crates/*`)

- `crates/contracts`: Single source of truth for API wire DTOs (`platform.rs`, `resource.rs`, `sandbox.rs`, `workspace.rs`, `experiment.rs`, `auth.rs`, `diagnostic.rs`, `foundation.rs`) + OpenAPI catalogs (`*_catalog.rs`, `schema.rs`, gated behind `openapi` feature).
- `crates/auth`: OIDC/JWT verification (`caller.rs`, `service_auth.rs`, `jwt.rs`), BFF OIDC (`oidc.rs`, `provider.rs`, `csrf.rs`), crypto (`crypto.rs`), strict HTTPS client builder.
- `crates/persistence`: Sequential migration coordinator + `lw-migrate` binary, `PgWake` (`wake.rs`), keyset cursors (`cursor.rs`), idempotent mutation tx helpers (`mutation.rs`, note `clippy.toml` forbids raw `sqlx::*::begin`), shared Axum `HttpError`/`MutationJson`/`EmptyMutation`/`problem_details_fallback` (`http.rs`).
- `crates/service-runtime`: Shared process lifecycle (`supervise`, `worker_wake`, `worker_tick`, `read_secret`, `readiness_handler`) and TLS HTTP transport (`http_transport::{serve_tls, ConnectInfoService}`).
- `crates/resource-client`: Typed internal HTTP client for `resource-service`.
- `crates/artifact-store`: S3 immutable versioned object store (`aws-sdk-s3`).
- `crates/telemetry`: Structured JSON logging (`LOG_SCHEMA`) & metrics setup.
- `crates/test-support`: `LocalRouter` & isolated PG template test helpers.

## 3. Frontend (`web/` & `packages/`)

- `packages/client-sdk`: `@labweaver/client-sdk` generated from `schemas/openapi/labweaver-public.v1.json` (excluded from search via `.rgignore`; source of truth is `crates/contracts/src/`).
- `packages/pi-labweaver`: Native pi extension & tool bridge.
- `web/src/router/index.ts`: Lazy-loaded route table (`ITEM_VIEWS`, `ITEM_DETAIL_VIEWS`) driven by `web/src/utils/navigation.ts`.
- `web/src/api/`: `client.ts` (SDK transport, CSRF/epoch/consent interceptors), `session.ts`, `consent.ts`, `accountDisabled.ts`.
- `web/src/composables/`: `useAuth.ts`, `useProjects.ts`, `useCursorList.ts`, `useVisiblePolling.ts`, `useOperationFollower.ts`, `useConsoleSession.ts`, `useAccount.ts`, `useNavigation.ts`.
- `web/src/workers/`: `sha256.worker.ts` (off-main-thread image SHA-256 hashing).
- `web/src/components/`: `common/` (`DataTable`, `AsyncStateView`, `FormDialog`, `ConfirmDialog`, `OperationTracker`, `DiagnosticBanner`), `console/` (`XtermConsole`, `NoVncConsole`), `layout/` (`AppShell`, `TopAppBar`, `GcpSearchBar`, `NavigationDrawer`), `resources/`, `sandbox/`, `supervisor/`.
- `web/src/views/`: `account/`, `experiment/`, `resources/`, `sandbox/`, `supervisor/`, `workspace/`.

## 4. Full-Stack Feature / Field Checklist

1. **Migration**: Add sequential `migrations/<domain>/NNNN_<name>.sql` (never edit existing migrations!) and register its exact SHA-256 in `migrations/catalog.yaml`.
2. **Contracts**: Update DTOs in `crates/contracts/src/<domain>.rs` and route/schema registration in `<domain>_catalog.rs`.
3. **Service**: Update `store.rs` / `api.rs` / `worker.rs` in `services/<domain>-service/src/` (use `persistence::mutation` helpers, not raw `begin()`).
4. **Gateway Prefix**: If adding a new top-level `/api/v1/<prefix>`, update route prefixes in `deploy/cluster_service_configs.py` (`*_prefixes`) and `access-gateway`.
5. **Regenerate Contracts & SDK**: `cargo xtask contracts generate && pnpm --dir web contracts:generate && pnpm --dir packages/client-sdk build` (and `pnpm --dir web docs:api` if public docs changed).
6. **Frontend**: Wire UI in `web/src/views/<domain>/` using `@labweaver/client-sdk`.
7. **Tests**: Add unit/integration coverage in `services/<domain>-service/tests/` and `web/tests/`.

## 5. Fast & OS-Safe Verification Commands

- **Single Rust service check (fast)**: `cargo check -p <service> --locked`
- **Full Rust workspace check (Windows/macOS-safe)**: `cargo check --workspace --exclude sandbox-runtime --exclude task-io --tests --locked`
- **Fast Rust unit tests (no PG required, reuses workspace cache)**: `cargo test --workspace --exclude sandbox-runtime --exclude task-io --lib --locked --no-fail-fast -- --quiet` (or `-p <crate> --lib`)
- **Frontend typecheck**: `pnpm --dir web typecheck`
- **Frontend single spec**: `pnpm --dir web vitest run tests/<file>.spec.ts`
- **Frontend full test suite (quiet)**: `pnpm --dir web test -- --reporter=dot`
- **Frontend build**: `pnpm --dir web build`
- **Linux-only crates**: `runtime-images/sandbox-runtime` and `runtime-images/task-io` require Linux (`nix` / Unix syscalls). Service PG integration tests require `LABWEAVER_TEST_DATABASE_URL` with `lw_test_template`.

## 6. Protected Files (NEVER MODIFY)

`.env`, `.auth/`, `.private/`, `docs/reviews/`, `deploy/helm/labweaver/values.schema.json`.

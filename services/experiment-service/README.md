# Experiment service (v3 step 13)

`experiment-service` owns only the `experiment` schema. Courses use teacher/assistant/student roles; project roles remain Supervisor-owned. Current membership is checked for every read and every mutation (including replay). A student sees only their personal/group assignment, frozen submissions, attempts and appeals; an invisible ID is 404. Teachers publish immutable releases. Assistants may preview, regrade, adjust and resolve appeals, but cannot govern course membership or publish releases. Teacher membership updates preserve a last teacher.

## HTTP surface

All paths are `/api/v1`:

- `POST/GET /courses`; `GET/POST /courses/{id}/members`, `/courses/{id}/groups`.
- `POST/GET /experiments`; `GET /experiments/{id}`.
- `POST/GET /experiments/{id}/releases`; `POST /experiments/{id}/preview`.
- `POST/GET /experiments/{id}/assignments`, `/experiments/{id}/submissions`.
- `GET /experiments/{id}/gradebook`, `/experiments/{id}/gradebook/export`.
- `POST /experiments/{id}/gradebook/{attemptId}` accepts `{earned,reason}` for an immutable attempt-bound adjustment.
- `POST/GET /evaluations`; `GET /evaluations/{id}`; `POST /evaluations/{id}/cancel`, `/evaluations/{id}/regrade` (optional `targetReleaseId`).
- `GET /submissions/{id}`; `POST/GET /submissions/{id}/appeals`; `POST /appeals/{id}/resolve`.
- `GET /experiments/operations/{id}`. Configured downstream services may read operation provenance with their service JWT. Other requests require the original caller JWT, and forwarded requests independently verify the service JWT.

The Rust source is `contracts::experiment`, with `experiment_catalog::EXPERIMENT_ROUTES` used by both Axum and OpenAPI. Every mutation requires `Idempotency-Key` and hashes its method, catalog path, path parameters and original strict JSON using the shared JCS receipt transaction. Business rows, operations, exact original response and durable command commit together. All lists use descending createdAt/ID keysets, default 50, max 200. Export is paginated CSV and exposes `X-Next-Cursor`; follow it with the `cursor` query until absent. It does not silently truncate a full export.

## Execution and persistence

Assignments map to distinct personal/group Workspaces via the typed Workspace REST DTO. A preview is a separate assignment/Workspace, not a student's environment. Its persisted expiry is one hour; cleanup explicitly deletes the Workspace and observes the delete operation before marking it expired. Project shared volumes retain Workspace's declared retain semantics. A failed creation is visible and is never reported ready.

Submission admission checks the assignment, owner binding and current release window before freezing; dueAt is exclusive, lateUntil is a hard exclusive end. Resource streams/freezes selected files to immutable object storage; Experiment stores only artifact IDs, exact relative paths, byte lengths, SHA256 and releaseId. It neither buffers large files nor writes a second object catalog. Resource path publication must preserve the complete selected relative path. Freeze completion and the first durable evaluation attempt are atomic. Regrading creates a new attempt without replacing original/target release facts.

Each attempt creates exactly one Resource Task owner, with a stable idempotency key and `backoffLimit:0`, queued through Kueue. Inputs are frozen manifests, never the student's live directory. Grader image is digest-pinned. The trusted grader controls hidden materials and results; student code executes through `lw-runtime` as UID1000 without capabilities. Result upload is an attempt-scoped sidecar capability, not a platform/teacher secret. Success of a Kubernetes Job is not a passing grade: missing/invalid result is `protocol_failed`; OOM, deadline, cancellation, nonzero exit and infrastructure failure remain distinct. Result JSON v1 has exact decimal string scores, bounded tests/artifacts/feedback, and 0 <= earned <= max. The platform does not invent a numerical grade.

`latest_grades` first selects the latest submission with any valid attempt by submission createdAt/ID, then its latest valid attempt. A newer infrastructure-failed/queued submission preserves the previous grade and sets pending. Regrading an older submission cannot outrank a newer valid submission. Adjustments are immutable and tied to one attempt; superseded adjustment IDs stay visible, but never carry forward to a new attempt. Appeals retain actor/issuer, request, resolution, resolver and optional new attempt.

Commands have short fenced claims, no SQL lock across HTTP, idempotent REST side effects, and persistent IDs for restart recovery. Worker calls use their own target-audience service token and `X-Labweaver-On-Behalf-Of-Operation`, not saved/replayed user tokens. Exact `intent.resourceRequests` and `intent.workspaceRequest` are returned to downstream validators, preventing unsigned identity or confused-deputy payload substitutions. Operation projection retries independently; a projection outage does not block domain progress.

Every accepted operation also stores its serialized verified mutation `scope` and authorized `billingProjectId` snapshot. Downstream continuations read these top-level facts; they never derive a self-payer fallback. Preview cleanup and automatic/regrade attempts inherit committed scope/payer facts, not the requesting worker's token subject.

## Required downstream capabilities

This package does not implement a second Task scheduler, Workspace controller or artifact backend. It depends on:

1. `resource_client::ResourceClient`, kind=task and ownerService=experiment; evaluation Task compilation (init immutable inputs, private grader/result mounts, one Job, backoffLimit 0), Kueue admission, cancellation plus observed Job completion, attempt-only uploader and result artifact annotation `labweaver.io/result-artifact-id` on observed `nativeConfig.metadata.annotations`.
2. Resource artifact publication/download, immutable S3 versions, complete-path manifests and durable teaching retention (a Sandbox's 7-day default is insufficient). Invalid/incomplete publication fails, never invents metadata.
3. Workspace `CreateWorkspace` and accepted response containing workspaceId; service-only continuation creates/reads/deletes; operation readback for real preview cleanup.
4. Supervisor project/member REST and service-only idempotent user-operation projection. Assignment project billing must already be authorized to the course billingProjectId; requests cannot specify a payer. Assignment admission rejects mismatches and snapshots the binding. No cross-schema permission or account reads, automatic credit grants or payer consent chain exist.

Until Task/compiler/retention capabilities merge, Resource correctly returns `capability_unavailable`; this is not end-to-end Job acceptance. Only the real backend may fulfill these boundaries. The exact Task addition specification is reproduced in `task-requirements.md`.

## Deployment

Set `LABWEAVER_EXPERIMENT_CONFIG` to a YAML file containing camelCase fields:

`bindAddress`, `issuer`, `allowedClientIds`, `allowedServiceClientIds`, `jwtAlgorithms`, `caSecretRef`, `certificateSecretRef`, `privateKeySecretRef`, `databaseUrlSecretRef`, `serviceClientId`, `serviceClientSecretRef`, `supervisorBaseUrl`, `resourceBaseUrl`, `workspaceBaseUrl`, `migrationsRoot`.

Use the per-stage `lw_experiment_runtime` DB role. Secret refs must be protected regular files with no group/world bits. All service URLs use HTTPS and the configured CA/SAN validation; tokens are never URL parameters. Service audience is `labweaver-experiment`, role `invoke`; allowlist only actual Gateway/Workspace/Resource clients, because they can read continuation intent. `/healthz` is process liveness; `/readyz` compares the Experiment migration catalog/history checksum. Apply migration 0002 sequentially; no clear/recreate database path is introduced.

## Verification

Local acceptance: `cargo fmt -p experiment-service -p sandbox-runtime`; `cargo clippy -p experiment-service --all-targets -- -D warnings`; `cargo test -p experiment-service --no-run`; `docker build -f runtime-images/grader-reference/Dockerfile -t labweaver-grader-reference:e1 .`.

Permanent tests in `tests/teaching.rs` protect strict pi secret rejection, exact score validation, open/due/late boundaries, PostgreSQL latest-valid-grade sequence (80/pending → 90 → older regrade85 still90), and signed-student cross-submission 404/late readback. PostgreSQL tests require `LABWEAVER_TEST_DATABASE_URL`, `LABWEAVER_TEST_DATABASE_TEMPLATE=lw_test_template`, real OIDC issuer/CA/client allowlist and protected user A/B token files. Each test clones/drops only its isolated DB. There are no testcontainers or fabricated principals. The DB result fixtures exercise selection, not real grading Job execution.

Run behavioral tests only in a dev/test cluster test Job after the Task/Workspace dependencies land. Reference grader Docker lifecycle/isolation cases are part of the runtime suite (`tests/run_grade_behavior.py`); Docker/runc is not proof of gVisor, Kueue, Kubernetes cleanup or a real submitted-course journey. Cluster mutation and deployment are outside this package.

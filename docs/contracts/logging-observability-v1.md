# Rust runtime logging contract v1

`labweaver.log.v1` is the internal structured-log contract for Rust production
processes. Its machine-readable schema is
[`schemas/contracts/v1/internal/labweaver-log-v1.schema.json`](../../schemas/contracts/v1/internal/labweaver-log-v1.schema.json).
Logs are diagnostic evidence only: they do not participate in business hashes,
replay decisions, scoring, or release conclusions.

## Required envelope

Every emitted JSON event has `event`, `service`, `component`, `operation`,
`outcome`, and `duration_ms`, plus `schema=labweaver.log.v1`, `level`, and
`timestamp_unix_ms`. The shared formatter supplies conservative values for a
legacy callsite that has not declared every field; new boundary events must set
the six semantic fields explicitly.

Use the following contextual fields when they exist at that boundary:

- `request_id` and the 32-lowercase-hex W3C `trace_id`;
- stable actor, course, project, run, environment, resource, lease, session,
  operation, event, and message identities;
- `revision`, `attempt`, `delivery_attempt`, `binding`, `provider`, `stream`,
  `consumer`, and catalogued `subject`;
- `diagnostic_code`, `error_kind`, `failure_stage`, `retryable`, and an audited
  token-valued `safe_detail` for failures.

HTTP logs use the Axum route template. Raw URI, query, endpoint, and URL values
are forbidden.

## Correlation

There is no inbound request correlation. Services do not read, validate, or
propagate `x-request-id` or `traceparent`, and no such headers are added to
responses or to downstream HTTP requests. No tracing exporter is enabled.

The only client-visible identity is the `requestId` of an RFC 9457
`application/problem+json` error body: the shared renderer
(`persistence::HttpError`) generates a fresh UUIDv7 when it renders each error
response and also uses it as `instance` (`urn:labweaver:request:<requestId>`).
`traceId` is omitted.

For a 5xx response the renderer emits one `http.response.failed` event under
that same id (`WARN` for 503, `ERROR` for other 5xx) with `request_id`,
`diagnostic_code`, `http_status`, `retryable` and `problem_detail` (the
client-safe detail of the body; never a request body, token or raw error chain).
A 5xx `requestId` reported by a client is therefore searchable in that service's
logs. 4xx responses are client faults and are not logged; their `requestId`
appears nowhere else. Elsewhere a `request_id` field is only present where a
boundary sets it explicitly from its own operation data.

Durable operation records retain actor attribution across continuation, restart
and cleanup decisions; logs are not a second operation or business-event ledger.

## Levels and ownership

- `INFO`: boundary completion, state transition, provider selection, and
  successful cleanup.
- `DEBUG`: safe stage detail, timings, and idle polling. Idle polling must not
  appear at `INFO`.
- `WARN`: rejection, retryable failure, timeout, recovery, and retry scheduling.
- `ERROR`: terminal non-retryable failure, emitted once by the boundary that
  owns the root cause or final disposition.

Intermediate layers return typed errors with their source chain intact. They do
not log the raw chain. A retry does not emit a terminal `ERROR`; exhaustion does.

## Privacy boundary

The shared formatter uses an allowlist. Values carried in `error`, `reason`,
`detail`, `path`, `url`, `endpoint`, `object_key`, `locator`, `token`, `secret`,
`payload`, `body`, `request`, `response`, `command`, `transcript`, address, and
peer-address fields are replaced with `redacted_unclassified`. Unknown fields
are omitted. `safe_detail` accepts only a bounded lowercase token; other values
become `redacted_unclassified`.

Never log secrets, credentials, public keys, temporary certificates, original
submissions, terminal content, full request/response bodies, object-store
locators, native handles, or complete `Debug` objects. Add a reviewed stable
field or diagnostic when more fault-localization information is required.

## Acceptance boundary

Telemetry tests protect schema conformance, INFO/DEBUG separation, and
protected-value absence. Real service/worker traces require the corresponding
cluster suite.

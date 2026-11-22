# Sandbox UI contract

Sandbox responses include verified binding ownership at the top level:
`subjectId`, `issuer`, optional `consumerId`/`tenantId`, and `projectId`. These
values are persisted from the verified actor/external binding, not accepted from
untrusted ownership headers or create-body fields.

`GET /api/v1/sandboxes` accepts `cursor`, `limit`, `projectId`, `status`, and
`subjectId`. All filters intersect the current permission-scoped SQL keyset query;
a cursor never grants access. `subjectId` must match the verified caller unless
they are a platform admin. Status values are
`creating|ready|deleting|deleted|failed`. Unknown status/query fields return 400.
Permission changes apply on each page. A project filter outside the caller's
visible projects returns an empty page, not that project's sessions.

File GET with `view=content` returns raw `application/octet-stream` bytes; list/text
views retain their JSON DTOs. The catalog advertises both media types. Execution
SSE events use the Resource-owned `ExecutionEvent` tagged union and the `type`
discriminant, without a second scenario event model.


The generated SDK keeps `Blob` alongside `FileList | FileText` for file responses.
Its Axios request defaults to `responseType: 'blob'` for `query.view === 'content'`
and JSON for list/text. Binary-only downloads default to Blob. This is derived
from the Rust catalog's response media types in the shared generation normalizer,
and the same normalizer is used by `contracts:generate` and `contracts:check`.

`/mcp/sandbox` uses the rmcp Streamable HTTP DNS-rebinding check. Allowed Hosts are
the authority of `publicBase` (direct callers) and of `internalBase`, the service's
own in-cluster URL that the access-gateway sends as Host after stripping the client
Host. Allowed Origins remain only the `publicBase` origin.

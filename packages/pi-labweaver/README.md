# @labweaver/pi-labweaver

A native pi 1.5.2 extension using the single `@labweaver/client-sdk` transport. It provides resource discovery/selection/status, Workspace-bound Task creation/status/cancellation, operation discovery, artifact publication/metadata and native endpoint discovery. There is no Agent loop, conversation schema, business mock or Kubernetes client here.

Install/build with the committed lock:

```sh
pnpm --dir packages/client-sdk install --frozen-lockfile --ignore-scripts
pnpm --dir packages/client-sdk build
pnpm --dir packages/pi-labweaver install --frozen-lockfile --ignore-scripts
pnpm --dir packages/pi-labweaver build
```

The pi image installs it at `/opt/pi/packages/pi-labweaver/dist/index.js`, outside the Toolbox mount, and launches native pi with `--extension` explicitly. For a standalone native pi installation, configure the same extension through native pi's package/extension mechanism.

The regular private mode0600 file `$PI_CODING_AGENT_DIR/labweaver.json` contains `{issuer,clientId,clientSecret,baseUrl,projectId,workspaceId}`. Workspace/Resource create it only on the Agent private PVC, not `/workspace`. HTTPS discovery and the discovered token endpoint must match the configured issuer origin; TLS verification stays enabled. The extension performs client-credentials acquisition and refresh with bounded requests and in-memory tokens, never a hard-coded long-lived bearer. Native pi manages model credentials separately.

Tools:

- `lw_resources`, `lw_select_resource`, `lw_resource_get`
- `lw_task_images`, `lw_task_create`, `lw_task_get`, `lw_task_cancel`
- `lw_operation_get`
- `lw_artifact_get`, `lw_artifact_publish`
- `lw_endpoints`

`lw_task_create` takes a Workspace `resourceId` (or the current selection) and a `spec` with `class`, `cpu`, `memory`, `timeoutSeconds` and `egressPolicy`. A `batch` task uses a ready `imageId` from `lw_task_images` and a nonempty `argv`; a `build` task uses `imageName` and a `Containerfile` input instead. Each input is an `{artifactId, path}` pair with a relative path. Do not supply secrets in task arguments or environment.

Task creation goes through `POST /api/v1/workspaces/{workspaceId}/resources` with kind `task`; it does not mint an unrelated project-owned resource. Follow the accepted Workspace operation to discover its stable Resource ID. Cancellation uses the explicit Workspace resource `/cancel` route, not container/VM pause `/stop`. Task/Kueue execution is supplied by Resource's Task package; unsupported capabilities return the real backend error.

Mutation keys are derived from native session ID, native tool-call ID and action. Replaying a native tool call therefore follows the existing accepted backend operation rather than duplicating it. Tool text is capped at64KiB; use REST for bulk data. Returned errors preserve safe Problem Details without serializing Axios requests, Authorization headers or credential objects. Discovery/configuration and the small consumed Resource fields are runtime-validated with TypeBox at their external boundaries.

This package does not bypass Workspace ownership, project roles, billing snapshots, artifact authorization or the backend's scene mutation restrictions. A viewer cannot launch/write pi or attach to private native output. Real model/tool-loop verification is a deployment acceptance step, not a TypeScript build result.

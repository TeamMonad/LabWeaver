# @labweaver/pi-labweaver

A native pi 1.5.2 extension using the single `@labweaver/client-sdk` transport. It provides resource discovery/selection/status, Workspace-bound Task creation/status/cancellation, operation discovery, artifact publication/metadata and native endpoint discovery. There is no Agent loop, conversation schema, business mock or Kubernetes client here.

Install/build with the committed lock:

```sh
pnpm --dir packages/client-sdk install --frozen-lockfile --ignore-scripts
pnpm --dir packages/client-sdk build
pnpm --dir packages/pi-labweaver install --frozen-lockfile --ignore-scripts
pnpm --dir packages/pi-labweaver build
```

## On your own computer

Load **only** `dist/local.js` as the extension in your own native pi 1.5.2 process. The CLI can bundle this same entry as `dist/pi-labweaver.mjs`. It never reads model credentials or sends a model key to an Agent. Configure the local loopback qengine provider (`qwen4-35b-a3b`) in your own native pi installation, separately from LabWeaver. Other user-installed providers are unaffected.

Set `LABWEAVER_PI_LOCAL_CONFIG` to the absolute path of an owner-only, regular mode `0600` JSON file outside the repository. Use the HTTPS **portal origin**, with no `/api` suffix. For example:

```json
{
  "baseUrl": "https://portal.example.org",
  "projectId": "11111111-1111-4111-8111-111111111111",
  "workspaceId": "22222222-2222-4222-8222-222222222222",
  "tokenFile": "/home/me/.config/labweaver/portal.pat"
}
```

`tokenFile` must be an absolute path to another regular mode `0600` file owned by you, containing just one personal access token from the portal's Account → Tokens page. Links are rejected. Neither file belongs in your project, a shared volume, a prompt or a remote container. Do not supply tokens on the command line or in environment variables.

```sh
LABWEAVER_PI_LOCAL_CONFIG="$HOME/.config/labweaver/pi.json" \
  pi --no-approve --no-context-files --no-builtin-tools --extension /absolute/path/to/dist/local.js
```

Use a trusted local pi installation: local programs, installed extensions and shell tools run with your user privileges. The extension pins one Workspace and portal for the process and reopens the PAT per tool call. Restart pi to change the binding. To revoke access, revoke the PAT in the portal and remove its file. The portal checks the user's current permissions; the extension also checks the requested Workspace and resource ownership before returning results or mutating resources. The PAT itself is not a Workspace-scoped grant.

## Managed Agent

The pi image installs `/opt/pi/packages/pi-labweaver/dist/index.js`, outside the Toolbox mount, and launches native pi with `--extension` explicitly. This managed entry does not load the local configuration or PAT. It is the only entry auto-discovered through the package manifest.

The regular private mode0600 file `$PI_CODING_AGENT_DIR/labweaver.json` contains `{issuer,clientId,clientSecret,baseUrl,projectId,workspaceId}`. Workspace/Resource create it only on the Agent private PVC, not `/workspace`. HTTPS discovery and the discovered token endpoint must match the configured issuer origin; TLS verification stays enabled. The extension performs client-credentials acquisition and refresh with bounded requests and in-memory tokens, never a hard-coded long-lived bearer. Native pi manages model credentials separately.

## Tools

- `lw_resources`, `lw_select_resource`, `lw_resource_get`
- `lw_task_images`, `lw_task_create`, `lw_task_get`, `lw_task_cancel`
- `lw_operation_get`
- `lw_artifact_get`, `lw_artifact_publish`
- `lw_endpoints`

`lw_task_create` takes a Workspace `resourceId` (or the current selection) and a `spec` with `class`, `cpu`, `memory`, `timeoutSeconds` and `egressPolicy`. A `batch` task uses a ready `imageId` from `lw_task_images` and a nonempty `argv`; a `build` task uses `imageName` and a `Containerfile` input instead. Each input is an `{artifactId, path}` pair with a relative path. Do not supply secrets in task arguments or environment.

Task creation goes through `POST /api/v1/workspaces/{workspaceId}/resources` with kind `task`; it does not mint an unrelated project-owned resource. Follow the accepted Workspace operation to discover its stable Resource ID. Cancellation uses the explicit Workspace resource `/cancel` route, not container/VM pause `/stop`. Task/Kueue execution is supplied by Resource's Task package; unsupported capabilities return the real backend error.

Mutation keys are derived from native session ID, native tool-call ID and action. Replaying a native tool call therefore follows the existing accepted backend operation rather than duplicating it. Tool text is capped at 64 KiB; use REST for bulk data. Errors preserve HTTP status and safe diagnostic codes without serializing Axios requests, Authorization headers or credential objects. Discovery/configuration and the consumed Resource fields are validated with TypeBox.

This package does not bypass Workspace ownership, project roles, billing snapshots, artifact authorization or the backend's scene mutation restrictions. A viewer cannot launch/write pi or attach to private native output. Real model/tool-loop verification is a deployment acceptance step, not a TypeScript build result.

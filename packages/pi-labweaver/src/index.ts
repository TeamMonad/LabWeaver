import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { Value } from "typebox/value";
import { createClient } from "@labweaver/client-sdk/client";
import type { TaskResourceSpec, WorkspaceTemplateResource } from "@labweaver/client-sdk";
import { open } from "node:fs/promises";
import { constants } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";

interface Credentials { issuer: string; clientId: string; clientSecret: string; baseUrl: string; projectId: string; workspaceId: string }
interface Token { value: string; expires: number }
const CredentialsSchema = Type.Object({ issuer: Type.String({ minLength: 1 }), clientId: Type.String({ minLength: 1 }), clientSecret: Type.String({ minLength: 1 }), baseUrl: Type.String({ minLength: 1 }), projectId: Type.String({ minLength: 1 }), workspaceId: Type.String({ minLength: 1 }) });
const DiscoverySchema = Type.Object({ issuer: Type.String(), token_endpoint: Type.String() });
const TokenSchema = Type.Object({ access_token: Type.String({ minLength: 1 }), expires_in: Type.Number({ minimum: 1 }), token_type: Type.String() });
const ResourceReferenceSchema = Type.Object({ projectId: Type.String(), owner: Type.Object({ ownerService: Type.String(), ownerId: Type.String() }) });
const ResourceEndpointSchema = Type.Object({ resourceId: Type.String(), nativeConfig: Type.Optional(Type.Unknown()), conditions: Type.Array(Type.Unknown()), lastObservedAt: Type.Optional(Type.Union([Type.String(), Type.Null()])) });
const id = Type.String({ format: "uuid" });
const optionalId = Type.Optional(id);
const taskPath = Type.String({ minLength: 1, maxLength: 96, description: "Relative path without . or .. components" });
const taskInput = Type.Object({ artifactId: id, path: taskPath }, { additionalProperties: false });
const taskFields = {
  cpu: Type.String({ minLength: 1, description: "CPU quantity, for example 500m" }),
  memory: Type.String({ minLength: 1, description: "Memory quantity, for example 512Mi" }),
  timeoutSeconds: Type.Integer({ minimum: 1, maximum: 86400 }),
  egressPolicy: Type.String({ minLength: 1, description: "Authorized egress policy name, e.g. offline" }),
  nodeGroup: Type.Optional(Type.String()),
  env: Type.Optional(Type.Record(Type.String(), Type.String(), { description: "Non-secret environment only" })),
};
const taskParameters = Type.Object({
  resourceId: optionalId,
  spec: Type.Union([
    Type.Object({
      ...taskFields,
      class: Type.Literal("batch"),
      imageId: id,
      argv: Type.Array(Type.String(), { minItems: 1 }),
      inputArtifacts: Type.Optional(Type.Array(taskInput, { maxItems: 64 })),
      outputPaths: Type.Optional(Type.Array(taskPath, { maxItems: 16 })),
    }, { additionalProperties: false }),
    Type.Object({
      ...taskFields,
      class: Type.Literal("build"),
      imageName: Type.String({ minLength: 1, maxLength: 63 }),
      inputArtifacts: Type.Array(taskInput, { minItems: 1, maxItems: 64, description: "Must include a Containerfile input" }),
    }, { additionalProperties: false }),
  ]),
}, { additionalProperties: false });
const mutationKey = (session: string, call: string, action: string) => `pi:${createHash("sha256").update(`${session}\0${call}\0${action}`).digest("hex")}`;
const result = (data: unknown) => {
  const text = JSON.stringify(data);
  if (Buffer.byteLength(text, "utf8") > 65536) throw new Error("LabWeaver result exceeds 64 KiB; use REST for bulk output");
  return { content: [{ type: "text" as const, text }], details: {} };
};
async function credentials(): Promise<Credentials> {
  const path = join(process.env.PI_CODING_AGENT_DIR ?? join(process.env.HOME ?? "", ".pi/agent"), "labweaver.json");
  const handle = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const metadata = await handle.stat();
    if (!metadata.isFile() || metadata.nlink !== 1 || metadata.uid !== process.getuid?.()
        || (metadata.mode & 0o777) !== 0o600 || metadata.size > 65536) {
      throw new Error("LabWeaver credentials require a regular private mode0600 file");
    }
    const value: unknown = JSON.parse(await handle.readFile("utf8"));
    Value.Assert(CredentialsSchema, value);
    for (const key of ["issuer", "clientId", "clientSecret", "baseUrl", "projectId", "workspaceId"] as const) {
      if (typeof value[key] !== "string" || !value[key]) throw new Error("Invalid LabWeaver credential binding");
    }
    for (const url of [value.issuer, value.baseUrl]) {
      const parsed = new URL(url);
      if (parsed.protocol !== "https:" || parsed.username || parsed.password || parsed.search || parsed.hash) throw new Error("LabWeaver requires credential-free HTTPS origins");
    }
    return value;
  } catch {
    // JSON/TypeBox diagnostics can include fragments of the credential file.
    throw new Error("LabWeaver private credential configuration is invalid");
  } finally { await handle.close(); }
}
export default function extension(pi: ExtensionAPI): void {
  let cache: { binding: string; token?: Token; refreshing?: Promise<Token> } | undefined;
  let selected: string | undefined;
  const accessToken = async (config: Credentials): Promise<string> => {
    // Rotation can race an in-flight refresh. Never reuse either the promise
    // or its bearer for a different origin, identity or Workspace.
    const binding = createHash("sha256").update(JSON.stringify(config)).digest("hex");
    if (cache?.binding !== binding) cache = { binding };
    const current = cache;
    if (current.token && current.token.expires > Date.now() + 30000) return current.token.value;
    current.refreshing ??= (async () => {
      const discovery = await fetch(`${config.issuer.replace(/\/$/, "")}/.well-known/openid-configuration`, { signal: AbortSignal.timeout(15000), redirect: "error" });
      if (!discovery.ok) throw new Error("LabWeaver OIDC discovery failed");
      const metadata: unknown = await discovery.json();
      Value.Assert(DiscoverySchema, metadata);
      if (metadata.issuer !== config.issuer || !metadata.token_endpoint || new URL(metadata.token_endpoint).origin !== new URL(config.issuer).origin || !metadata.token_endpoint.startsWith("https://")) throw new Error("LabWeaver OIDC issuer/token endpoint mismatch");
      const response = await fetch(metadata.token_endpoint, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" }, body: new URLSearchParams({ grant_type: "client_credentials", client_id: config.clientId, client_secret: config.clientSecret, audience: "labweaver-api" }), signal: AbortSignal.timeout(15000), redirect: "error" });
      if (!response.ok) throw new Error(`LabWeaver service identity rejected (${response.status})`);
      const value: unknown = await response.json();
      Value.Assert(TokenSchema, value);
      if (!value.access_token || value.token_type?.toLowerCase() !== "bearer" || !Number.isFinite(value.expires_in) || Number(value.expires_in) <= 0) throw new Error("LabWeaver token response is invalid");
      return { value: value.access_token, expires: Date.now() + Number(value.expires_in) * 1000 };
    })();
    try { current.token = await current.refreshing; return current.token.value; } finally { current.refreshing = undefined; }
  };
  const request = async (method: "get" | "post", path: string, body?: unknown, query?: Record<string, unknown>, signal?: AbortSignal, key?: string): Promise<unknown> => {
    try {
      if (method === "post" && !key) throw new Error("LabWeaver mutation requires the native session/tool-call identity");
      const config = await credentials();
      const client = createClient({ baseURL: config.baseUrl, proxy: false, maxRedirects: 0, timeout: 15000 });
      const response = await client.request({ method: method.toUpperCase() as "GET" | "POST", url: path, body, query, signal, throwOnError: true, headers: { Authorization: `Bearer ${await accessToken(config)}`, ...(key ? { "Idempotency-Key": key } : {}) } });
      return response.data;
    } catch (error) {
      // Never return Axios/fetch config/request objects, which can contain credentials.
      if (typeof error === "object" && error !== null && "response" in error && typeof error.response === "object" && error.response !== null) {
        const response = error.response;
        if ("status" in response && typeof response.status === "number") {
          if (response.status === 401) cache = undefined;
          const problem = "data" in response && typeof response.data === "object" && response.data !== null ? response.data : {};
          const code = "diagnosticCode" in problem && typeof problem.diagnosticCode === "string" ? problem.diagnosticCode : "request_failed";
          const detail = "detail" in problem && typeof problem.detail === "string" ? problem.detail : "Request failed";
          throw new Error(`LabWeaver ${response.status}: ${code}: ${detail}`);
        }
      }
      if (error instanceof Error && error.message.startsWith("LabWeaver ")) throw error;
      throw new Error("LabWeaver transport/configuration failed; inspect the private Agent configuration");
    }
  };
  const resourceId = (value?: string) => {
    const current = value ?? selected;
    if (!current) throw new Error("Select a resource or provide resourceId");
    return current;
  };
  pi.registerTool({ name: "lw_resources", label: "LabWeaver resources", description: "Discover authorized resources and their real status. Continue using nextCursor.", parameters: Type.Object({ cursor: Type.Optional(Type.String()), limit: Type.Optional(Type.Integer({ minimum: 1, maximum: 200 })) }), async execute(_id, params, signal) { return result(await request("get", "/api/v1/resources", undefined, params, signal)); } });
  pi.registerTool({ name: "lw_select_resource", label: "Select resource", description: "Select an authorized resource for subsequent status, task and artifact operations.", parameters: Type.Object({ resourceId: id }), async execute(_id, params, signal) { const value = await request("get", `/api/v1/resources/${params.resourceId}`, undefined, undefined, signal); selected = params.resourceId; return result(value); } });
  pi.registerTool({ name: "lw_resource_get", label: "Resource status", description: "Read authoritative Resource status; unknown remains unknown.", parameters: Type.Object({ resourceId: optionalId }), async execute(_id, params, signal) { return result(await request("get", `/api/v1/resources/${resourceId(params.resourceId)}`, undefined, undefined, signal)); } });
  pi.registerTool({
    name: "lw_task_images", label: "Task images",
    description: "Find ready container image IDs visible to the bound project for a batch Task.",
    parameters: Type.Object({}),
    async execute(_call, _params, signal) {
      const config = await credentials();
      return result(await request("get", "/api/v1/images", undefined, { projectId: config.projectId, kind: "container" }, signal));
    },
  });
  pi.registerTool({
    name: "lw_task_create", label: "Create task",
    description: "Create a Workspace Task. Batch uses a ready imageId and argv; build uses imageName and a Containerfile input. Follow the returned Workspace operation for the new resourceId.",
    parameters: taskParameters,
    async execute(call, params, signal, _onUpdate, ctx) {
      const config = await credentials();
      const reference = await request("get", `/api/v1/resources/${resourceId(params.resourceId)}`, undefined, undefined, signal);
      Value.Assert(ResourceReferenceSchema, reference);
      if (reference.projectId !== config.projectId || reference.owner.ownerService !== "workspace" || reference.owner.ownerId !== config.workspaceId) {
        throw new Error("LabWeaver Workspace binding mismatch");
      }
      const spec: TaskResourceSpec = params.spec;
      const key = mutationKey(ctx.sessionManager.getSessionId(), call, "task_create");
      const body: WorkspaceTemplateResource = {
        name: `task-${key.slice(3, 23)}`, kind: "task", spec, dependsOn: [], deletePolicy: "delete", guestSupportsVirtiofs: false,
      };
      return result(await request("post", `/api/v1/workspaces/${config.workspaceId}/resources`, body, undefined, signal, key));
    },
  });
  pi.registerTool({ name: "lw_task_get", label: "Task status", description: "Read a Task resource's real Job and queue state.", parameters: Type.Object({ taskId: id }), async execute(_id, params, signal) { return result(await request("get", `/api/v1/resources/${params.taskId}`, undefined, undefined, signal)); } });
  pi.registerTool({ name: "lw_task_cancel", label: "Cancel task", description: "Cancel this Workspace's Task through its explicit cancellation route; does not overload keep-and-pause stop.", parameters: Type.Object({ taskId: id }), async execute(call, params, signal, _onUpdate, ctx) { const config = await credentials(); return result(await request("post", `/api/v1/workspaces/${config.workspaceId}/resources/${params.taskId}/cancel`, undefined, undefined, signal, mutationKey(ctx.sessionManager.getSessionId(), call, "task_cancel"))); } });
  pi.registerTool({ name: "lw_artifact_get", label: "Artifact metadata", description: "Read authorized artifact metadata and stable authenticated download URL.", parameters: Type.Object({ artifactId: id }), async execute(_id, params, signal) { return result(await request("get", `/api/v1/artifacts/${params.artifactId}`, undefined, undefined, signal)); } });
  pi.registerTool({ name: "lw_artifact_publish", label: "Publish artifact", description: "Freeze selected workspace paths through the Resource artifact authority.", parameters: Type.Object({ resourceId: optionalId, paths: Type.Array(Type.String(), { minItems: 1 }), retentionSeconds: Type.Optional(Type.Integer({ minimum: 1 })) }), async execute(call, params, signal, _onUpdate, ctx) { return result(await request("post", `/api/v1/resources/${resourceId(params.resourceId)}/artifacts`, { paths: params.paths, retentionSeconds: params.retentionSeconds }, undefined, signal, mutationKey(ctx.sessionManager.getSessionId(), call, "artifact_publish"))); } });
  pi.registerTool({ name: "lw_endpoints", label: "Resource endpoints", description: "Read native Resource endpoint configuration and current observed conditions. Does not expose SSH secrets or create unverified connections.", parameters: Type.Object({ resourceId: optionalId }), async execute(_id, params, signal) { const resource = await request("get", `/api/v1/resources/${resourceId(params.resourceId)}`, undefined, undefined, signal); Value.Assert(ResourceEndpointSchema, resource); return result({ resourceId: resource.resourceId, nativeConfig: resource.nativeConfig, conditions: resource.conditions, lastObservedAt: resource.lastObservedAt }); } });
  pi.registerTool({ name: "lw_operation_get", label: "Operation status", description: "Follow accepted Resource or Workspace operation status and discover stable resource IDs; this does not submit another action.", parameters: Type.Object({ service: Type.Union([Type.Literal("resources"), Type.Literal("workspaces")]), operationId: id }), async execute(_call, params, signal) { return result(await request("get", `/api/v1/${params.service}/operations/${params.operationId}`, undefined, undefined, signal)); } });
}

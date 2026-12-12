import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { TaskResourceSpec, WorkspaceTemplateResource } from "@labweaver/client-sdk";
import { createHash } from "node:crypto";
import { Type, type Static } from "typebox";
import { Value } from "typebox/value";
import { type Connection, uuidPattern } from "./transport.js";

const id = Type.String({ format: "uuid", pattern: uuidPattern });
const optionalId = Type.Optional(id);
const reference = Type.Object({
  resourceId: id, projectId: id, kind: Type.String(),
  owner: Type.Object({ projectId: id, ownerService: Type.Literal("workspace"), ownerId: id }),
  nativeConfig: Type.Optional(Type.Unknown()), conditions: Type.Array(Type.Unknown()),
  lastObservedAt: Type.Optional(Type.Union([Type.String(), Type.Null()])),
});
const page = Type.Object({ items: Type.Array(reference) });
const artifact = Type.Object({ artifactId: id, projectId: id, resourceId: id });
const resourceOperation = Type.Object({ operationId: id, projectId: id, resourceId: id });
const workspaceOperation = Type.Object({ operationId: id, workspaceId: id });
const images = Type.Object({ items: Type.Array(Type.Object({
  projectId: Type.Optional(Type.Union([id, Type.Null()])), kind: Type.Literal("container"),
})) });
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

function mutationKey(session: string, call: string, action: string) {
  return `pi:${createHash("sha256").update(`${session}\0${call}\0${action}`).digest("hex")}`;
}

function result(data: unknown) {
  const text = JSON.stringify(data);
  if (Buffer.byteLength(text, "utf8") > 65536) throw new Error("LabWeaver result exceeds 64 KiB; use REST for bulk output");
  if (/lwpat_[A-Za-z0-9_-]+/.test(text)) throw new Error("LabWeaver refused sensitive tool output");
  return { content: [{ type: "text" as const, text }], details: {} };
}

function mismatch(): never {
  throw new Error("LabWeaver Workspace binding mismatch");
}

function bound(api: Connection, value: Static<typeof reference>) {
  return value.projectId === api.projectId && value.owner.projectId === api.projectId
    && value.owner.ownerId === api.workspaceId;
}

async function resource(api: Connection, resourceId: string, signal?: AbortSignal) {
  if (!Value.Check(id, resourceId)) mismatch();
  const value = await api.get(`/api/v1/resources/${resourceId}`, signal);
  if (!Value.Check(reference, value) || value.resourceId !== resourceId || !bound(api, value)) mismatch();
  return value;
}

async function sourceArtifact(api: Connection, artifactId: string, signal?: AbortSignal) {
  if (!Value.Check(id, artifactId)) mismatch();
  const value = await api.get(`/api/v1/artifacts/${artifactId}`, signal);
  if (!Value.Check(artifact, value) || value.artifactId !== artifactId || value.projectId !== api.projectId) mismatch();
  await resource(api, value.resourceId, signal);
  return value;
}

// A user's PAT may have access to many projects. Bind every result and every
// mutation target to the selected Workspace, even for an explicitly supplied ID.
export function registerTools(pi: ExtensionAPI, authorize: (signal?: AbortSignal) => Promise<Connection>): void {
  let selected: string | undefined;
  function resourceId(value?: string) {
    const current = value ?? selected;
    if (!current) throw new Error("Select a resource or provide resourceId");
    return current;
  }
  pi.registerTool({
    name: "lw_resources", label: "LabWeaver resources",
    description: "Discover resources and real status in this Workspace. Continue using nextCursor.",
    parameters: Type.Object({ cursor: Type.Optional(Type.String()), limit: Type.Optional(Type.Integer({ minimum: 1, maximum: 200 })) }),
    async execute(_call, params, signal) {
      const api = await authorize(signal);
      const value = await api.get("/api/v1/resources", signal, {
        cursor: params.cursor, limit: params.limit, projectId: api.projectId, ownerId: api.workspaceId,
      });
      if (!Value.Check(page, value) || !value.items.every(item => bound(api, item))) mismatch();
      return result(value);
    },
  });
  pi.registerTool({
    name: "lw_select_resource", label: "Select resource",
    description: "Select a Workspace resource for subsequent status, task and artifact operations.",
    parameters: Type.Object({ resourceId: id }),
    async execute(_call, params, signal) {
      const value = await resource(await authorize(signal), params.resourceId, signal);
      selected = value.resourceId;
      return result(value);
    },
  });
  pi.registerTool({
    name: "lw_resource_get", label: "Resource status",
    description: "Read authoritative Resource status; unknown remains unknown.",
    parameters: Type.Object({ resourceId: optionalId }),
    async execute(_call, params, signal) {
      return result(await resource(await authorize(signal), resourceId(params.resourceId), signal));
    },
  });
  pi.registerTool({
    name: "lw_task_images", label: "Task images",
    description: "Find ready container image IDs visible to the bound project for a batch Task.",
    parameters: Type.Object({}),
    async execute(_call, _params, signal) {
      const api = await authorize(signal);
      const value = await api.get("/api/v1/images", signal, { projectId: api.projectId, kind: "container" });
      if (!Value.Check(images, value) || value.items.some(item => item.projectId && item.projectId !== api.projectId)) mismatch();
      return result(value);
    },
  });
  pi.registerTool({
    name: "lw_task_create", label: "Create task",
    description: "Create a Workspace Task. Batch uses a ready imageId and argv; build uses imageName and a Containerfile input. Follow the returned Workspace operation for the new resourceId.",
    parameters: taskParameters,
    async execute(call, params, signal, _onUpdate, ctx) {
      const api = await authorize(signal);
      await resource(api, resourceId(params.resourceId), signal);
      const spec: TaskResourceSpec = params.spec;
      for (const input of new Set(spec.inputArtifacts?.map(item => item.artifactId))) {
        await sourceArtifact(api, input, signal);
      }
      const key = mutationKey(ctx.sessionManager.getSessionId(), call, "task_create");
      const body: WorkspaceTemplateResource = {
        name: `task-${key.slice(3, 23)}`, kind: "task", spec, dependsOn: [], deletePolicy: "delete", guestSupportsVirtiofs: false,
      };
      return result(await api.post(`/api/v1/workspaces/${api.workspaceId}/resources`, key, signal, body));
    },
  });
  pi.registerTool({
    name: "lw_task_get", label: "Task status", description: "Read a Workspace Task's real Job and queue state.",
    parameters: Type.Object({ taskId: id }),
    async execute(_call, params, signal) {
      const task = await resource(await authorize(signal), params.taskId, signal);
      if (task.kind !== "task") mismatch();
      return result(task);
    },
  });
  pi.registerTool({
    name: "lw_task_cancel", label: "Cancel task", description: "Cancel this Workspace's Task through the explicit cancellation route.",
    parameters: Type.Object({ taskId: id }),
    async execute(call, params, signal, _onUpdate, ctx) {
      const api = await authorize(signal);
      const task = await resource(api, params.taskId, signal);
      if (task.kind !== "task") mismatch();
      const key = mutationKey(ctx.sessionManager.getSessionId(), call, "task_cancel");
      return result(await api.post(`/api/v1/workspaces/${api.workspaceId}/resources/${task.resourceId}/cancel`, key, signal));
    },
  });
  pi.registerTool({
    name: "lw_artifact_get", label: "Artifact metadata",
    description: "Read Workspace artifact metadata and stable authenticated download URL.",
    parameters: Type.Object({ artifactId: id }),
    async execute(_call, params, signal) {
      return result(await sourceArtifact(await authorize(signal), params.artifactId, signal));
    },
  });
  pi.registerTool({
    name: "lw_artifact_publish", label: "Publish artifact",
    description: "Freeze selected workspace paths through the Resource artifact authority.",
    parameters: Type.Object({ resourceId: optionalId, paths: Type.Array(Type.String(), { minItems: 1 }), retentionSeconds: Type.Optional(Type.Integer({ minimum: 1 })) }),
    async execute(call, params, signal, _onUpdate, ctx) {
      const api = await authorize(signal);
      const target = await resource(api, resourceId(params.resourceId), signal);
      const key = mutationKey(ctx.sessionManager.getSessionId(), call, "artifact_publish");
      return result(await api.post(`/api/v1/resources/${target.resourceId}/artifacts`, key, signal, {
        paths: params.paths, retentionSeconds: params.retentionSeconds,
      }));
    },
  });
  pi.registerTool({
    name: "lw_endpoints", label: "Resource endpoints",
    description: "Read native endpoint configuration and observed conditions; does not create unverified connections.",
    parameters: Type.Object({ resourceId: optionalId }),
    async execute(_call, params, signal) {
      const value = await resource(await authorize(signal), resourceId(params.resourceId), signal);
      return result({ resourceId: value.resourceId, nativeConfig: value.nativeConfig, conditions: value.conditions, lastObservedAt: value.lastObservedAt });
    },
  });
  pi.registerTool({
    name: "lw_operation_get", label: "Operation status",
    description: "Follow Resource or Workspace operation status and discover stable resource IDs; does not submit another action.",
    parameters: Type.Object({ service: Type.Union([Type.Literal("resources"), Type.Literal("workspaces")]), operationId: id }),
    async execute(_call, params, signal) {
      const api = await authorize(signal);
      if (!Value.Check(id, params.operationId)) mismatch();
      const service = params.service === "workspaces" ? "workspaces" : "resources";
      const value = await api.get(`/api/v1/${service}/operations/${params.operationId}`, signal);
      if (service === "workspaces") {
        if (!Value.Check(workspaceOperation, value) || value.operationId !== params.operationId || value.workspaceId !== api.workspaceId) mismatch();
      } else {
        if (!Value.Check(resourceOperation, value) || value.operationId !== params.operationId || value.projectId !== api.projectId) mismatch();
        await resource(api, value.resourceId, signal);
      }
      return result(value);
    },
  });
}

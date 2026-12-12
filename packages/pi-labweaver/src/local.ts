// Explicit entry point for the user's local pi. Never auto-loaded by the Agent image.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { existsSync } from "node:fs";
import { isAbsolute } from "node:path";
import { Type, type Static } from "typebox";
import { Value } from "typebox/value";
import { registerTools } from "./tools.js";
import { connect, privateFile, uuidPattern } from "./transport.js";

const id = Type.String({ pattern: uuidPattern });
const localConfig = Type.Object({
  baseUrl: Type.String(), projectId: id, workspaceId: id, tokenFile: Type.String(),
}, { additionalProperties: false });
type LocalConfig = Static<typeof localConfig>;
const workspace = Type.Object({ id, projectId: id, piEnabled: Type.Boolean(), status: Type.String() });

async function configuration(): Promise<LocalConfig> {
  if (process.env.LW_PI_AGENT === "true" || existsSync("/opt/labweaver/bin/lw-runtime")
      || process.env.PI_CODING_AGENT_DIR === "/var/lib/labweaver/pi-config") {
    throw new Error("LabWeaver local credentials are unavailable in managed runtimes");
  }
  const path = process.env.LABWEAVER_PI_LOCAL_CONFIG;
  if (!path) throw new Error("LabWeaver local authorization requires LABWEAVER_PI_LOCAL_CONFIG");
  try {
    const config: unknown = JSON.parse(await privateFile(path));
    Value.Assert(localConfig, config);
    const portal = new URL(config.baseUrl);
    if (portal.protocol !== "https:" || ![portal.origin, `${portal.origin}/`].includes(config.baseUrl)
        || !isAbsolute(config.tokenFile)) throw new Error("Invalid portal or token file");
    return { ...config, baseUrl: portal.origin };
  } catch {
    throw new Error("LabWeaver local configuration requires a private 0600 file with an HTTPS portal origin, projectId, workspaceId and absolute tokenFile");
  }
}

async function personalToken(path: string): Promise<string> {
  try {
    const token = (await privateFile(path)).replace(/\r?\n$/, "");
    if (/^lwpat_[A-Za-z0-9_-]+$/.test(token)) return token;
  } catch {
    // Do not expose paths, file contents or parser diagnostics to the model.
  }
  throw new Error("LabWeaver local authorization requires one personal access token in an owner-only 0600 regular file");
}

export default function local(pi: ExtensionAPI): void {
  // Pin the portal and Workspace for this process; re-read the PAT per tool so
  // removal or rotation takes effect without restarting the model session.
  let binding: Promise<LocalConfig> | undefined;
  registerTools(pi, async signal => {
    const config = await (binding ??= configuration());
    const api = connect(config, await personalToken(config.tokenFile));
    const value = await api.get(`/api/v1/workspaces/${config.workspaceId}`, signal);
    if (!Value.Check(workspace, value) || value.id !== config.workspaceId || value.projectId !== config.projectId) {
      throw new Error("LabWeaver local Workspace binding mismatch");
    }
    if (!value.piEnabled || value.status !== "ready") {
      throw new Error("LabWeaver requires a ready Workspace with pi enabled");
    }
    return api;
  });
}

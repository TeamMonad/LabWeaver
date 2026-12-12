// Managed Agent entry only. No user PAT, local CLI configuration or model key.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { Type, type Static } from "typebox";
import { Value } from "typebox/value";
import { registerTools } from "./tools.js";
import { connect, privateFile, uuidPattern } from "./transport.js";

interface Token { value: string; expires: number }
const required = Type.String({ minLength: 1 });
const id = Type.String({ pattern: uuidPattern });
const credentialsSchema = Type.Object({
  issuer: required, clientId: required, clientSecret: required, baseUrl: required,
  projectId: id, workspaceId: id,
}, { additionalProperties: false });
type Credentials = Static<typeof credentialsSchema>;
const discoverySchema = Type.Object({ issuer: required, token_endpoint: required });
const tokenSchema = Type.Object({ access_token: required, expires_in: Type.Number({ minimum: 1 }), token_type: required });

async function credentials(): Promise<Credentials> {
  const dir = process.env.PI_CODING_AGENT_DIR ?? join(process.env.HOME ?? "", ".pi/agent");
  try {
    const value: unknown = JSON.parse(await privateFile(join(dir, "labweaver.json")));
    Value.Assert(credentialsSchema, value);
    for (const endpoint of [value.issuer, value.baseUrl]) {
      const url = new URL(endpoint);
      if (url.protocol !== "https:" || url.username || url.password || url.search || url.hash) throw new Error("Invalid origin");
    }
    return value;
  } catch {
    throw new Error("LabWeaver private Agent credential configuration is invalid");
  }
}

async function refresh(config: Credentials): Promise<Token> {
  try {
    const discovery = await fetch(`${config.issuer.replace(/\/$/, "")}/.well-known/openid-configuration`, {
      signal: AbortSignal.timeout(15000), redirect: "error",
    });
    if (!discovery.ok) throw new Error("LabWeaver OIDC discovery failed");
    const metadata: unknown = await discovery.json();
    Value.Assert(discoverySchema, metadata);
    const endpoint = new URL(metadata.token_endpoint);
    if (metadata.issuer !== config.issuer || endpoint.origin !== new URL(config.issuer).origin
        || endpoint.username || endpoint.password || endpoint.protocol !== "https:") {
      throw new Error("LabWeaver OIDC issuer/token endpoint mismatch");
    }
    const response = await fetch(endpoint, {
      method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({
        grant_type: "client_credentials", client_id: config.clientId,
        client_secret: config.clientSecret, audience: "labweaver-api",
      }),
      signal: AbortSignal.timeout(15000), redirect: "error",
    });
    if (!response.ok) throw new Error(`LabWeaver service identity rejected (${response.status})`);
    const value: unknown = await response.json();
    Value.Assert(tokenSchema, value);
    if (value.token_type.toLowerCase() !== "bearer" || !Number.isFinite(value.expires_in)) {
      throw new Error("LabWeaver token response is invalid");
    }
    return { value: value.access_token, expires: Date.now() + value.expires_in * 1000 };
  } catch (error) {
    if (error instanceof Error && error.message.startsWith("LabWeaver ")) throw error;
    throw new Error("LabWeaver service identity authentication failed");
  }
}

export default function extension(pi: ExtensionAPI): void {
  let cache: { binding: string; token?: Token; refreshing?: Promise<Token> } | undefined;
  registerTools(pi, async () => {
    const config = await credentials();
    // Rotation can race an in-flight refresh. Never reuse either the promise
    // or its bearer for a different origin, identity or Workspace.
    const binding = createHash("sha256").update(JSON.stringify(config)).digest("hex");
    if (cache?.binding !== binding) cache = { binding };
    const current = cache;
    if (!current.token || current.token.expires <= Date.now() + 30000) {
      current.refreshing ??= refresh(config);
      try { current.token = await current.refreshing; } finally { current.refreshing = undefined; }
    }
    return connect(config, current.token.value, () => { current.token = undefined; });
  });
}

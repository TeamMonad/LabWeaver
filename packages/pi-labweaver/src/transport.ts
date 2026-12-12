import { createClient } from "@labweaver/client-sdk/client";
import { constants } from "node:fs";
import { open, realpath } from "node:fs/promises";
import { Agent } from "node:https";
import { isAbsolute, normalize } from "node:path";

export interface Binding {
  baseUrl: string;
  projectId: string;
  workspaceId: string;
}

export const uuidPattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$";

// Check the descriptor we read, not just a pathname that could be replaced.
export async function privateFile(path: string): Promise<string> {
  if (!isAbsolute(path) || await realpath(path) !== normalize(path)) throw new Error("Invalid private file path");
  const handle = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const metadata = await handle.stat();
    if (!metadata.isFile() || metadata.nlink !== 1 || metadata.uid !== process.getuid?.()
        || (metadata.mode & 0o777) !== 0o600 || metadata.size > 65536) {
      throw new Error("Expected an owner-only regular file");
    }
    return await handle.readFile("utf8");
  } finally {
    await handle.close();
  }
}

const httpsAgent = new Agent({ rejectUnauthorized: true, keepAlive: true });

export interface Connection {
  projectId: string;
  workspaceId: string;
  get(path: string, signal?: AbortSignal, query?: Record<string, unknown>): Promise<unknown>;
  post(path: string, key: string, signal?: AbortSignal, body?: unknown): Promise<unknown>;
}

export function connect(binding: Binding, bearer: string, unauthorized?: () => void): Connection {
  const client = createClient({
    baseURL: binding.baseUrl, proxy: false, maxRedirects: 0, timeout: 15000, httpsAgent,
  });
  async function request(method: "GET" | "POST", path: string, signal?: AbortSignal,
                         query?: Record<string, unknown>, body?: unknown, key?: string): Promise<unknown> {
    try {
      const response = await client.request({
        method, url: path, body, query, signal, throwOnError: true,
        headers: { Authorization: `Bearer ${bearer}`, ...(key ? { "Idempotency-Key": key } : {}) },
      });
      return response.data;
    } catch (error) {
      // Axios request/config and server error bodies must not reach pi's
      // model context, session history, stderr or extension diagnostics.
      if (typeof error === "object" && error !== null && "response" in error
          && typeof error.response === "object" && error.response !== null) {
        const response = error.response;
        if ("status" in response && typeof response.status === "number") {
          if (response.status === 401) unauthorized?.();
          const data = "data" in response ? response.data : null;
          const code = data && typeof data === "object" && "diagnosticCode" in data ? data.diagnosticCode : null;
          const safe = typeof code === "string" && /^[a-z_]{2,64}$/.test(code) && !code.startsWith("lwpat_");
          throw new Error(`LabWeaver ${response.status}: ${safe ? code : "request_failed"}`);
        }
      }
      throw new Error("LabWeaver HTTPS transport failed");
    }
  }
  return {
    projectId: binding.projectId,
    workspaceId: binding.workspaceId,
    get: (path: string, signal?: AbortSignal, query?: Record<string, unknown>) => request("GET", path, signal, query),
    post: (path: string, key: string, signal?: AbortSignal, body?: unknown) => request("POST", path, signal, undefined, body, key),
  };
}

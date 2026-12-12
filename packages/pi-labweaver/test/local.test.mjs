import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { chmod, mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

// Exercise the registered native tools, without a model turn, network calls,
// credentials from a developer's home directory or a simulated business API.
test("native pi rejects absent or unsafe local authorization before contacting a portal", async t => {
  const root = await mkdtemp(join(tmpdir(), "lw-pi-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const agentDir = join(root, "agent");
  await mkdir(agentDir, { mode: 0o700 });
  const env = { HOME: root, PI_CODING_AGENT_DIR: agentDir, PI_OFFLINE: "1", LABWEAVER_PI_LOCAL_CONFIG: undefined, LW_PI_AGENT: undefined };
  for (const [name, value] of Object.entries(env)) {
    const previous = process.env[name];
    t.after(() => { if (previous === undefined) delete process.env[name]; else process.env[name] = previous; });
    if (value === undefined) delete process.env[name]; else process.env[name] = value;
  }
  const { DefaultResourceLoader, createAgentSession, SessionManager } = await import("@earendil-works/pi-coding-agent");
  async function rejected(entry, expected) {
    const loader = new DefaultResourceLoader({
      cwd: root, agentDir, noExtensions: true, noContextFiles: true,
      additionalExtensionPaths: [resolve(import.meta.dirname, "../dist", entry)],
    });
    await loader.reload();
    const { session, extensionsResult } = await createAgentSession({
      cwd: root, agentDir, resourceLoader: loader, sessionManager: SessionManager.inMemory(root), noTools: "builtin",
    });
    try {
      assert.deepEqual(extensionsResult.errors, []);
      const tool = session.agent.state.tools.find(tool => tool.name === "lw_resources");
      assert.ok(tool);
      await assert.rejects(tool.execute("unauthorized", {}), error => {
        assert.match(error.message, expected);
        assert.ok(!error.message.includes(root));
        assert.ok(!error.message.includes("non-credential-content"));
        return true;
      });
    } finally {
      await session.dispose();
    }
  }
  await rejected("local.js", /requires LABWEAVER_PI_LOCAL_CONFIG/);
  const config = join(root, "local.json");
  const tokenFile = join(root, "personal.pat");
  const binding = { projectId: randomUUID(), workspaceId: randomUUID(), tokenFile, baseUrl: "https://portal.invalid" };
  process.env.LABWEAVER_PI_LOCAL_CONFIG = config;
  const configure = (fields = {}) => writeFile(config, JSON.stringify({ ...binding, ...fields }), { mode: 0o600 });
  for (const baseUrl of ["http://portal.invalid", "https://portal.invalid/api", "https://user@portal.invalid"]) {
    await configure({ baseUrl });
    await rejected("local.js", /HTTPS portal origin/);
  }
  await configure();
  await chmod(config, 0o644);
  await rejected("local.js", /private 0600 file/);
  await chmod(config, 0o600);
  await writeFile(tokenFile, "non-credential-content", { mode: 0o600 });
  await rejected("local.js", /personal access token/);
  const link = join(root, "linked-config");
  await symlink(config, link);
  process.env.LABWEAVER_PI_LOCAL_CONFIG = link;
  await rejected("local.js", /private 0600 file/);
  process.env.LABWEAVER_PI_LOCAL_CONFIG = config;
  // An explicit local binding must never substitute for an Agent service identity.
  await rejected("index.js", /private Agent credential/);
  process.env.LW_PI_AGENT = "true";
  await rejected("local.js", /unavailable in managed runtimes/);
});

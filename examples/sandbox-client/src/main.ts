#!/usr/bin/env node
import { client } from '@labweaver/client-sdk/client.gen';
import { createReadStream, createWriteStream } from 'node:fs';
import { lstat, readFile, stat } from 'node:fs/promises';
import { pipeline } from 'node:stream/promises';
import { Readable } from 'node:stream';
import { createHash, randomUUID } from 'node:crypto';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { constants } from 'node:os';
import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { login, logout, accessToken, credentialSource } from './oauth.js';
import { required, resolveSshTarget, resolveDevicesCommand, formatDeviceTable, isHelpRequest, buildProxyCommand, formatSshConfig, CLI_USAGE } from './commands.js';

type Json = Record<string, unknown>;
// Flags that may repeat; every other flag takes exactly one value.
const REPEATABLE: Record<string, true> = { env: true, 'secret-env': true, input: true, 'output-path': true, interface: true, 'ssh-key-file': true };
const input = process.argv.slice(2);
const wantsHelp = isHelpRequest(input);
const words: string[] = []; const flags = new Map<string, string>(); const lists = new Map<string, string[]>(); let argv: string[] = [];
if (!wantsHelp) {
  for (let n = 0; n < input.length; n++) {
    const value = input[n];
    if (value === '--') { argv = input.slice(n + 1); break; }
    if (value.startsWith('--')) {
      const key = value.slice(2);
      if (key === 'wait' || key === 'start' || key === 'gpu-passthrough' || key === 'json') { flags.set(key, 'true'); continue; }
      const next = input[++n]; if (next === undefined || next.startsWith('--')) throw new Error(`--${key} requires a value`);
      if (REPEATABLE[key]) lists.set(key, [...(lists.get(key) ?? []), next]); else flags.set(key, next);
    }
    else words.push(value);
  }
}
function duration(name: string): number | undefined { const value = flags.get(name); if (value === undefined) return undefined; const result = Number(value); if (!Number.isInteger(result) || result < 1) throw new Error(`--${name} must be a positive integer`); return result; }
function pair(flag: string, value: string): [string, string] { const at = value.indexOf('='); if (at < 1) throw new Error(`--${flag} expects NAME=VALUE`); return [value.slice(0, at), value.slice(at + 1)]; }
// --secret-env NAME=@FILE only: secret values never appear in argv, shell history or process listings.
async function secretEnv(): Promise<Record<string, string>> {
  const result: Record<string, string> = {};
  for (const value of lists.get('secret-env') ?? []) {
    const [name, source] = pair('secret-env', value);
    if (!source.startsWith('@') || source.length < 2) throw new Error('--secret-env expects NAME=@FILE; literal secret values are refused');
    result[name] = (await readFile(source.slice(1), 'utf8')).replace(/\r?\n$/, '');
  }
  return result;
}
const base = process.env.LABWEAVER_BASE_URL;
async function request(method: 'get' | 'post' | 'delete' | 'put', url: string, body?: unknown, query?: Json, headers?: Record<string, string>): Promise<unknown> {
  const authorization = headers?.Authorization ?? `Bearer ${await accessToken()}`;
  const response = await client.request<unknown, unknown, true>({ method: ({ get: 'GET', post: 'POST', delete: 'DELETE', put: 'PUT' } as const)[method], url, body, query, throwOnError: true, headers: { ...(method === 'get' ? {} : { 'Idempotency-Key': flags.get('idempotency-key') || randomUUID() }), ...headers, Authorization: authorization } });
  return response.data;
}
// Commands that own stdout (tunnel bytes, ssh) return this instead of a JSON result.
const streamed = Symbol('streamed');
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
// Gateway close codes for /connect/tunnels; 1006 is a failed upgrade or dropped connection, 1008 a rejected control message, 1011 the VM's tunnel port unreachable upstream.
const CLOSE_CODES: Record<number, string> = { 4401: 'tunnel_unauthenticated', 4403: 'tunnel_forbidden', 4404: 'tunnel_gone', 1006: 'tunnel_connect_failed', 1008: 'tunnel_protocol_error', 1011: 'tunnel_upstream_unavailable' };
const HIGH_WATER = 1 << 20;
class TunnelError extends Error { constructor(readonly diagnosticCode: string, message: string, readonly closeCode?: number) { super(message); } }
const closed = (code: number) => new TunnelError(CLOSE_CODES[code] ?? 'tunnel_closed', `Tunnel closed with WebSocket code ${code}`, code);
// Milliseconds until 60% of the token's lifetime (exp - iat) has passed. The payload is decoded without verification, only for timing.
function refreshDelay(token: string): number {
  let claims: { iat?: unknown; exp?: unknown } | null;
  try { claims = JSON.parse(Buffer.from(token.split('.')[1] ?? '', 'base64url').toString('utf8')) as typeof claims; } catch { throw new Error('Access token is not a JWT; cannot schedule tunnel token refresh'); }
  const iat = claims?.iat; const exp = claims?.exp;
  if (typeof iat !== 'number' || typeof exp !== 'number' || exp <= iat) throw new Error('Access token lacks numeric iat/exp; cannot schedule tunnel token refresh');
  return Math.min(Math.max((iat + 0.6 * (exp - iat)) * 1000 - Date.now(), 1000), 2 ** 31 - 1);
}
function resourceId(value: string | undefined): string { const result = required('resource ID', value); if (!UUID.test(result)) throw new Error('resource ID must be a UUID'); return result; }
async function tunnel(target: URL, id: string): Promise<typeof streamed> {
  if (typeof WebSocket !== 'function') throw new Error('lw vm tunnel requires Node.js 22 or newer (global WebSocket)');
  // One token for both steps: Resource binds the ticket to the actor that requested it.
  // A personal access token is opaque and long-lived; the Gateway reauthorizes the same secret, so it is never refreshed.
  const refreshing = credentialSource().kind !== 'personal-token';
  const token = await accessToken(); let wait = refreshing ? refreshDelay(token) : 0;
  const authorization = `Bearer ${token}`;
  const grant = await request('post', `/api/v1/resources/${id}/tunnels`, { port: 22 }, undefined, { Authorization: authorization }) as Json;
  if (typeof grant.tunnelId !== 'string' || typeof grant.ticket !== 'string') throw new Error('Tunnel response lacks tunnelId or ticket');
  const url = new URL(`/connect/tunnels/${encodeURIComponent(grant.tunnelId)}`, target.origin); url.protocol = 'wss:';
  // tsconfig's default lib includes DOM, whose WebSocket type lacks Node's (undici) `headers` init option.
  const NodeWebSocket = WebSocket as unknown as new (url: URL, init: { headers: Record<string, string> }) => WebSocket;
  const socket = new NodeWebSocket(url, { headers: { Authorization: authorization, 'X-Labweaver-Tunnel-Ticket': grant.ticket } });
  socket.binaryType = 'arraybuffer';
  const stdin = process.stdin; let refresh: NodeJS.Timeout | undefined;
  return new Promise<typeof streamed>((resolve, reject) => {
    // Contract amendment 1: the Gateway reauthorizes with the newest token, sent as a text control frame.
    const schedule = (ms: number) => {
      refresh = setTimeout(() => void (async () => {
        let next: string;
        try { next = await accessToken(true); wait = refreshDelay(next); }
        catch (error) {
          // JSON.parse messages quote their input, which may be credential material.
          reject(new TunnelError('tunnel_token_refresh_failed', `Token refresh failed: ${error instanceof SyntaxError ? 'malformed token or credential response' : (error as Error).message}`));
          socket.close(1000); return;
        }
        if (socket.readyState !== WebSocket.OPEN) return;
        socket.send(JSON.stringify({ type: 'token', token: next })); schedule(wait);
      })(), ms);
    };
    socket.addEventListener('open', () => { if (refreshing) schedule(wait); stdin.on('data', (chunk: Buffer) => {
      if (socket.readyState !== WebSocket.OPEN) return;
      socket.send(chunk);
      if (socket.bufferedAmount > HIGH_WATER) {
        stdin.pause();
        void (async () => { while (socket.readyState === WebSocket.OPEN && socket.bufferedAmount > HIGH_WATER / 2) await delay(5); stdin.resume(); })();
      }
    }); }, { once: true });
    // WebSocket has no half-close: stdin EOF stops sending, and the tunnel ends when the server closes (sshd disconnect) or ssh kills this proxy.
    socket.addEventListener('message', (event) => {
      if (typeof event.data === 'string') { reject(new TunnelError('tunnel_protocol_error', 'Unexpected text frame from server')); socket.close(1000); return; }
      process.stdout.write(Buffer.from(event.data as ArrayBuffer));
    });
    socket.addEventListener('close', (event) => { if (event.code === 1000) resolve(streamed); else reject(closed(event.code)); });
    // A rejected upgrade (HTTP 401/403/404) fires only `error`, without `close`; the API exposes no HTTP status.
    socket.addEventListener('error', () => reject(closed(1006)));
    process.stdout.on('error', (error) => { reject(error); socket.close(1000); });
  }).finally(() => { clearTimeout(refresh); stdin.destroy(); });
}
// `lw vm ssh ID -- ...` forwards everything after `--` to ssh. Options must come
// before the destination and a remote command after it, so split the tokens: short
// options (with their separate or attached values) stay options, and the first bare
// token starts the remote command.
function sshInvocation(passthrough: string[]): { options: string[]; command: string[] } {
  const valueOptions = new Set(['-B', '-b', '-c', '-D', '-E', '-e', '-F', '-I', '-i', '-J', '-L', '-l', '-m', '-O', '-o', '-p', '-Q', '-R', '-S', '-W', '-w']);
  const options: string[] = [];
  let index = 0;
  while (index < passthrough.length) {
    const token = passthrough[index];
    if (token === '--') { index += 1; break; }
    if (!token.startsWith('-') || token === '-') break;
    options.push(token);
    index += 1;
    if (valueOptions.has(token) && index < passthrough.length) { options.push(passthrough[index]); index += 1; }
  }
  return { options, command: passthrough.slice(index) }
}
async function ssh(id: string): Promise<typeof streamed> {
  // OpenSSH expands %-tokens and runs ProxyCommand via /bin/sh on POSIX or CreateProcessW on Windows.
  const proxy = buildProxyCommand(process.execPath, fileURLToPath(import.meta.url), id);
  const host = `lw-${id}`;
  const { options, command } = sshInvocation(argv);
  return interactive('ssh', ['-o', `ProxyCommand=${proxy}`, '-o', `HostKeyAlias=${host}`, ...options, host, ...command]);
}
async function interactive(program: string, args: string[], env = process.env): Promise<typeof streamed> {
  const child = spawn(program, args, { stdio: 'inherit', env });
  const ignore = () => {}; process.on('SIGINT', ignore);
  try {
    const [code, signal] = await once(child, 'exit') as [number | null, NodeJS.Signals | null];
    process.exitCode = code ?? 128 + (signal ? constants.signals[signal] : 0);
  } finally { process.off('SIGINT', ignore); }
  return streamed;
}
async function localPi(): Promise<typeof streamed> {
  // The user owns the model configuration. Do not accept provider secrets,
  // alternate extensions or arbitrary pi subcommands on this entry point.
  if (words.length !== 1 || argv.length || lists.size || [...flags.keys()].some(k => k !== 'config' && k !== 'json')) {
    throw new Error('Use lw pi --config FILE [--json]; send a one-shot prompt on stdin');
  }
  const config = resolve(required('--config', flags.get('config')));
  const file = await lstat(config);
  if (!file.isFile() || file.nlink !== 1 || (file.mode & 0o777) !== 0o600 || file.uid !== process.getuid?.()) {
    throw new Error('Use an owner-only pi configuration file (chmod 600)');
  }
  const env: NodeJS.ProcessEnv = { ...process.env, LABWEAVER_PI_LOCAL_CONFIG: config };
  delete env.LABWEAVER_TOKEN;
  delete env.LABWEAVER_CREDENTIALS_FILE;
  const extension = fileURLToPath(new URL('./pi-labweaver.mjs', import.meta.url));
  return interactive('pi', [
    '--provider', 'qengine', '--model', 'qwen4-35b-a3b',
    '--no-approve', '--no-extensions', '--no-mcp', '--no-builtin-tools', '--no-context-files',
    '--no-prompt-templates', '--no-skills', '--no-themes', '--no-session', '--extension', extension,
    ...(flags.has('json') ? ['--mode', 'json', '--print'] : []),
  ], env);
}
async function waitSandbox(value: Json): Promise<Json> {
  if (!flags.has('wait')) return value;
  const end = Date.now() + (duration('wait-timeout') || 600) * 1000;
  while (value.status === 'creating' && Date.now() < end) { await delay(1000); value = await request('get', String(value.statusUrl)) as Json; }
  return value;
}
// Polls an accepted operation's statusUrl until it is terminal or --wait-timeout elapses.
async function waitOperation(operation: Json): Promise<Json> {
  if (!flags.has('wait')) return operation;
  const end = Date.now() + (duration('wait-timeout') || 600) * 1000; let status: Json = operation;
  while (Date.now() < end) { status = await request('get', String(operation.statusUrl)) as Json; if (['succeeded', 'failed', 'cancelled'].includes(String(status.status))) return status; await delay(1000); }
  return status;
}
// --cluster, or the only cluster the caller can see.
async function cluster(): Promise<string> {
  const explicit = flags.get('cluster'); if (explicit) return explicit;
  const page = await request('get', '/api/v1/clusters') as { items?: { id?: string }[] };
  if (page.items?.length !== 1 || !page.items[0].id) throw new Error('--cluster is required when more than one cluster is visible');
  return page.items[0].id;
}
// Project-owned Resource creation (VM, Task); --spec FILE supplies the full native spec instead of flags.
async function createResource(kind: 'vm' | 'task', spec: () => Json): Promise<Json> {
  const project = required('--project', flags.get('project'));
  const specFile = flags.get('spec');
  const body = { projectId: project, clusterId: await cluster(), owner: { projectId: project, ownerService: 'project', ownerId: project }, kind, spec: specFile ? JSON.parse(await readFile(specFile, 'utf8')) as Json : spec() };
  return waitOperation(await request('post', '/api/v1/resources', body) as Json);
}
async function executionWait(sandbox: string, value: Json): Promise<Json> {
  if (!flags.has('wait')) return value;
  const end = Date.now() + (duration('wait-timeout') || 3700) * 1000;
  while (['queued', 'running'].includes(String(value.state)) && Date.now() < end) { await delay(500); value = await request('get', `/api/v1/sandboxes/${sandbox}/executions/${String(value.executionId)}`) as Json; }
  return value;
}
async function main(): Promise<unknown> {
  if (wantsHelp) { process.stdout.write(CLI_USAGE); return streamed; }
  if (words[0] === 'ssh-config') {
    const id = resourceId(words[1]);
    process.stdout.write(`${formatSshConfig(id, process.execPath, fileURLToPath(import.meta.url), flags.get('user'))}\n`);
    return streamed;
  }
  if (words[0] === 'login') { await login(); return { loggedIn: true }; }
  if (words[0] === 'logout') { await logout(); return { loggedOut: true }; }
  if (words[0] === 'pi') return localPi();
  const target = new URL(required('LABWEAVER_BASE_URL', base)); if (target.protocol !== 'https:' || target.username || target.password) throw new Error('LABWEAVER_BASE_URL must be HTTPS without credentials');
  client.setConfig({ baseURL: target.origin });
  const [group, action, id, path] = words;
  // Top-level `lw ssh <id>` is identical to `lw vm ssh <id>`; both drive the same resource tunnel.
  if (group === 'ssh') return ssh(resourceId(resolveSshTarget(group, action, id)));
  if (group === 'sandbox') {
    if (action === 'create') return waitSandbox(await request('post', '/api/v1/sandboxes', { externalSessionId: flags.get('external-session') || `cli:${randomUUID()}`, projectId: flags.get('project'), clusterId: flags.get('cluster'), profile: flags.get('profile') || 'ubuntu-24.04', idleTimeoutSeconds: duration('idle'), maxLifetimeSeconds: duration('max-lifetime'), env: Object.fromEntries((lists.get('env') ?? []).map((value) => pair('env', value))), secretEnv: await secretEnv() }, { waitSeconds: flags.has('wait') ? 60 : 0 }) as Json);
    if (action === 'list') return request('get', '/api/v1/sandboxes', undefined, { cursor: flags.get('cursor'), limit: duration('limit') });
    const endpoint = `/api/v1/sandboxes/${required('sandbox ID', id)}`;
    if (action === 'get') return request('get', endpoint);
    if (action === 'renew') return request('post', `${endpoint}/renew`, { idleTimeoutSeconds: duration('idle') });
    if (action === 'delete') return waitOperation(await request('delete', endpoint) as Json);
  }
  if (group === 'exec') {
    const sandbox = required('--sandbox', flags.get('sandbox')); const endpoint = `/api/v1/sandboxes/${sandbox}/executions`;
    if (action === 'get') return request('get', `${endpoint}/${required('execution ID', id)}`);
    if (action === 'cancel') return request('post', `${endpoint}/${required('execution ID', id)}/cancel`, {});
    if (action !== undefined && action !== 'run') throw new Error('Use lw exec [run|get|cancel] --sandbox ID [--shell SCRIPT | -- ARGV...]');
    const shell = flags.get('shell'); if ((shell === undefined) === (argv.length === 0)) throw new Error('Specify --shell or -- ARGV, not both');
    return executionWait(sandbox, await request('post', endpoint, { argv: argv.length ? argv : undefined, shell, cwd: flags.get('cwd') || '/workspace', timeoutSeconds: duration('timeout') || 120 }, { waitSeconds: flags.has('wait') ? 60 : 0 }) as Json);
  }
  if (group === 'files') {
    const endpoint = `/api/v1/sandboxes/${required('sandbox ID', id)}/files`; const remote = required('workspace path', path);
    if (action === 'list' || action === 'read') return request('get', endpoint, undefined, { path: remote, view: action === 'list' ? 'list' : 'text', cursor: flags.get('cursor'), limit: duration('limit') });
    if (action === 'put' || action === 'write') {
      const local = required('--file', flags.get('file'));
      const body = action === 'put' ? createReadStream(local) : await readFile(local, 'utf8');
      return request('put', endpoint, body, { path: remote }, { 'Content-Type': 'application/octet-stream', ...(flags.has('if-match') ? { 'If-Match': flags.get('if-match')! } : {}) });
    }
    if (action === 'get') {
      const output = required('--output', flags.get('output'));
      const response = await client.get<Readable, unknown, true>({ url: endpoint, query: { path: remote, view: 'content' }, responseType: 'stream', throwOnError: true, headers: { Authorization: `Bearer ${await accessToken()}` } });
      await pipeline(response.data, createWriteStream(output, { flags: 'wx', mode: 0o600 })); return { path: remote, output };
    }
  }
  if (group === 'artifacts') {
    if (action === 'publish') { const paths = words.slice(3); if (!paths.length) throw new Error('Provide one or more workspace paths'); return request('post', `/api/v1/sandboxes/${required('sandbox ID', id)}/artifacts`, { paths, retentionSeconds: duration('retention') }); }
    const endpoint = `/api/v1/artifacts/${required('artifact ID', id)}`;
    if (action === 'get') return request('get', endpoint);
    if (action === 'download') {
      const output = required('--output', flags.get('output'));
      const response = await client.get<Readable, unknown, true>({ url: `${endpoint}/download`, responseType: 'stream', throwOnError: true, headers: { Authorization: `Bearer ${await accessToken()}` } });
      await pipeline(response.data, createWriteStream(output, { flags: 'wx', mode: 0o600 })); return { artifactId: id, output };
    }
  }
  if (group === 'vm') {
    if (action === 'tunnel') return tunnel(target, resourceId(id));
    if (action === 'ssh') return ssh(resourceId(resolveSshTarget(group, action, id)));
    if (action === 'list') return request('get', '/api/v1/resources', undefined, { kind: 'vm', projectId: flags.get('project'), cursor: flags.get('cursor'), limit: duration('limit') });
    if (action === 'create') {
      const keys = await Promise.all((lists.get('ssh-key-file') ?? []).map(async (file) => (await readFile(file, 'utf8')).trim()));
      return createResource('vm', () => ({
        imageId: required('--image', flags.get('image')), cpu: duration('cpu') || 2, memory: flags.get('memory') || '4Gi', systemDiskGiB: duration('disk') || 20,
        firmware: flags.get('firmware') || 'bios', interfaces: (lists.get('interface') ?? []).map((value) => { const [name, networkId] = pair('interface', value); return { name, networkId }; }),
        sshAuthorizedKeys: keys, gpu: flags.has('gpu-passthrough') ? { mode: 'vm_passthrough', count: 1 } : undefined,
        nodeGroup: flags.get('node-group'), egressPolicy: flags.get('egress') || 'public-web', start: flags.has('start'),
      }));
    }
    const endpoint = `/api/v1/resources/${resourceId(id)}`;
    if (action === 'get') return request('get', endpoint);
    if (action === 'start' || action === 'stop') return waitOperation(await request('post', `${endpoint}/${action}`) as Json);
    if (action === 'delete') return waitOperation(await request('delete', endpoint) as Json);
    throw new Error('Use lw vm list|create|get|start|stop|delete|tunnel|ssh. See README.md for arguments.');
  }
  if (group === 'task') {
    if (action === 'create') {
      if (!flags.has('spec') && argv.length === 0) throw new Error('Provide -- ARGV (or --spec FILE)');
      const gpu = flags.get('gpu');
      return createResource('task', () => ({
        imageId: required('--image', flags.get('image')), argv, env: Object.fromEntries((lists.get('env') ?? []).map((value) => pair('env', value))),
        cpu: flags.get('cpu') || '1', memory: flags.get('memory') || '2Gi', gpu: gpu ? { mode: gpu, count: duration('gpu-count') || 1 } : undefined,
        timeoutSeconds: duration('timeout') || 3600, inputArtifacts: (lists.get('input') ?? []).map((value) => { const [artifactId, path] = pair('input', value); return { artifactId, path }; }),
        outputPaths: lists.get('output-path') ?? [], nodeGroup: flags.get('node-group'), egressPolicy: flags.get('egress') || 'offline', class: flags.get('class') || 'batch',
      }));
    }
    const endpoint = `/api/v1/resources/${resourceId(id)}`;
    if (action === 'get') return request('get', endpoint);
    if (action === 'cancel') return waitOperation(await request('post', `${endpoint}/stop`) as Json);
    if (action === 'logs') {
      // text/plain; written verbatim, not wrapped in JSON.
      const response = await client.get<string, unknown, true>({ url: `${endpoint}/logs`, query: { tailLines: duration('tail') }, responseType: 'text', throwOnError: true, headers: { Authorization: `Bearer ${await accessToken()}` } });
      process.stdout.write(response.data); return streamed;
    }
    throw new Error('Use lw task create|get|logs|cancel. See README.md for arguments.');
  }
  if (group === 'devices') {
    const target = resolveDevicesCommand(action, id);
    if (target.action === 'list') {
      const page = await request('get', '/api/v1/me/devices') as { items?: unknown[] };
      if (flags.has('json')) return page;
      process.stdout.write(`${formatDeviceTable(page.items ?? [])}\n`);
      return streamed;
    }
    await request('delete', `/api/v1/me/devices/${encodeURIComponent(target.id)}`);
    return { deleted: true, deviceId: target.id };
  }
  if (group === 'images' && action === 'list') return request('get', '/api/v1/images', undefined, { kind: flags.get('kind'), projectId: flags.get('project') });
  if (group === 'images' && action === 'upload') {
    const file = required('--file', flags.get('file'));
    const format = required('--format', flags.get('format'));
    if (!['docker_archive', 'oci_archive', 'qcow2', 'raw'].includes(format)) throw new Error('--format is docker_archive, oci_archive, qcow2 or raw');
    const project = required('--project', flags.get('project'));
    const kind = flags.get('kind') ?? (format === 'qcow2' || format === 'raw' ? 'vm_disk' : 'container');
    if (kind !== 'container' && kind !== 'vm_disk') throw new Error('--kind is container or vm_disk');
    const name = flags.get('name') ?? file.split('/').pop()!;
    const { size } = await stat(file);
    const digest = createHash('sha256');
    for await (const chunk of createReadStream(file)) digest.update(chunk as Buffer);
    const sha256 = digest.digest('hex');
    const created = await request('post', '/api/v1/images', { name, kind, projectId: project, source: { upload: { format, sha256, sizeBytes: size } } }) as { image: { imageId: string }; upload?: { url: string; requiredHeaders: Record<string, string> } };
    if (!created.upload) throw new Error('The platform did not return an upload target; the image waits for its file');
    await client.request<unknown, unknown, true>({ method: 'PUT', url: created.upload.url, data: createReadStream(file), headers: { ...created.upload.requiredHeaders, 'Content-Type': 'application/octet-stream', 'Content-Length': String(size) }, throwOnError: true, maxBodyLength: Infinity, maxContentLength: Infinity });
    return request('post', `/api/v1/images/${created.image.imageId}/complete`);
  }
  throw new Error('Commands: login/logout; pi --config FILE [--json]; ssh RESOURCE_ID [-- ssh arguments]; sandbox create/list/get/delete/renew; files put/get/list/read/write; exec [run|get|cancel]; artifacts publish/get/download; vm list/create/get/start/stop/delete/tunnel/ssh; task create/get/logs/cancel; devices list|delete; images list|upload. See README.md for arguments.');
}
try { const value = await main(); if (value !== streamed) process.stdout.write(`${JSON.stringify(value)}\n`); }
catch (error) {
  if (error instanceof TunnelError) { process.stderr.write(`${JSON.stringify({ error: { diagnosticCode: error.diagnosticCode, detail: error.message }, closeCode: error.closeCode })}\n`); process.exitCode = 1; }
  else {
  // Never print Axios request/config objects, which contain credentials.
  const value = error as { response?: { status?: number; data?: unknown }; message?: string };
  const data = value.response?.data;
  const problem = data && typeof data === 'object' && 'diagnosticCode' in data ? data as { diagnosticCode: unknown; detail?: unknown; requestId?: unknown } : undefined;
  process.stderr.write(`${JSON.stringify({ error: problem ? { diagnosticCode: problem.diagnosticCode, detail: problem.detail, requestId: problem.requestId } : value.message || 'Request failed', status: value.response?.status })}\n`); process.exitCode = 1;
  }
}

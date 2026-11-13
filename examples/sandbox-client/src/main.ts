#!/usr/bin/env node
import { client } from '@labweaver/client-sdk/client.gen';
import { createReadStream, createWriteStream } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { pipeline } from 'node:stream/promises';
import { Readable } from 'node:stream';
import { randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';
import { login, logout, accessToken } from './oauth.js';

type Json = Record<string, unknown>;
const input = process.argv.slice(2); const words: string[] = []; const flags = new Map<string, string>(); let argv: string[] = [];
for (let n = 0; n < input.length; n++) {
  const value = input[n];
  if (value === '--') { argv = input.slice(n + 1); break; }
  if (value.startsWith('--')) { const key = value.slice(2); if (key === 'wait') flags.set(key, 'true'); else { const next = input[++n]; if (next === undefined || next.startsWith('--')) throw new Error(`--${key} requires a value`); flags.set(key, next); } }
  else words.push(value);
}
function required(name: string, value: string | undefined): string { if (!value) throw new Error(`${name} is required`); return value; }
function duration(name: string): number | undefined { const value = flags.get(name); if (value === undefined) return undefined; const result = Number(value); if (!Number.isInteger(result) || result < 1) throw new Error(`--${name} must be a positive integer`); return result; }
const base = process.env.LABWEAVER_BASE_URL;
async function request(method: 'get' | 'post' | 'delete' | 'put', url: string, body?: unknown, query?: Json, headers?: Record<string, string>): Promise<unknown> {
  const response = await client.request<unknown, unknown, true>({ method: ({ get: 'GET', post: 'POST', delete: 'DELETE', put: 'PUT' } as const)[method], url, body, query, throwOnError: true, headers: { Authorization: `Bearer ${await accessToken()}`, ...(method === 'get' ? {} : { 'Idempotency-Key': flags.get('idempotency-key') || randomUUID() }), ...headers } });
  return response.data;
}
async function waitSandbox(value: Json): Promise<Json> {
  if (!flags.has('wait')) return value;
  const end = Date.now() + (duration('wait-timeout') || 600) * 1000;
  while (value.status === 'creating' && Date.now() < end) { await delay(1000); value = await request('get', String(value.statusUrl)) as Json; }
  return value;
}
async function executionWait(sandbox: string, value: Json): Promise<Json> {
  if (!flags.has('wait')) return value;
  const end = Date.now() + (duration('wait-timeout') || 3700) * 1000;
  while (['queued', 'running'].includes(String(value.state)) && Date.now() < end) { await delay(500); value = await request('get', `/api/v1/sandboxes/${sandbox}/executions/${String(value.executionId)}`) as Json; }
  return value;
}
async function main(): Promise<unknown> {
  if (words[0] === 'login') { await login(); return { loggedIn: true }; }
  if (words[0] === 'logout') { await logout(); return { loggedOut: true }; }
  const target = new URL(required('LABWEAVER_BASE_URL', base)); if (target.protocol !== 'https:' || target.username || target.password) throw new Error('LABWEAVER_BASE_URL must be HTTPS without credentials');
  client.setConfig({ baseURL: target.origin });
  const [group, action, id, path] = words;
  if (group === 'sandbox') {
    if (action === 'create') return waitSandbox(await request('post', '/api/v1/sandboxes', { externalSessionId: flags.get('external-session') || `cli:${randomUUID()}`, projectId: flags.get('project'), clusterId: flags.get('cluster'), profile: flags.get('profile') || 'ubuntu-24.04', idleTimeoutSeconds: duration('idle'), maxLifetimeSeconds: duration('max-lifetime') }, { waitSeconds: flags.has('wait') ? 60 : 0 }) as Json);
    if (action === 'list') return request('get', '/api/v1/sandboxes', undefined, { cursor: flags.get('cursor'), limit: duration('limit') });
    const endpoint = `/api/v1/sandboxes/${required('sandbox ID', id)}`;
    if (action === 'get') return request('get', endpoint);
    if (action === 'renew') return request('post', `${endpoint}/renew`, { idleTimeoutSeconds: duration('idle') });
    if (action === 'delete') {
      const operation = await request('delete', endpoint) as Json;
      if (!flags.has('wait')) return operation;
      const end = Date.now() + (duration('wait-timeout') || 600) * 1000; let status: Json = operation;
      while (Date.now() < end) { status = await request('get', String(operation.statusUrl)) as Json; if (['succeeded', 'failed', 'cancelled'].includes(String(status.status))) return status; await delay(1000); }
      return status;
    }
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
  throw new Error('Commands: login/logout; sandbox create/list/get/delete/renew; files put/get/list/read/write; exec [run|get|cancel]; artifacts publish/get/download. See README.md for arguments.');
}
try { const value = await main(); process.stdout.write(`${JSON.stringify(value)}\n`); }
catch (error) {
  // Never print Axios request/config objects, which contain credentials.
  const value = error as { response?: { status?: number; data?: unknown }; message?: string };
  const data = value.response?.data;
  const problem = data && typeof data === 'object' && 'diagnosticCode' in data ? data as { diagnosticCode: unknown; detail?: unknown; requestId?: unknown } : undefined;
  process.stderr.write(`${JSON.stringify({ error: problem ? { diagnosticCode: problem.diagnosticCode, detail: problem.detail, requestId: problem.requestId } : value.message || 'Request failed', status: value.response?.status })}\n`); process.exitCode = 1;
}

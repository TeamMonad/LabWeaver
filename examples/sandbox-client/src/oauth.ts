import { mkdir, readFile, writeFile, chmod, rename, rm, stat } from 'node:fs/promises';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';

type Tokens = { issuer: string; access_token: string; refresh_token?: string; expires_at: number };
type Discovery = { issuer: string; token_endpoint: string; device_authorization_endpoint: string };
const tokenPath = () => join(process.env.XDG_CONFIG_HOME || join(homedir(), '.config'), 'labweaver', 'tokens.json');
function https(value: string): string { const url = new URL(value); if (url.protocol !== 'https:' || url.username || url.password) throw new Error('OAuth endpoints require HTTPS without URL credentials'); return url.href; }
async function oauth(url: string, fields: Record<string, string>): Promise<Record<string, unknown>> {
  const response = await fetch(https(url), { method: 'POST', redirect: 'error', headers: { 'content-type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams(fields) });
  const body = await response.json() as Record<string, unknown>;
  if (!response.ok && !body.error) throw new Error(`OAuth HTTP ${response.status}`);
  return body;
}
async function discovery(issuer: string): Promise<Discovery> {
  const response = await fetch(`${https(issuer).replace(/\/$/, '')}/.well-known/openid-configuration`, { redirect: 'error' });
  if (!response.ok) throw new Error(`OIDC discovery HTTP ${response.status}`);
  const value = await response.json() as Discovery;
  if (value.issuer !== issuer) throw new Error('OIDC issuer mismatch');
  https(value.token_endpoint); https(value.device_authorization_endpoint); return value;
}
async function issuerConfig(): Promise<string> {
  const path = process.env.LABWEAVER_OAUTH_CONFIG;
  if (!path) throw new Error('Set LABWEAVER_OAUTH_CONFIG to a JSON file containing {issuer}');
  const config = JSON.parse(await readFile(path, 'utf8')) as { issuer: string }; https(config.issuer); return config.issuer;
}
async function save(issuer: string, result: Record<string, unknown>, previous?: Tokens): Promise<Tokens> {
  if (typeof result.access_token !== 'string' || typeof result.expires_in !== 'number' || result.token_type?.toString().toLowerCase() !== 'bearer') throw new Error(`OAuth token request failed: ${String(result.error || 'invalid token response')}`);
  const tokens: Tokens = { issuer, access_token: result.access_token, refresh_token: typeof result.refresh_token === 'string' ? result.refresh_token : previous?.refresh_token, expires_at: Date.now() + result.expires_in * 1000 };
  const path = tokenPath(); await mkdir(dirname(path), { recursive: true, mode: 0o700 }); await chmod(dirname(path), 0o700);
  const temp = `${path}.${randomUUID()}`;
  try { await writeFile(temp, JSON.stringify(tokens), { mode: 0o600, flag: 'wx' }); await rename(temp, path); } finally { await rm(temp, { force: true }); }
  return tokens;
}
export async function login(): Promise<void> {
  const issuer = await issuerConfig(); const endpoints = await discovery(issuer);
  const device = await oauth(endpoints.device_authorization_endpoint, { client_id: 'labweaver-cli', scope: 'openid offline_access' });
  if (typeof device.device_code !== 'string' || typeof device.user_code !== 'string' || typeof device.verification_uri !== 'string' || typeof device.expires_in !== 'number') throw new Error('Device authorization failed');
  process.stderr.write(`Open ${device.verification_uri} and enter code ${device.user_code}\n`);
  let interval = typeof device.interval === 'number' ? device.interval : 5; const deadline = Date.now() + device.expires_in * 1000;
  while (Date.now() < deadline) {
    await delay(interval * 1000);
    const result = await oauth(endpoints.token_endpoint, { grant_type: 'urn:ietf:params:oauth:grant-type:device_code', client_id: 'labweaver-cli', device_code: device.device_code });
    if (result.error === 'authorization_pending') continue;
    if (result.error === 'slow_down') { interval += 5; continue; }
    await save(issuer, result); return;
  }
  throw new Error('Device authorization expired');
}
export async function logout(): Promise<void> { await rm(tokenPath(), { force: true }); }
/** The credential every API call and tunnel uses. `LABWEAVER_TOKEN` and `LABWEAVER_CREDENTIALS_FILE` are mutually exclusive; either one overrides a stored `lw login`. */
export type CredentialSource = { kind: 'personal-token'; token: string } | { kind: 'client-credentials'; file: string } | { kind: 'device-login' };
export function credentialSource(env: NodeJS.ProcessEnv = process.env): CredentialSource {
  const token = env.LABWEAVER_TOKEN; const file = env.LABWEAVER_CREDENTIALS_FILE;
  if (token && file) throw new Error('Set either LABWEAVER_TOKEN or LABWEAVER_CREDENTIALS_FILE, not both');
  if (token) {
    // Never echo the value: it is a credential.
    if (!/^lwpat_[A-Za-z0-9_-]+$/.test(token)) throw new Error('LABWEAVER_TOKEN must be a personal access token (lwpat_...)');
    return { kind: 'personal-token', token };
  }
  return file ? { kind: 'client-credentials', file } : { kind: 'device-login' };
}
/** Returns a usable API access token; `fresh` bypasses the cached device-login token (credential-file mode always mints a new one; a personal access token is returned as is). */
export async function accessToken(fresh = false): Promise<string> {
  const source = credentialSource();
  if (source.kind === 'personal-token') return source.token;
  if (source.kind === 'client-credentials') {
    const credentials = source.file;
    const metadata = await stat(credentials); if ((metadata.mode & 0o077) !== 0) throw new Error('Credential file must have mode 0600');
    const value = JSON.parse(await readFile(credentials, 'utf8')) as { issuer: string; clientId: string; clientSecret: string };
    const endpoints = await discovery(value.issuer);
    const result = await oauth(endpoints.token_endpoint, { grant_type: 'client_credentials', client_id: value.clientId, client_secret: value.clientSecret, audience: 'labweaver-api' });
    if (typeof result.access_token !== 'string') throw new Error(`Client authentication failed: ${String(result.error || 'invalid token response')}`);
    return result.access_token;
  }
  const path = tokenPath(); const metadata = await stat(path); if ((metadata.mode & 0o077) !== 0) throw new Error('Token file must have mode 0600');
  const tokens = JSON.parse(await readFile(path, 'utf8')) as Tokens;
  const issuer = await issuerConfig(); if (tokens.issuer !== issuer) throw new Error('Token issuer differs from OAuth config; log in again');
  if (!fresh && tokens.expires_at > Date.now() + 30000) return tokens.access_token;
  if (!tokens.refresh_token) throw new Error('Login expired; run lw login');
  const endpoints = await discovery(issuer);
  const refreshed = await save(issuer, await oauth(endpoints.token_endpoint, { grant_type: 'refresh_token', client_id: 'labweaver-cli', refresh_token: tokens.refresh_token }), tokens);
  return refreshed.access_token;
}

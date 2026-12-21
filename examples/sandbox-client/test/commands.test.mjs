// Runs against dist/commands.mjs transpiled by `npm test`: command resolution and
// table formatting only, no network and no process side effects.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { resolveSshTarget, resolveDevicesCommand, formatDeviceTable, isHelpRequest, quoteProxyArg, buildProxyCommand, formatSshConfig } from '../dist/commands.mjs';

const RESOURCE = '3f2b8c1e-9d4a-4e7b-8c5d-1a2b3c4d5e6f';

test('lw ssh <id> and lw vm ssh <id> resolve to the same resource id', () => {
  assert.equal(resolveSshTarget('ssh', RESOURCE, undefined), RESOURCE);
  assert.deepEqual(resolveSshTarget('ssh', RESOURCE, undefined), resolveSshTarget('vm', 'ssh', RESOURCE));
});

test('lw ssh without a resource id is an error', () => {
  assert.throws(() => resolveSshTarget('ssh', undefined, undefined), /resource ID is required/);
  assert.throws(() => resolveSshTarget('vm', 'ssh', undefined), /resource ID is required/);
});

test('ssh resolution refuses other commands', () => {
  assert.throws(() => resolveSshTarget('sandbox', 'get', RESOURCE), /Use lw ssh RESOURCE_ID/);
  assert.throws(() => resolveSshTarget('vm', 'tunnel', RESOURCE), /Use lw ssh RESOURCE_ID/);
  assert.throws(() => resolveSshTarget(undefined, undefined, undefined), /Use lw ssh RESOURCE_ID/);
});

test('devices list and delete resolve; a missing delete id is an error', () => {
  assert.deepEqual(resolveDevicesCommand('list', undefined), { action: 'list' });
  assert.deepEqual(resolveDevicesCommand('delete', 'node-7'), { action: 'delete', id: 'node-7' });
  assert.throws(() => resolveDevicesCommand('delete', undefined), /device ID is required/);
  assert.throws(() => resolveDevicesCommand(undefined, undefined), /Use lw devices list\|delete/);
  assert.throws(() => resolveDevicesCommand('rename', 'node-7'), /Use lw devices list\|delete/);
});

test('formatDeviceTable renders hostname, ip and lastSeen columns', () => {
  const table = formatDeviceTable([
    { hostname: 'student-laptop', ip: '100.64.0.5', lastSeen: '2026-12-10T08:00:00Z' },
    { hostname: 'lab-pc', ip: '100.64.1.9', lastSeen: '2026-12-09T22:30:00Z' },
  ]);
  const lines = table.split('\n');
  assert.equal(lines.length, 3);
  assert.match(lines[0], /hostname\s+ip\s+lastSeen/);
  assert.match(table, /student-laptop\s+100\.64\.0\.5\s+2026-12-10T08:00:00Z/);
  assert.match(table, /lab-pc\s+100\.64\.1\.9/);
});

test('formatDeviceTable handles an empty list and missing fields', () => {
  assert.equal(formatDeviceTable([]), 'No devices registered.');
  const table = formatDeviceTable([{}, null]);
  assert.match(table, /-\s+-\s+-/);
});

test('isHelpRequest detects help flags before -- only', () => {
  assert.equal(isHelpRequest(['--help']), true);
  assert.equal(isHelpRequest(['vm', '--help']), true);
  assert.equal(isHelpRequest(['-h']), true);
  assert.equal(isHelpRequest(['help']), true);
  assert.equal(isHelpRequest(['exec', '--', 'echo', '--help']), false);
  assert.equal(isHelpRequest(['vm', 'list']), false);
});

test('buildProxyCommand quotes cleanly for both Windows and POSIX OpenSSH', () => {
  const win = buildProxyCommand('C:\\Program Files\\nodejs\\node.exe', 'C:\\Users\\a b\\lw.mjs', RESOURCE, 'win32');
  assert.equal(
    win,
    `"C:\\Program Files\\nodejs\\node.exe" "C:\\Users\\a b\\lw.mjs" "vm" "tunnel" "${RESOURCE}"`,
  );
  assert.doesNotMatch(win, /^'/);

  const posix = buildProxyCommand('/usr/local/bin/node', "/opt/lw's/lw.mjs", RESOURCE, 'linux');
  assert.equal(
    posix,
    `'/usr/local/bin/node' '/opt/lw'\\''s/lw.mjs' 'vm' 'tunnel' '${RESOURCE}'`,
  );
  assert.equal(quoteProxyArg('100%', 'win32'), '"100%"');
  assert.match(buildProxyCommand('/bin/node', '/tmp/100%/lw.mjs', RESOURCE, 'linux'), /100%%/);
});

test('formatSshConfig emits reusable VS Code Remote-SSH host stanza', () => {
  const config = formatSshConfig(RESOURCE, 'C:\\node.exe', 'C:\\lw.mjs', 'ubuntu', 'win32');
  assert.match(config, new RegExp(`Host lw-${RESOURCE}`));
  assert.match(config, new RegExp(`HostKeyAlias lw-${RESOURCE}`));
  assert.match(config, /User ubuntu/);
  assert.match(config, /ProxyCommand "C:\\node\.exe" "C:\\lw\.mjs" "vm" "tunnel"/);
});
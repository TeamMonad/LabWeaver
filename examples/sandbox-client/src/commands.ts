// Pure command resolution and output formatting shared by the CLI entry point.
// Kept free of network and process side effects so `npm test` can exercise it offline.

export function required(name: string, value: string | undefined): string { if (!value) throw new Error(`${name} is required`); return value; }

/** `lw ssh <id>` and `lw vm ssh <id>` are the same command; both resolve to the resource id. */
export function resolveSshTarget(group: string | undefined, action: string | undefined, id: string | undefined): string {
  if (group === 'ssh') return required('resource ID', action);
  if (group === 'vm' && action === 'ssh') return required('resource ID', id);
  throw new Error('Use lw ssh RESOURCE_ID [-- ssh arguments]');
}

export type DevicesCommand = { action: 'list' } | { action: 'delete'; id: string };
export function resolveDevicesCommand(action: string | undefined, id: string | undefined): DevicesCommand {
  if (action === 'list') return { action: 'list' };
  if (action === 'delete') return { action: 'delete', id: required('device ID', id) };
  throw new Error('Use lw devices list|delete DEVICE_ID');
}

function cell(value: unknown): string {
  if (typeof value === 'string' && value.length > 0) return value;
  if (value === undefined || value === null) return '-';
  return String(value);
}
/** Renders `TailnetDeviceList` items as a fixed-width table: hostname, IP, last seen. */
export function formatDeviceTable(items: readonly unknown[]): string {
  if (items.length === 0) return 'No devices registered.';
  const headers = ['hostname', 'ip', 'lastSeen'];
  const rows = items.map((item) => {
    const value = (item !== null && typeof item === 'object' ? item : {}) as Record<string, unknown>;
    return [cell(value.hostname), cell(value.ip), cell(value.lastSeen)];
  });
  const widths = headers.map((header, column) => Math.max(header.length, ...rows.map((row) => row[column].length)));
  const line = (cells: readonly string[]) => cells.map((text, column) => text.padEnd(widths[column])).join('  ').trimEnd();
  return [line(headers), ...rows.map(line)].join('\n');
}

/** Returns true when the invocation requests usage help (`-h`, `--help`, or `help`). */
export function isHelpRequest(args: readonly string[]): boolean {
  for (const token of args) {
    if (token === '--') return false;
    if (token === '--help' || token === '-h') return true;
  }
  return args[0] === 'help';
}

/** Quotes one argument for OpenSSH `ProxyCommand` on Windows (`CreateProcessW`) or POSIX shells. */
export function quoteProxyArg(value: string, platform: NodeJS.Platform = process.platform): string {
  if (platform === 'win32') {
    // Windows OpenSSH passes ProxyCommand directly to CreateProcessW rather than /bin/sh,
    // so POSIX single quotes fail with error 2. Escape trailing backslashes and inner quotes.
    const escaped = value.replace(/(\\*)"/g, '$1$1\\"').replace(/(\\+)$/, '$1$1');
    return `"${escaped}"`;
  }
  return `'${value.replaceAll("'", `'\\''`)}'`;
}

/** Builds the OpenSSH ProxyCommand line that runs `lw vm tunnel <id>` across platforms. */
export function buildProxyCommand(
  execPath: string,
  scriptPath: string,
  resourceId: string,
  platform: NodeJS.Platform = process.platform,
): string {
  return [execPath, scriptPath, 'vm', 'tunnel', resourceId]
    .map((part) => quoteProxyArg(part, platform))
    .join(' ')
    .replaceAll('%', '%%');
}

/** Generates a ready-to-paste `~/.ssh/config` block for VS Code Remote-SSH and terminal SSH. */
export function formatSshConfig(
  resourceId: string,
  execPath: string,
  scriptPath: string,
  user: string | undefined,
  platform: NodeJS.Platform = process.platform,
): string {
  const host = `lw-${resourceId}`;
  const proxy = buildProxyCommand(execPath, scriptPath, resourceId, platform);
  const lines = [
    `Host ${host}`,
    `  HostName ${host}`,
    `  HostKeyAlias ${host}`,
    ...(user ? [`  User ${user}`] : []),
    `  ProxyCommand ${proxy}`,
  ];
  return lines.join('\n');
}

export const CLI_USAGE = `LabWeaver CLI (lw)

Usage:
  lw --help | -h | help
  lw login | logout
  lw ssh RESOURCE_ID [-- ssh arguments]
  lw ssh-config RESOURCE_ID [--user USERNAME]
  lw vm list|create|get|start|stop|delete|tunnel|ssh ...
  lw sandbox create|list|get|delete|renew ...
  lw files put|get|list|read|write SANDBOX_ID PATH ...
  lw exec [run|get|cancel] --sandbox ID [--shell SCRIPT | -- ARGV...]
  lw artifacts publish|get|download ...
  lw task create|get|logs|cancel ...
  lw devices list [--json] | delete DEVICE_ID
  lw images list|upload ...
  lw pi --config FILE [--json]

Auth environment variables:
  LABWEAVER_BASE_URL       Portal HTTPS origin (e.g. https://portal.example.edu)
  LABWEAVER_TOKEN          Personal access token (lwpat_...) from Account -> Tokens
  LABWEAVER_OAUTH_CONFIG   JSON file {"issuer":"..."} for lw login (Device Grant)

Tip: on Windows/macOS/Linux, paste \`lw ssh-config RESOURCE_ID --user ubuntu\` into
~/.ssh/config to connect from VS Code Remote-SSH without a VPN or public IP.
`;
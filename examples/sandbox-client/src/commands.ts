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
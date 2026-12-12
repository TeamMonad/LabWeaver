// This value is copied into shell commands. Accept only a configured DNS hostname,
// never a URL, credentials, port, IP literal or a guess based on the portal's host.
const DNS_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i
export function vpnLoginServer(hostname: unknown): string | null {
  if (typeof hostname !== 'string' || hostname.length > 253) return null
  const labels = hostname.split('.')
  if (labels.length < 2 || !labels.every((label) => DNS_LABEL.test(label))) return null
  if (!/^[a-z]/i.test(labels[labels.length - 1])) return null
  return `https://${hostname.toLowerCase()}`
}
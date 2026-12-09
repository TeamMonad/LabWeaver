/**
 * The experiment network's VPN hostname follows the portal hostname:
 * `dev.<base>` / `test.<base>` portals pair with `vpn-dev.<base>` /
 * `vpn-test.<base>`, and the prod `portal.<base>` pairs with
 * `vpn.<base>`. Returns the `--login-server` URL, or null for hosts that
 * carry no stage structure (localhost, bare IPs).
 */
export function vpnLoginServer(hostname: string = typeof window === 'undefined' ? '' : window.location.hostname): string | null {
  const labels = hostname.split('.').filter(Boolean)
  if (labels.length < 3 || labels.some((label) => /^\d+$/.test(label))) return null
  const [first, ...rest] = labels
  // Only the known stage portal prefixes derive a VPN host; anything else is
  // a guess and the page tells the user to ask the administrator instead.
  const stage = first === 'dev' || first === 'test' ? first : first === 'portal' ? 'prod' : null
  if (!stage) return null
  const host = stage === 'prod' ? 'vpn' : `vpn-${stage}`
  return `https://${host}.${rest.join('.')}`
}
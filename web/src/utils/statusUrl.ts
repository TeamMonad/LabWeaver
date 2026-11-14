import { getPlatformOperation, getResourceOperation, getSandbox, getSandboxOperation } from '@labweaver/client-sdk'
import type { OperationStatus, SandboxStatus } from '@labweaver/client-sdk'

/**
 * Long operations answer `202 {operationId, status, statusUrl}`; the client
 * follows `statusUrl` instead of guessing a route. Only the status locations
 * the contract names are followed, each through its generated SDK function;
 * any other location is reported instead of fetched by hand.
 */
export type StatusTarget =
  | { kind: 'sandbox-operation'; id: string }
  | { kind: 'platform-operation'; id: string }
  | { kind: 'sandbox'; id: string }
  | { kind: 'resource-operation'; id: string }

const UUID = '([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})'
const LOCATIONS: Array<[RegExp, StatusTarget['kind']]> = [
  [new RegExp(`^/api/v1/sandboxes/operations/${UUID}$`), 'sandbox-operation'],
  [new RegExp(`^/api/v1/projects/operations/${UUID}$`), 'platform-operation'],
  [new RegExp(`^/api/v1/sandboxes/${UUID}$`), 'sandbox'],
  [new RegExp(`^/api/v1/resources/operations/${UUID}$`), 'resource-operation'],
]

export function parseStatusUrl(statusUrl: string, origin = typeof window === 'undefined' ? 'http://localhost' : window.location.origin): StatusTarget | null {
  let path: string
  try {
    const url = new URL(statusUrl, origin)
    if (url.origin !== new URL(origin).origin || url.search || url.hash) return null
    path = url.pathname
  } catch {
    return null
  }
  for (const [pattern, kind] of LOCATIONS) {
    const match = pattern.exec(path)
    if (match) return { kind, id: match[1] }
  }
  return null
}

/** One reading of a status location. */
export interface StatusSnapshot {
  status: OperationStatus | SandboxStatus
  /** No further change is expected. */
  terminal: boolean
  /** The operation finished as requested. */
  succeeded: boolean
  result: unknown
}

const OPERATION_TERMINAL: Record<string, true> = { succeeded: true, failed: true, cancelled: true }
const SANDBOX_TERMINAL: Record<string, true> = { ready: true, deleted: true, failed: true }

export async function readStatus(target: StatusTarget): Promise<StatusSnapshot> {
  if (target.kind === 'sandbox') {
    const result = await getSandbox({ path: { id: target.id } })
    if (result.error) throw result.error
    const status = result.data.status
    return { status, terminal: Boolean(SANDBOX_TERMINAL[status]), succeeded: status !== 'failed', result: result.data }
  }
  const result = target.kind === 'sandbox-operation'
    ? await getSandboxOperation({ path: { id: target.id } })
    : target.kind === 'resource-operation'
      ? await getResourceOperation({ path: { id: target.id } })
      : await getPlatformOperation({ path: { id: target.id } })
  if (result.error) throw result.error
  const status = result.data.status
  return { status, terminal: Boolean(OPERATION_TERMINAL[status]), succeeded: status === 'succeeded', result: result.data.result }
}

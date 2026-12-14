import { getPlatformOperation, getResourceOperation, getSandbox, getSandboxOperation, getWorkspaceOperation } from '@labweaver/client-sdk'
import type { OperationStatus, ResourceOperation, SandboxStatus } from '@labweaver/client-sdk'
export type StatusTarget =
  | { kind: 'sandbox-operation'; id: string }
  | { kind: 'platform-operation'; id: string }
  | { kind: 'sandbox'; id: string }
  | { kind: 'resource-operation'; id: string }
  | { kind: 'workspace-operation'; id: string }
const UUID = '([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})'
const LOCATIONS: Array<[RegExp, StatusTarget['kind']]> = [
  [new RegExp(`^/api/v1/sandboxes/operations/${UUID}$`), 'sandbox-operation'],
  [new RegExp(`^/api/v1/projects/operations/${UUID}$`), 'platform-operation'],
  [new RegExp(`^/api/v1/sandboxes/${UUID}$`), 'sandbox'],
  [new RegExp(`^/api/v1/resources/operations/${UUID}$`), 'resource-operation'],
  [new RegExp(`^/api/v1/workspaces/operations/${UUID}$`), 'workspace-operation'],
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
export interface StatusSnapshot {
  status: OperationStatus | SandboxStatus
  terminal: boolean
  succeeded: boolean
  result: unknown
  resourceOperation?: ResourceOperation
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
  if (target.kind === 'workspace-operation') {
    const result = await getWorkspaceOperation({ path: { id: target.id } })
    if (result.error) throw result.error
    // Workspace operations report plain strings; the service only writes the
    // accepted/running/succeeded/failed subset of OperationStatus.
    const status = result.data.status
    return {
      status: status as OperationStatus,
      terminal: Boolean(OPERATION_TERMINAL[status]),
      succeeded: status === 'succeeded',
      result: result.data,
    }
  }
  if (target.kind === 'resource-operation') {
    const result = await getResourceOperation({ path: { id: target.id } })
    if (result.error) throw result.error
    const { data } = result
    return {
      status: data.status,
      terminal: Boolean(OPERATION_TERMINAL[data.status]),
      succeeded: data.status === 'succeeded',
      result: data.result,
      resourceOperation: data,
    }
  }
  const result = target.kind === 'sandbox-operation'
    ? await getSandboxOperation({ path: { id: target.id } })
    : await getPlatformOperation({ path: { id: target.id } })
  if (result.error) throw result.error
  const status = result.data.status
  return { status, terminal: Boolean(OPERATION_TERMINAL[status]), succeeded: status === 'succeeded', result: result.data.result }
}

import { getResourceMetrics } from '@labweaver/client-sdk'
import type { EffectiveProjectRole, ExecutionState, ResourceMetrics, Sandbox, SandboxStatus } from '@labweaver/client-sdk'
import { formatBytes } from '@/utils/format'

/**
 * Whether the caller's project role allows creating, executing, writing files,
 * terminal input and publishing. Viewers only read; the server still checks
 * every request, so this only decides which controls are offered.
 */
export function roleCanWrite(role: EffectiveProjectRole | null | undefined): boolean {
  return role === 'owner' || role === 'editor' || role === 'platform_admin'
}

export const SANDBOX_STATUS_LABEL: Record<SandboxStatus, string> = {
  creating: '创建中',
  ready: '就绪',
  deleting: '删除中',
  deleted: '已删除',
  failed: '失败',
}

export const EXECUTION_STATE_LABEL: Record<ExecutionState, string> = {
  queued: '排队中',
  running: '运行中',
  succeeded: '成功',
  failed: '失败',
  cancelled: '已取消',
  timed_out: '超时',
  interrupted: '已中断',
}

const TERMINAL_EXECUTION: Record<string, true> = {
  succeeded: true,
  failed: true,
  cancelled: true,
  timed_out: true,
  interrupted: true,
}

export function executionFinished(state: string): boolean {
  return Boolean(TERMINAL_EXECUTION[state])
}

/** Resource observation of the sandbox's container; anything else than a known live state is shown as reported. */
export function resourceStatusLabel(status: string): string {
  switch (status) {
    case 'creating': return '创建中'
    case 'ready': return '运行中'
    case 'stopped': return '已停止'
    case 'deleting': return '删除中'
    case 'deleted': return '已删除'
    case 'failed': return '失败'
    case 'unknown': return '未知'
    default: return status
  }
}

export const METRIC_UNAVAILABLE = '不可用'

export interface MetricsView {
  cpu: string
  memory: string
  observedAt: string | null
}

/**
 * CPU and memory as the metrics source reported them. A missing source, a
 * failed read or a missing sample is "unavailable", never zero and never a
 * percentage (the source reports usage, not a share of a limit).
 */
export function metricsView(metrics: ResourceMetrics | null | undefined): MetricsView {
  if (!metrics || !metrics.available) return { cpu: METRIC_UNAVAILABLE, memory: METRIC_UNAVAILABLE, observedAt: null }
  const cpu = typeof metrics.cpuCores === 'number' && Number.isFinite(metrics.cpuCores) && metrics.cpuCores >= 0
    ? `${metrics.cpuCores.toFixed(3).replace(/\.?0+$/, '') || '0'} 核`
    : METRIC_UNAVAILABLE
  const memory = typeof metrics.memoryBytes === 'number' && Number.isFinite(metrics.memoryBytes) && metrics.memoryBytes >= 0
    ? formatBytes(metrics.memoryBytes)
    : METRIC_UNAVAILABLE
  return { cpu, memory, observedAt: metrics.observedAt ?? null }
}

/** CPU and memory of a session's container; a session without a live container, or a failed read, is unavailable. */
export async function readSandboxMetrics(sandbox: Pick<Sandbox, 'resourceId' | 'status'>): Promise<MetricsView> {
  if (!sandbox.resourceId || sandbox.status === 'deleted') return metricsView(null)
  const result = await getResourceMetrics({ path: { id: sandbox.resourceId } })
  return metricsView(result.error ? null : result.data)
}

export function formatSeconds(total: number): string {
  if (!Number.isFinite(total) || total < 0) return '—'
  const hours = Math.floor(total / 3600)
  const minutes = Math.floor((total % 3600) / 60)
  const seconds = Math.floor(total % 60)
  const parts: string[] = []
  if (hours) parts.push(`${hours} 小时`)
  if (minutes) parts.push(`${minutes} 分`)
  if (seconds || parts.length === 0) parts.push(`${seconds} 秒`)
  return parts.join(' ')
}

/** Workspace-relative path joined from a directory and a name; the root is the empty string. */
export function joinWorkspacePath(directory: string, name: string): string {
  const base = directory.replace(/^\/+|\/+$/g, '')
  const leaf = name.replace(/^\/+|\/+$/g, '')
  return base ? `${base}/${leaf}` : leaf
}

export function parentWorkspacePath(path: string): string {
  const trimmed = path.replace(/^\/+|\/+$/g, '')
  const index = trimmed.lastIndexOf('/')
  return index < 0 ? '' : trimmed.slice(0, index)
}

export function downloadBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = name
  anchor.rel = 'noopener'
  document.body.appendChild(anchor)
  anchor.click()
  anchor.remove()
  setTimeout(() => URL.revokeObjectURL(url), 0)
}

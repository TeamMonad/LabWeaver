import type { PutQueueQuota, QueueFlavorUsage, QueueQuota } from '@labweaver/client-sdk'
import { nodeGroupError } from '@/utils/nodes'
import { validCpuQuantity, validMemoryQuantity } from '@/utils/quantity'

export interface QueueQuotaForm {
  nodeGroup: string
  cpu: string
  memory: string
  ephemeralStorage: string
  gpu: string
  gpuShared: string
}

export type QueueQuotaErrors = Partial<Record<keyof QueueQuotaForm, string>>

/** Resource names the stage `ClusterQueue` covers, in the order Kueue lists them. */
export const QUEUE_RESOURCES = [
  { name: 'cpu', label: 'CPU' },
  { name: 'memory', label: '内存' },
  { name: 'ephemeral-storage', label: '临时存储' },
  { name: 'nvidia.com/gpu', label: 'GPU（独占）' },
  { name: 'nvidia.com/gpu.shared', label: 'GPU（时间片）' },
] as const

export function emptyQueueQuotaForm(): QueueQuotaForm {
  return { nodeGroup: '', cpu: '16', memory: '64Gi', ephemeralStorage: '100Gi', gpu: '0', gpuShared: '0' }
}

export function quotaToForm(quota: QueueQuota): QueueQuotaForm {
  return {
    nodeGroup: quota.nodeGroup,
    cpu: quota.cpu,
    memory: quota.memory,
    ephemeralStorage: quota.ephemeralStorage,
    gpu: String(quota.gpu),
    gpuShared: String(quota.gpuShared),
  }
}

function count(text: string, max: number): number | null {
  if (!/^\d+$/.test(text)) return null
  const value = Number(text)
  return value <= max ? value : null
}

/** The checks `queues::validate` applies; the server still decides. */
export function validateQueueQuotaForm(form: QueueQuotaForm): { nodeGroup: string; body: PutQueueQuota } | { errors: QueueQuotaErrors } {
  const errors: QueueQuotaErrors = {}
  const groupError = nodeGroupError(form.nodeGroup)
  if (groupError) errors.nodeGroup = groupError
  if (!validCpuQuantity(form.cpu)) errors.cpu = 'CPU 为正整数核或毫核，例如 16 或 500m。'
  if (!validMemoryQuantity(form.memory)) errors.memory = '内存为正整数，可带 Ki/Mi/Gi/Ti，例如 64Gi。'
  if (!validMemoryQuantity(form.ephemeralStorage)) errors.ephemeralStorage = '临时存储为正整数，可带 Ki/Mi/Gi/Ti，例如 100Gi。'
  const gpu = count(form.gpu, 64)
  if (gpu === null) errors.gpu = '独占 GPU 为 0–64 的整数。'
  const gpuShared = count(form.gpuShared, 1024)
  if (gpuShared === null) errors.gpuShared = '时间片 GPU 为 0–1024 的整数。'
  if (Object.keys(errors).length > 0 || gpu === null || gpuShared === null) return { errors }
  return {
    nodeGroup: form.nodeGroup,
    body: { cpu: form.cpu, memory: form.memory, ephemeralStorage: form.ephemeralStorage, gpu, gpuShared },
  }
}

/**
 * Admitted usage of one node group's flavor. `null` when the `ClusterQueue`
 * status could not be read (shown as “不可用”); a group without any admitted
 * workload reads as an empty map.
 */
export function flavorUsage(usage: readonly QueueFlavorUsage[] | null | undefined, nodeGroup: string): Record<string, string> | null {
  if (usage == null) return null
  return usage.find((flavor) => flavor.nodeGroup === nodeGroup)?.usage ?? {}
}

/** Readable Chinese text of a Task phase (`observation.phase`). */
export const TASK_PHASE_LABEL: Record<string, string> = {
  queued: '排队中',
  admitted: '已准入',
  running: '运行中',
  succeeded: '已完成',
  failed: '失败',
  cancelling: '取消中',
  cancelled: '已取消',
}

export function taskPhaseLabel(phase: string | null | undefined): string {
  if (!phase) return '—'
  return TASK_PHASE_LABEL[phase] ?? phase
}

/** A queued or admitted task can still be cancelled; others are finishing or done. */
export function taskCancellable(phase: string | null | undefined): boolean {
  return phase === 'queued' || phase === 'admitted' || phase === 'running'
}

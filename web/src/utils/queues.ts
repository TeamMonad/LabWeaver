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

const QUEUE_REASON_LABEL: Record<string, string> = {
  Pending: '等待队列配额',
  NoReservation: '等待队列配额',
  WaitingForQuota: '等待队列配额',
  ExceedsMaxQuota: '超出队列配额，无法准入',
  Inadmissible: '队列暂时不能准入，请联系平台管理员',
  Evicted: '被队列收回，等待重新准入',
  Preempted: '被其他任务抢占，等待重新准入',
}

/**
 * Chinese reading of the Kueue reason of a queued task. Kueue names the
 * short resources as `insufficient [unused] quota for <resource> in flavor …`.
 */
export function taskQueueReasonLabel(reason: string | null | undefined, message: string | null | undefined): string {
  const base = (reason && QUEUE_REASON_LABEL[reason]) || '排队中，等待准入'
  const short = new Set<string>()
  for (const match of (message ?? '').matchAll(/quota for ([\w./-]+) in flavor/g)) {
    const label = QUEUE_RESOURCES.find((resource) => resource.name === match[1])?.label
    if (label) short.add(label)
  }
  return short.size > 0 ? `${base}：${[...short].join('、')}不足` : base
}

const FAILURE_LABEL: Record<string, string> = {
  OOMKilled: '内存不足，进程被终止；可以调大内存后重新提交。',
  DeadlineExceeded: '超过任务时限被终止。',
  BackoffLimitExceeded: '命令以非零退出码结束，请查看日志。',
  PodFailurePolicy: '命令以非零退出码结束，请查看日志。',
  Error: '命令以非零退出码结束，请查看日志。',
  ContainerCannotRun: '容器无法启动，请检查镜像和命令。',
  StartError: '容器无法启动，请检查镜像和命令。',
}

/** Chinese summary of how a finished task ended; the raw Job/Kueue text stays in the diagnostics. */
export function taskOutcomeLabel(phase: string | null | undefined, reason: string | null | undefined, message: string | null | undefined): string | null {
  if (phase === 'failed') return (reason && FAILURE_LABEL[reason]) || '任务失败，请查看日志和诊断信息。'
  const built = message?.match(/^Built image (\S+)/)
  if (phase === 'succeeded' && built) return `已构建镜像 ${built[1]}。`
  return null
}

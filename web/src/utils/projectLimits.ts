import type { ProjectLimits, PutProjectLimits } from '@labweaver/client-sdk'
import { validCpuQuantity, validMemoryQuantity } from '@/utils/quantity'

export interface LimitsForm {
  cpu: string
  memory: string
  storageGiB: string
  gpu: string
  vmCount: string
}

export type LimitsErrors = Partial<Record<keyof LimitsForm, string>>

export function limitsToForm(limits: ProjectLimits): LimitsForm {
  return { cpu: limits.cpu, memory: limits.memory, storageGiB: String(limits.storageGiB), gpu: String(limits.gpu), vmCount: String(limits.vmCount) }
}

function boundedCount(value: string, max: number): number | null {
  return /^\d+$/.test(value) && Number(value) <= max ? Number(value) : null
}

/**
 * The bounds `limits::validate` enforces. `privilegedContainers` is sent back
 * unchanged: privileged Docker is unavailable on this platform, so the page
 * never turns it on.
 */
export function validateLimitsForm(form: LimitsForm, privilegedContainers: boolean): { body: PutProjectLimits } | { errors: LimitsErrors } {
  const errors: LimitsErrors = {}
  if (!validCpuQuantity(form.cpu)) errors.cpu = 'CPU 为正整数核或毫核，例如 4 或 500m。'
  if (!validMemoryQuantity(form.memory)) errors.memory = '内存为正整数，可带 Ki/Mi/Gi/Ti，例如 8Gi。'
  const storageGiB = boundedCount(form.storageGiB, 1_048_576)
  if (storageGiB === null) errors.storageGiB = '存储为 0–1048576 的整数 GiB。'
  const gpu = boundedCount(form.gpu, 64)
  if (gpu === null) errors.gpu = 'GPU 为 0–64 的整数。'
  const vmCount = boundedCount(form.vmCount, 1024)
  if (vmCount === null) errors.vmCount = 'VM 数量为 0–1024 的整数。'
  if (Object.keys(errors).length > 0) return { errors }
  return { body: { cpu: form.cpu, memory: form.memory, storageGiB: storageGiB as number, gpu: gpu as number, vmCount: vmCount as number, privilegedContainers } }
}

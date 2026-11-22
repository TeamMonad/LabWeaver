import type { DockerMode, GpuShareMode, Image, NodeGroup, SandboxProfile } from '@labweaver/client-sdk'
import { parseQuantity, validCpuQuantity, validMemoryQuantity } from '@/utils/quantity'

/** Editable profile fields as typed in the form; numbers stay strings until validated. */
export interface ProfileForm {
  name: string
  imageId: string
  cpu: string
  memory: string
  diskGiB: string
  sudo: boolean
  dockerMode: DockerMode
  gpuMode: 'none' | GpuShareMode
  gpuCount: string
  /** '' places the profile on any node group. */
  nodeGroup: string
  egressPolicy: string
  maxTimeoutSeconds: string
  idleDefaultSeconds: string
  idleMaxSeconds: string
  lifetimeDefaultSeconds: string
  lifetimeMaxSeconds: string
  maxActivePerSubject: string
  enabled: boolean
}

export const MAX_EXECUTION_TIMEOUT_SECONDS = 3600
/** Lower and upper bounds Resource (`check_profile`) and sandbox-service (`SandboxProfile::validate`) enforce. */
export const MIN_PROFILE_CPU_CORES = 0.1
export const MIN_PROFILE_MEMORY_BYTES = 256 * 2 ** 20
export const MAX_LIFETIME_SECONDS = 86400
export const MAX_ACTIVE_PER_SUBJECT = 100

export const DOCKER_MODE_LABEL: Record<DockerMode, string> = {
  none: '不提供 Docker',
  rootless: 'rootless Docker',
  privileged: '特权 Docker（当前平台不可用）',
}

export function profileToForm(profile: SandboxProfile): ProfileForm {
  return {
    name: profile.name,
    imageId: profile.imageId,
    cpu: profile.cpu,
    memory: profile.memory,
    diskGiB: String(profile.diskGiB),
    sudo: profile.sudo ?? false,
    dockerMode: profile.dockerMode ?? 'none',
    gpuMode: profile.gpu?.mode ?? 'none',
    gpuCount: String(profile.gpu?.count ?? 1),
    nodeGroup: profile.nodeGroup ?? '',
    egressPolicy: profile.egressPolicy,
    maxTimeoutSeconds: String(profile.maxTimeoutSeconds),
    idleDefaultSeconds: String(profile.idleDefaultSeconds),
    idleMaxSeconds: String(profile.idleMaxSeconds),
    lifetimeDefaultSeconds: String(profile.lifetimeDefaultSeconds),
    lifetimeMaxSeconds: String(profile.lifetimeMaxSeconds),
    maxActivePerSubject: String(profile.maxActivePerSubject),
    enabled: profile.enabled,
  }
}

export function emptyProfileForm(): ProfileForm {
  return {
    name: '',
    imageId: '',
    cpu: '1',
    memory: '2Gi',
    diskGiB: '5',
    sudo: false,
    dockerMode: 'none',
    gpuMode: 'none',
    gpuCount: '1',
    nodeGroup: '',
    egressPolicy: '',
    maxTimeoutSeconds: '3600',
    idleDefaultSeconds: '1800',
    idleMaxSeconds: '7200',
    lifetimeDefaultSeconds: '14400',
    lifetimeMaxSeconds: '86400',
    maxActivePerSubject: '2',
    enabled: true,
  }
}

export type ProfileErrors = Partial<Record<keyof ProfileForm, string>>

function positiveInteger(value: string): number | null {
  return /^\d+$/.test(value.trim()) && Number(value) > 0 && Number.isSafeInteger(Number(value)) ? Number(value) : null
}

/** Node groups offering `mode` with free capacity, restricted to `nodeGroup` when one is chosen. */
export function gpuGroups(groups: readonly NodeGroup[], mode: GpuShareMode, nodeGroup: string): string[] {
  return groups
    .filter((group) => (!nodeGroup || group.name === nodeGroup) && group.gpu.some((gpu) => gpu.mode === mode && gpu.allocatable > 0))
    .map((group) => group.name)
}

/**
 * The checks sandbox-service (`SandboxProfile::validate`) and Resource
 * (`profile::check_profile`) apply, so the form can point at the field. The
 * server still decides placement, policy existence and capability.
 */
export function validateProfileForm(form: ProfileForm, revision: number, image: Image | null): { profile: SandboxProfile } | { errors: ProfileErrors } {
  const errors: ProfileErrors = {}
  const name = form.name.trim()
  if (!/^[a-z0-9]([a-z0-9.-]{0,61}[a-z0-9])?$/.test(name)) errors.name = '名称为 1–63 个小写字母、数字、点或连字符，首尾为字母或数字。'
  if (!form.imageId) errors.imageId = '请选择一个可用的容器镜像。'
  if (!validCpuQuantity(form.cpu)) errors.cpu = 'CPU 使用整数或 m 单位，例如 1 或 500m（0.5 核写作 500m）。'
  else if ((parseQuantity(form.cpu) ?? 0) < MIN_PROFILE_CPU_CORES) errors.cpu = 'CPU 至少为 0.1 核（100m）。'
  if (!validMemoryQuantity(form.memory)) errors.memory = '内存为正整数，可带 Ki/Mi/Gi/Ti，例如 2Gi。'
  else if ((parseQuantity(form.memory) ?? 0) < MIN_PROFILE_MEMORY_BYTES) errors.memory = '内存至少为 256Mi。'
  const disk = positiveInteger(form.diskGiB)
  if (disk === null || disk > 1024) errors.diskGiB = '磁盘为 1–1024 的整数 GiB。'
  if (form.sudo && image && image.capabilities?.sudo !== 'ok') errors.sudo = '所选镜像的自检没有报告 sudo 可用。'
  if (form.dockerMode === 'privileged') errors.dockerMode = '本平台不提供特权 Docker；需要特权的工作负载请使用 VM。'
  else if (form.dockerMode !== 'none' && image && image.capabilities?.docker !== 'ok') errors.dockerMode = '所选镜像的自检没有报告 Docker 可用。'
  const gpuCount = form.gpuMode === 'time_slice' ? 1 : positiveInteger(form.gpuCount)
  if (form.gpuMode === 'exclusive' && (gpuCount === null || gpuCount > 8)) errors.gpuCount = '独占 GPU 数量为 1–8。'
  if (!form.egressPolicy) errors.egressPolicy = '请选择出网策略。'
  const maxTimeout = positiveInteger(form.maxTimeoutSeconds)
  if (maxTimeout === null || maxTimeout > MAX_EXECUTION_TIMEOUT_SECONDS) errors.maxTimeoutSeconds = `命令时限上限必须在 1 到 ${MAX_EXECUTION_TIMEOUT_SECONDS} 秒之间。`
  const idleDefault = positiveInteger(form.idleDefaultSeconds)
  const idleMax = positiveInteger(form.idleMaxSeconds)
  const lifetimeDefault = positiveInteger(form.lifetimeDefaultSeconds)
  const lifetimeMax = positiveInteger(form.lifetimeMaxSeconds)
  if (idleMax === null) errors.idleMaxSeconds = '空闲上限必须是正整数秒。'
  else if (lifetimeMax !== null && idleMax > lifetimeMax) errors.idleMaxSeconds = '空闲上限不能超过存活上限。'
  if (idleDefault === null) errors.idleDefaultSeconds = '空闲默认值必须是正整数秒。'
  else if (idleMax !== null && idleDefault > idleMax) errors.idleDefaultSeconds = '空闲默认值不能超过空闲上限。'
  if (lifetimeMax === null) errors.lifetimeMaxSeconds = '存活上限必须是正整数秒。'
  else if (lifetimeMax > MAX_LIFETIME_SECONDS) errors.lifetimeMaxSeconds = `存活上限最多 ${MAX_LIFETIME_SECONDS} 秒（24 小时）。`
  if (lifetimeDefault === null) errors.lifetimeDefaultSeconds = '存活默认值必须是正整数秒。'
  else if (lifetimeMax !== null && lifetimeDefault > lifetimeMax) errors.lifetimeDefaultSeconds = '存活默认值不能超过存活上限。'
  const maxActive = positiveInteger(form.maxActivePerSubject)
  if (maxActive === null || maxActive > MAX_ACTIVE_PER_SUBJECT) errors.maxActivePerSubject = `每个用户的并发会话数为 1–${MAX_ACTIVE_PER_SUBJECT}。`
  if (Object.keys(errors).length > 0) return { errors }
  return {
    profile: {
      name,
      revision,
      imageId: form.imageId,
      cpu: form.cpu,
      memory: form.memory,
      diskGiB: disk as number,
      sudo: form.sudo,
      dockerMode: form.dockerMode,
      gpu: form.gpuMode === 'none' ? null : { mode: form.gpuMode, count: gpuCount as number },
      nodeGroup: form.nodeGroup || null,
      egressPolicy: form.egressPolicy,
      maxTimeoutSeconds: maxTimeout as number,
      idleDefaultSeconds: idleDefault as number,
      idleMaxSeconds: idleMax as number,
      lifetimeDefaultSeconds: lifetimeDefault as number,
      lifetimeMaxSeconds: lifetimeMax as number,
      maxActivePerSubject: maxActive as number,
      enabled: form.enabled,
    },
  }
}

const NODE_FIT_DETAIL = /^No ready node in the node group can fit/i
const MINIMUM_DETAIL = /^cpu must be at least/i

/**
 * Field errors for a Resource profile rejection (relayed unchanged by Sandbox),
 * from its diagnostic code and the server's fixed detail texts, or null when
 * the rejection is not about one field. `message` is the page's general
 * reading of the failure; the cpu/memory rejections get their own Chinese text
 * with the server detail in parentheses, on the field(s) that actually fail.
 */
export function profileProblemErrors(code: string, detail: string, form: ProfileForm, message: string): ProfileErrors | null {
  const on = (field: keyof ProfileForm): ProfileErrors => ({ [field]: message })
  switch (code) {
    case 'image_capability_missing':
      return on(/sudo/i.test(detail) ? 'sudo' : /docker/i.test(detail) ? 'dockerMode' : 'imageId')
    case 'capability_unavailable':
      if (/privileged/i.test(detail)) return on('dockerMode')
      if (/GPU/.test(detail)) return on('gpuMode')
      return /node/i.test(detail) ? on('nodeGroup') : null
    case 'egress_unavailable':
      return on('egressPolicy')
    case 'invalid_argument': {
      if (NODE_FIT_DETAIL.test(detail)) {
        const fit = `所选节点分组中没有能容纳该 CPU 和内存的就绪节点，请调小 CPU 或内存，或改选节点分组。（${detail}）`
        return { cpu: fit, memory: fit }
      }
      if (MINIMUM_DETAIL.test(detail)) {
        const cores = parseQuantity(form.cpu)
        const bytes = parseQuantity(form.memory)
        const errors: ProfileErrors = {}
        if (cores === null || cores < MIN_PROFILE_CPU_CORES) errors.cpu = `CPU 至少 100m。（${detail}）`
        if (bytes === null || bytes < MIN_PROFILE_MEMORY_BYTES) errors.memory = `内存至少 256Mi。（${detail}）`
        return Object.keys(errors).length > 0 ? errors : { cpu: `CPU 至少 100m，内存至少 256Mi。（${detail}）` }
      }
      if (/egress policy/i.test(detail)) return on('egressPolicy')
      return /image/i.test(detail) ? on('imageId') : null
    }
    default:
      return null
  }
}

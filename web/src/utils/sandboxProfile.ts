import type { EgressEndpoint, SandboxProfile } from '@labweaver/client-sdk'

/** Editable profile fields as typed in the form; numbers stay strings until validated. */
export interface ProfileForm {
  name: string
  imageDigest: string
  cpu: string
  memory: string
  diskGiB: string
  runtimeClass: string
  /** One `cidr port` per line. */
  egressExtra: string
  maxTimeoutSeconds: string
  idleDefaultSeconds: string
  idleMaxSeconds: string
  lifetimeDefaultSeconds: string
  lifetimeMaxSeconds: string
  maxActivePerSubject: string
  enabled: boolean
}

export const SANDBOX_RUNTIME_CLASS = 'labweaver-sandbox'
export const MAX_EXECUTION_TIMEOUT_SECONDS = 3600

export function profileToForm(profile: SandboxProfile): ProfileForm {
  return {
    name: profile.name,
    imageDigest: profile.imageDigest,
    cpu: profile.cpu,
    memory: profile.memory,
    diskGiB: String(profile.diskGiB),
    runtimeClass: profile.runtimeClass,
    egressExtra: profile.egressExtra.map((endpoint) => `${endpoint.cidr} ${endpoint.port}`).join('\n'),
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
    imageDigest: '',
    cpu: '1',
    memory: '2Gi',
    diskGiB: '5',
    runtimeClass: SANDBOX_RUNTIME_CLASS,
    egressExtra: '',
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

const IPV4_CIDR = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\/(\d{1,2})$/

function parseEgress(text: string): EgressEndpoint[] | string {
  const endpoints: EgressEndpoint[] = []
  for (const [index, raw] of text.split('\n').entries()) {
    const line = raw.trim()
    if (!line) continue
    const [cidr, port, ...rest] = line.split(/\s+/)
    const match = IPV4_CIDR.exec(cidr ?? '')
    const octetsValid = match?.slice(1, 5).every((octet) => Number(octet) <= 255) && Number(match?.[5]) <= 32
    const portNumber = Number(port)
    if (!match || !octetsValid || rest.length > 0 || !Number.isInteger(portNumber) || portNumber < 1 || portNumber > 65535) {
      return `第 ${index + 1} 行格式应为“CIDR 端口”，例如 49.52.27.63/32 11434。`
    }
    endpoints.push({ cidr, port: portNumber })
  }
  return endpoints
}

/**
 * The same limits sandbox-service enforces on a profile
 * (`SandboxProfile::validate`), checked before submitting so the form can
 * point at the field. The server still decides.
 */
export function validateProfileForm(form: ProfileForm, revision: number): { profile: SandboxProfile } | { errors: ProfileErrors } {
  const errors: ProfileErrors = {}
  const name = form.name.trim()
  if (!/^[a-z0-9-]{1,63}$/.test(name)) errors.name = '名称只能包含小写字母、数字和连字符，最长 63 个字符。'
  const digest = form.imageDigest.trim()
  if (!/@sha256:[0-9a-fA-F]{64}$/.test(digest)) errors.imageDigest = '镜像必须以 @sha256:<64 位十六进制摘要> 固定版本。'
  if (!form.cpu.trim()) errors.cpu = '请填写 CPU，例如 1 或 500m。'
  if (!form.memory.trim()) errors.memory = '请填写内存，例如 2Gi。'
  const disk = positiveInteger(form.diskGiB)
  if (disk === null) errors.diskGiB = '磁盘必须是正整数 GiB。'
  if (form.runtimeClass.trim() !== SANDBOX_RUNTIME_CLASS) errors.runtimeClass = `运行时只能是 ${SANDBOX_RUNTIME_CLASS}（gVisor）。`
  const egress = parseEgress(form.egressExtra)
  if (typeof egress === 'string') errors.egressExtra = egress
  const maxTimeout = positiveInteger(form.maxTimeoutSeconds)
  if (maxTimeout === null || maxTimeout > MAX_EXECUTION_TIMEOUT_SECONDS) errors.maxTimeoutSeconds = `命令时限上限必须在 1 到 ${MAX_EXECUTION_TIMEOUT_SECONDS} 秒之间。`
  const idleDefault = positiveInteger(form.idleDefaultSeconds)
  const idleMax = positiveInteger(form.idleMaxSeconds)
  if (idleMax === null) errors.idleMaxSeconds = '空闲上限必须是正整数秒。'
  if (idleDefault === null) errors.idleDefaultSeconds = '空闲默认值必须是正整数秒。'
  else if (idleMax !== null && idleDefault > idleMax) errors.idleDefaultSeconds = '空闲默认值不能超过空闲上限。'
  const lifetimeDefault = positiveInteger(form.lifetimeDefaultSeconds)
  const lifetimeMax = positiveInteger(form.lifetimeMaxSeconds)
  if (lifetimeMax === null) errors.lifetimeMaxSeconds = '存活上限必须是正整数秒。'
  if (lifetimeDefault === null) errors.lifetimeDefaultSeconds = '存活默认值必须是正整数秒。'
  else if (lifetimeMax !== null && lifetimeDefault > lifetimeMax) errors.lifetimeDefaultSeconds = '存活默认值不能超过存活上限。'
  const maxActive = positiveInteger(form.maxActivePerSubject)
  if (maxActive === null) errors.maxActivePerSubject = '每个用户的并发会话数必须是正整数。'
  if (Object.keys(errors).length > 0 || typeof egress === 'string') return { errors }
  return {
    profile: {
      name,
      revision,
      imageDigest: digest,
      cpu: form.cpu.trim(),
      memory: form.memory.trim(),
      diskGiB: disk as number,
      runtimeClass: SANDBOX_RUNTIME_CLASS,
      egressExtra: egress,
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

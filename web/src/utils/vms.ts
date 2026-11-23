import type { CreateResource, EffectiveProjectRole, Image, NodeGroup, Resource } from '@labweaver/client-sdk'
import { validMemoryQuantity } from '@/utils/quantity'

/**
 * `contracts::resource::VmResourceSpec`. The generated SDK types
 * `CreateResource.spec`/`Resource.spec` as untyped JSON (no VM schema is
 * published), so this mirror is the one place the page shapes a VM spec.
 */
export interface VmSpec {
  imageId: string
  cpu: number
  memory: string
  systemDiskGiB: number
  firmware?: 'bios' | 'uefi'
  interfaces?: { name: string; networkId?: string | null }[]
  sshAuthorizedKeys?: string[]
  gpu?: { mode: 'vm_passthrough'; count: number } | null
  nodeGroup?: string | null
  egressPolicy: string
  start?: boolean
}

export interface VmForm {
  imageId: string
  cpu: string
  memory: string
  systemDiskGiB: string
  sshKeys: string
  /** `networkId` of each attached project network; the Pod network is always first. */
  networks: string[]
  nodeGroup: string
  egressPolicy: string
  gpuPassthrough: boolean
  start: boolean
}

export type VmErrors = Partial<Record<keyof VmForm, string>>

export function emptyVmForm(): VmForm {
  return { imageId: '', cpu: '2', memory: '4Gi', systemDiskGiB: '20', sshKeys: '', networks: [], nodeGroup: '', egressPolicy: '', gpuPassthrough: false, start: true }
}

const SSH_KEY_TYPES = ['ssh-ed25519', 'ssh-rsa', 'ecdsa-sha2-nistp256', 'ecdsa-sha2-nistp384', 'ecdsa-sha2-nistp521', 'sk-ssh-ed25519@openssh.com', 'sk-ecdsa-sha2-nistp256@openssh.com']

/** Same shape check as Resource `vm::valid_ssh_key`. */
export function validSshKey(line: string): boolean {
  const [kind, body] = line.split(' ')
  // eslint-disable-next-line no-control-regex
  return line.length <= 16 * 1024 && !/[\u0000-\u001f\u007f]/.test(line) && SSH_KEY_TYPES.includes(kind ?? '') && /^[A-Za-z0-9+/=]+$/.test(body ?? '')
}

/** Node groups with a free VM-passthrough GPU, restricted to `nodeGroup` when one is chosen. */
export function passthroughGroups(groups: readonly NodeGroup[], nodeGroup: string): string[] {
  return groups
    .filter((group) => (!nodeGroup || group.name === nodeGroup) && group.gpu.some((gpu) => gpu.mode === 'vm_passthrough' && gpu.allocatable > 0))
    .map((group) => group.name)
}

/** The checks `vm::authorize_create` applies before placement; the server still decides. */
export function validateVmForm(form: VmForm): { spec: VmSpec } | { errors: VmErrors } {
  const errors: VmErrors = {}
  if (!form.imageId) errors.imageId = '请选择一个可用的 VM 磁盘镜像。'
  const cpu = /^\d+$/.test(form.cpu) ? Number(form.cpu) : NaN
  if (!(cpu >= 1 && cpu <= 64)) errors.cpu = 'vCPU 为 1–64 的整数。'
  if (!validMemoryQuantity(form.memory)) errors.memory = '内存为正整数，可带 Ki/Mi/Gi/Ti，例如 4Gi。'
  const disk = /^\d+$/.test(form.systemDiskGiB) ? Number(form.systemDiskGiB) : NaN
  if (!(disk >= 1 && disk <= 4096)) errors.systemDiskGiB = '系统盘为 1–4096 的整数 GiB，且不小于镜像的虚拟大小。'
  const keys = form.sshKeys.split('\n').map((line) => line.trim()).filter(Boolean)
  if (keys.length > 32) errors.sshKeys = '最多 32 个公钥。'
  else {
    const bad = keys.findIndex((key) => !validSshKey(key))
    if (bad >= 0) errors.sshKeys = `第 ${bad + 1} 个公钥格式不正确，应为“类型 base64 [注释]”，例如 ssh-ed25519 AAAA… user@host。`
  }
  if (!form.egressPolicy) errors.egressPolicy = '请选择出网策略。'
  if (Object.keys(errors).length > 0) return { errors }
  return {
    spec: {
      imageId: form.imageId,
      cpu,
      memory: form.memory,
      systemDiskGiB: disk,
      interfaces: form.networks.length > 0
        ? [{ name: 'default' }, ...form.networks.map((networkId, index) => ({ name: `net${index + 1}`, networkId }))]
        : [],
      sshAuthorizedKeys: keys,
      gpu: form.gpuPassthrough ? { mode: 'vm_passthrough', count: 1 } : null,
      nodeGroup: form.nodeGroup || null,
      egressPolicy: form.egressPolicy,
      start: form.start,
    },
  }
}

/** A project-owned VM create request. */
export function vmCreateBody(projectId: string, clusterId: string, spec: VmSpec): CreateResource {
  return { projectId, clusterId, kind: 'vm', owner: { projectId, ownerService: 'project', ownerId: projectId }, spec: { ...spec } }
}

/** The VM spec of a listed resource, or null when the stored spec is not a VM spec. */
export function vmSpecOf(resource: Resource): VmSpec | null {
  const spec = resource.spec
  if (!spec || typeof spec !== 'object' || Array.isArray(spec)) return null
  const candidate = spec as Partial<VmSpec>
  return typeof candidate.imageId === 'string' && typeof candidate.cpu === 'number' && typeof candidate.memory === 'string' ? (candidate as VmSpec) : null
}

export function vmGpuLabel(resource: Resource): string {
  const gpu = vmSpecOf(resource)?.gpu
  return gpu ? `VM 直通 ×${gpu.count}` : '无'
}

/** What a member who can operate the project does about a quota wait; viewers do not see it. */
export const VM_QUOTA_HINT = '停止或删除其他资源，或请管理员调整项目配额。'

/** A VM Kubernetes keeps from starting because the project Namespace quota cannot admit it. */
export function vmWaitingForQuota(resource: Resource): boolean {
  return resource.status === 'creating' && resource.observation?.reason === 'quota_exceeded'
}

/** Quota resource names in a KubeVirt/Kubernetes `exceeded quota` message, and the Chinese name of each. */
const QUOTA_RESOURCE_LABEL: [RegExp, string][] = [
  [/\b(?:requests|limits)\.cpu\b/, 'CPU'],
  [/\b(?:requests|limits)\.memory\b/, '内存'],
  [/\brequests\.storage\b|\bpersistentvolumeclaims\b/, '存储'],
  [/\bcount\/virtualmachines(?:\.kubevirt\.io)?\b/, '虚拟机数量'],
]

/**
 * Chinese summary of a quota wait, naming the project quota(s) the platform's
 * message reports as short. The message itself (Pod/PVC/ResourceQuota names
 * and KubeVirt overhead) is never shown to members.
 */
export function vmQuotaSummary(message: string | null | undefined): string {
  const text = message ?? ''
  const labels = QUOTA_RESOURCE_LABEL.filter(([pattern]) => pattern.test(text)).map(([, label]) => label)
  if (labels.length === 0) return '项目配额不足'
  const names = labels.join('、')
  return `项目${/^[A-Za-z]/.test(names) ? ' ' : ''}${names}${/[A-Za-z]$/.test(names) ? ' ' : ''}配额不足`
}

/** A VM whose launcher Pod no node can take right now (KubeVirt `PodScheduled=False`, reason `Unschedulable`). */
export function vmWaitingForNodes(resource: Resource): boolean {
  return resource.status === 'creating' && resource.observation?.reason === 'Unschedulable'
}

/** Chinese summary of a scheduler wait from the `Insufficient …` items of its message. */
export function vmCapacitySummary(message: string | null | undefined): string {
  const text = message ?? ''
  const missing: string[] = []
  if (/Insufficient nvidia\.com\/(?!gpu)/.test(text)) missing.push('直通 GPU 都在使用中')
  if (/Insufficient cpu\b/.test(text)) missing.push('CPU 不足')
  if (/Insufficient memory\b/.test(text)) missing.push('内存不足')
  const reason = missing.length > 0 ? missing.join('、') : '暂时没有满足要求的节点'
  return `${reason}，资源释放后自动启动；也可以删除这台 VM。`
}

export const LXC_VM_DISK_REASON = 'LXC 虚拟机磁盘不含 SSH 服务且需要 UEFI，请使用官方 Ubuntu cloud 镜像'

/** VM disks imported from Linux Containers, which Resource refuses for VMs (`vm::check_image_source`). */
export function lxcVmDisk(image: Pick<Image, 'kind' | 'source'>): boolean {
  return image.kind === 'vm_disk' && 'lxc' in image.source
}

/** VMI phase when the VM runs, else the resource status. */
export function vmStateLabel(resource: Resource): string {
  const phase = resource.observation?.phase
  if (resource.status === 'ready' && phase) return phase === 'Running' ? '运行中' : phase
  if (vmWaitingForQuota(resource)) return '等待配额'
  if (vmWaitingForNodes(resource)) return '等待资源'
  switch (resource.status) {
    case 'creating': return '创建中'
    case 'ready': return '运行中'
    case 'stopped': return '已停止'
    case 'deleting': return '删除中'
    case 'deleted': return '已删除'
    case 'failed': return '失败'
    default: return '未知'
  }
}

/** Consoles, tunnels and lifecycle actions need owner or editor; viewers only read. */
export function canOperateVm(role: EffectiveProjectRole | null | undefined): boolean {
  return role === 'owner' || role === 'editor' || role === 'platform_admin'
}

export function sshHint(resourceId: string): string {
  return `lw vm ssh ${resourceId} -- -l ubuntu`
}


/** Detail of Resource `vm::check_image_source`. */
const LXC_IMAGE_DETAIL = /^LXC VM images/i

/**
 * The form field a Resource VM rejection is about, from its code and fixed
 * detail texts, with the Chinese message to show there when the page's
 * general reading of the code does not fit the field.
 */
export function vmProblemField(code: string, detail: string): { field: keyof VmForm; message?: string } | null {
  switch (code) {
    case 'egress_unavailable':
      return { field: 'egressPolicy' }
    case 'capability_unavailable':
      if (LXC_IMAGE_DETAIL.test(detail)) return { field: 'imageId', message: `${LXC_VM_DISK_REASON}。（${detail}）` }
      if (/GPU/.test(detail)) return { field: 'gpuPassthrough' }
      return /node/i.test(detail) ? { field: 'nodeGroup' } : null
    case 'invalid_argument':
      if (/systemDiskGiB/.test(detail)) return { field: 'systemDiskGiB' }
      if (/egress policy/i.test(detail)) return { field: 'egressPolicy' }
      return /image/i.test(detail) ? { field: 'imageId' } : null
    default:
      return null
  }
}
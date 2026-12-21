import type { ContainerProfile, ContainerResourceSpec, Image, Resource, SandboxProfile, TemplateResource, TemplateVersion, Workspace, WorkspaceTemplateInput } from '@labweaver/client-sdk'
import { shortId } from '@/utils/format'
import { parseQuantity, validMemoryQuantity } from '@/utils/quantity'
import { MIN_PROFILE_MEMORY_BYTES } from '@/utils/sandboxProfile'

export const WORKSPACE_STATUS_LABEL: Record<string, string> = {
  creating: '创建中',
  ready: '就绪',
  stopped: '已停止',
  deleting: '删除中',
  failed: '创建失败',
  upgrade_failed: '升级失败',
  deleted: '已删除',
}
export function workspaceStateLabel(status: string): string {
  return WORKSPACE_STATUS_LABEL[status] ?? status
}
/** Workspace statuses that still need polling: creation runs asynchronously. */
export function workspaceTransitional(workspace: Pick<Workspace, 'status'>): boolean {
  return workspace.status === 'creating'
}
export const TEMPLATE_VISIBILITY_LABEL: Record<string, string> = {
  platform: '平台模板',
  project: '项目模板',
  course: '课程模板',
}
export function templateVisibilityLabel(visibility: string | null | undefined): string {
  if (!visibility) return TEMPLATE_VISIBILITY_LABEL.platform
  return TEMPLATE_VISIBILITY_LABEL[visibility] ?? visibility
}
export interface TemplateGroup {
  key: string
  name: string
  /** Versions newest first, ordered by creation time then version string. */
  versions: TemplateVersion[]
  latest: TemplateVersion
}
export function groupTemplates(versions: readonly TemplateVersion[]): TemplateGroup[] {
  const groups = new Map<string, TemplateVersion[]>()
  for (const version of versions) {
    const key = `${version.visibility ?? 'platform'}:${version.ownerId ?? ''}:${version.name}`
    const list = groups.get(key)
    if (list) list.push(version)
    else groups.set(key, [version])
  }
  const sorted = [...groups.entries()].map(([key, list]) => {
    const ordered = list.sort((a, b) => {
      const byTime = b.createdAt.localeCompare(a.createdAt)
      return byTime !== 0 ? byTime : b.version.localeCompare(a.version)
    })
    return { key, name: ordered[0].name, versions: ordered, latest: ordered[0] }
  })
  return sorted.sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))
}
export function availableToProject(version: TemplateVersion, projectId: string | null): boolean {
  if (version.visibility === 'course') return false
  return version.visibility !== 'project' || (!!projectId && version.ownerId === projectId)
}
export function sharedDirectoryLabel(version: Pick<TemplateVersion, 'sharedDirectory'>): string {
  const directory = version.sharedDirectory
  return directory ? `${directory.sizeGiB} GiB · ${workspaceBackingLabel(directory.backing ?? 'local')}` : '5 GiB · 本地存储（默认）'
}
export function templateVersionLabel(version: Pick<TemplateVersion, 'name' | 'version'>): string {
  return `${version.name} ${version.version}`
}
export function workspaceTemplateLabel(workspace: Pick<Workspace, 'templateVersionId'>, versions: readonly TemplateVersion[]): string {
  if (!workspace.templateVersionId) return '无模板'
  const found = versions.find((version) => version.id === workspace.templateVersionId)
  return found ? templateVersionLabel(found) : shortId(workspace.templateVersionId)
}
export const RESOURCE_KIND_LABEL: Record<string, string> = {
  container: '容器',
  vm: '虚拟机',
  task: '任务',
  network: '网络',
  volume: '存储卷',
}
export function resourceKindLabel(kind: string): string {
  return RESOURCE_KIND_LABEL[kind] ?? kind
}
const RESOURCE_STATE_LABEL: Record<string, string> = {
  creating: '创建中',
  ready: '运行中',
  stopped: '已停止',
  deleting: '删除中',
  deleted: '已删除',
  failed: '失败',
  unknown: '未知',
}
export function resourceStateLabel(resource: Resource): string {
  return RESOURCE_STATE_LABEL[resource.status] ?? resource.status
}
/** Pill tone for a workspace status; undefined keeps the pill's own colour logic. */
export function workspaceStatusTone(status: string): 'success' | 'error' | undefined {
  if (status === 'ready') return 'success'
  if (status === 'failed' || status === 'upgrade_failed') return 'error'
  return undefined
}
export function workspaceBackingLabel(backing: string | null | undefined): string {
  if (!backing) return '—'
  return backing === 'network' ? '网络存储（全部成员为虚拟机）' : '本地存储'
}
const UPGRADE_ACTION_LABEL: Record<string, string> = {
  create: '新增',
  update: '变更规格',
  patch: '变更规格',
  unbind: '解除绑定',
  delete: '删除',
  restart: '重启',
  unchanged: '不变',
}
export function upgradeActionLabel(action: string): string {
  return UPGRADE_ACTION_LABEL[action] ?? action
}
export function memberIpLabels(resource: Resource | null): string {
  if (!resource) return '—'
  const addresses = resource.observation?.ipAddresses ?? []
  return addresses.length > 0 ? addresses.join('、') : '—'
}
/**
 * Deleting a Workspace repeats its name; the server rejects any other value.
 * Returns the message to show, or null when the typed name matches.
 */
export function workspaceNameMismatch(name: string, typed: string): string | null {
  const trimmed = typed.trim()
  if (!trimmed) return '请输入工作区名称以确认删除。'
  if (trimmed !== name) return `名称不一致：需要与“${name}”完全相同。`
  return null
}

/** JSON prefill for publishing a new version of an existing template family. */
export function templateInputJson(version: TemplateVersion): string {
  const { name, parameters, resources, sharedDirectory } = version
  return JSON.stringify({ name, version: version.version, parameters, sharedDirectory, resources }, null, 2)
}

/** Template resources take a snapshot, not a Sandbox session or its TTL settings. */
export function containerProfile(profile: SandboxProfile, imageId = profile.imageId): ContainerProfile {
  const { name, cpu, memory, diskGiB, sudo, dockerMode, gpu, nodeGroup, egressPolicy, maxTimeoutSeconds } = profile
  return { name, imageId, cpu, memory, diskGiB, sudo, dockerMode, gpu, nodeGroup, egressPolicy, maxTimeoutSeconds }
}
export function imageMismatch(profile: ContainerProfile, image: Image | undefined): string | null {
  if (!image) return '所选镜像不可用，请选择此项目可见的容器镜像。'
  if (profile.sudo && image.capabilities?.sudo !== 'ok') return '此规格需要 sudo，请换用自检支持 sudo 的镜像，或改选其他规格。'
  if (profile.dockerMode && profile.dockerMode !== 'none' && image.capabilities?.docker !== 'ok') return '此规格需要 Docker，请换用自检支持 Docker 的镜像，或改选其他规格。'
  return null
}
export function profileSummary(profile: ContainerProfile): string {
  const gpu = profile.gpu ? ` · ${profile.gpu.mode === 'time_slice' ? '时间片' : '独占'} GPU × ${profile.gpu.count}` : ''
  return `${profile.name} · CPU ${profile.cpu} · 内存 ${profile.memory} · 磁盘 ${profile.diskGiB} GiB${gpu}`
}

// The template stores base memory. Only Resource adds the desktop budget to the runtime profile.
const DESKTOP_BYTES = 1n << 30n
const MAX_MEMORY_BYTES = (1n << 63n) - 1n
export function desktopMemory(base: string): string | null {
  if (!validMemoryQuantity(base)) return null
  const digits = base.replace(/[KMGT]i$/, '')
  if (digits.length > 19) return null
  const bytes = BigInt(digits) * BigInt(parseQuantity(`1${base.slice(digits.length)}`)!)
  const total = bytes + DESKTOP_BYTES
  if (bytes < MIN_PROFILE_MEMORY_BYTES || total > MAX_MEMORY_BYTES) return null
  const mib = 1n << 20n
  return total % mib === 0n ? `${total / mib}Mi` : `${total} 字节`
}
export const DESKTOP_MEMORY_ERROR = '请使用至少 256Mi 的正整数基础内存（字节或 Ki/Mi/Gi/Ti），加上桌面 1 GiB 后总量不得超过 9223372036854775807 字节。'
export function templateMemberSummary(resource: TemplateResource) {
  const profile = memberProfile(resource)
  if (!profile) return resourceKindLabel(resource.kind)
  const summary = profileSummary(profile)
  if (!isPlainObject(resource.spec) || resource.spec.desktop !== true) return summary
  const total = desktopMemory(profile.memory)
  return `${summary} · 桌面另加 1 GiB · 总内存 ${total ?? '待核对'}`
}

export interface TemplateMember {
  key: number
  resource: TemplateResource & { spec: Partial<Pick<ContainerResourceSpec, 'profile' | 'desktop'>> }
  // Refer to rows rather than editable names, including during a rename.
  requires: number[]
}
export interface TemplateDraft {
  name: string
  version: string
  parameters?: WorkspaceTemplateInput['parameters']
  sharedDirectory?: WorkspaceTemplateInput['sharedDirectory']
  resources: TemplateMember[]
}
export function newMember(key: number, name: string, profile?: ContainerProfile): TemplateMember {
  return { key, resource: { name, kind: 'container', spec: { profile }, deletePolicy: 'delete' }, requires: [] }
}
export function newTemplate(): TemplateDraft {
  return { name: '', version: 'v1', sharedDirectory: { sizeGiB: 5, backing: 'local' }, resources: [newMember(0, 'dev')] }
}
export function templateFromDraft(draft: TemplateDraft): WorkspaceTemplateInput {
  const names = new Map(draft.resources.map(({ key, resource }) => [key, resource.name]))
  const resources = draft.resources.map(({ resource, requires }) => {
    if (!resource.dependsOn && !requires.length) return resource
    return { ...resource, dependsOn: requires.map((key) => names.get(key)!) }
  })
  return { ...draft, resources }
}
export function memberProfile(resource: TemplateResource): ContainerProfile | null {
  if (resource.kind !== 'container' || !isPlainObject(resource.spec)) return null
  const p = resource.spec.profile
  if (!isPlainObject(p) || typeof p.imageId !== 'string' || typeof p.name !== 'string'
    || typeof p.cpu !== 'string' || typeof p.memory !== 'string' || typeof p.diskGiB !== 'number'
    || typeof p.maxTimeoutSeconds !== 'number' || typeof p.egressPolicy !== 'string') return null
  return p as ContainerProfile
}
/** Never flatten arbitrary specs, parameters or managed image references into a basic form. */
export function draftFromTemplate(input: WorkspaceTemplateInput): TemplateDraft | null {
  if (Object.keys(input.parameters ?? {}).length || !input.resources.length || input.sharedDirectory?.backing === 'network') return null
  const keys = new Map(input.resources.map((resource, index) => [resource.name, index]))
  const resources: TemplateMember[] = []
  for (const [key, resource] of input.resources.entries()) {
    const profile = memberProfile(resource)
    if (!profile || profile.imageName || !isPlainObject(resource.spec)) return null
    for (const [field, value] of Object.entries(resource.spec)) {
      if (field === 'profile' || (field === 'maxExpiresAt' && value == null)) continue
      if (field === 'desktop' && typeof value === 'boolean') continue
      if (field === 'env' && isPlainObject(value) && !Object.keys(value).length) continue
      if (['ports', 'volumes', 'interfaces', 'secretEnvNames'].includes(field) && Array.isArray(value) && !value.length) continue
      return null
    }
    resources.push({
      key,
      resource: { ...resource, spec: { ...resource.spec, profile } },
      requires: resource.dependsOn?.map((name) => keys.get(name)!) ?? [],
    })
  }
  return { ...input, resources }
}
const TEMPLATE_RESOURCE_KINDS = ['container', 'vm', 'task', 'volume', 'network']
const TEMPLATE_DELETE_POLICIES = ['delete', 'retain']
const TEMPLATE_BACKINGS = ['local', 'network']
function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
/**
 * Client-side shape check mirroring the server's template validation, so the
 * editor reports obvious mistakes before spending a request. The server stays
 * authoritative for the rest (parameter pointers, virtiofs, placement).
 */
export function validateTemplateInput(text: string): { ok: true; input: WorkspaceTemplateInput } | { ok: false; error: string } {
  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  } catch (error) {
    return { ok: false, error: `JSON 解析失败：${error instanceof Error ? error.message : String(error)}` }
  }
  return validateTemplateDefinition(parsed)
}
export function validateTemplateDefinition(parsed: unknown): { ok: true; input: WorkspaceTemplateInput } | { ok: false; error: string } {
  if (!isPlainObject(parsed)) return { ok: false, error: '模板必须是一个 JSON 对象。' }
  if (typeof parsed.name !== 'string' || !parsed.name.trim()) return { ok: false, error: 'name 必须是非空字符串。' }
  if (typeof parsed.version !== 'string' || !parsed.version.trim()) return { ok: false, error: 'version 必须是非空字符串。' }
  if (!Array.isArray(parsed.resources)) return { ok: false, error: 'resources 必须是数组。' }
  const names = new Set<string>()
  for (const [index, item] of parsed.resources.entries()) {
    const at = `/resources/${index}`
    if (!isPlainObject(item)) return { ok: false, error: `${at} 必须是对象。` }
    if (typeof item.name !== 'string' || !item.name.trim()) return { ok: false, error: `${at}/name 必须是非空字符串。` }
    if (item.name === 'project-work' || item.name === '$cluster') return { ok: false, error: `${at}/name 不能是保留名 ${item.name}。` }
    if (names.has(item.name)) return { ok: false, error: `${at}/name 重复：${item.name}。` }
    names.add(item.name)
    if (typeof item.kind !== 'string' || !TEMPLATE_RESOURCE_KINDS.includes(item.kind)) {
      return { ok: false, error: `${at}/kind 必须是 ${TEMPLATE_RESOURCE_KINDS.join('、')} 之一。` }
    }
    if (!isPlainObject(item.spec)) return { ok: false, error: `${at}/spec 必须是对象。` }
    if (item.kind === 'container') {
      if ('desktop' in item.spec && typeof item.spec.desktop !== 'boolean') {
        return { ok: false, error: `${at}/spec/desktop 必须是 true 或 false。` }
      }
      if ('desktopBaseMemory' in item.spec) {
        return { ok: false, error: `${at}/spec/desktopBaseMemory 是运行时字段，请移除并将基础内存写入 profile.memory。` }
      }
      if (item.spec.desktop && isPlainObject(item.spec.profile) && typeof item.spec.profile.memory === 'string' && !desktopMemory(item.spec.profile.memory)) {
        return { ok: false, error: `${at}/spec/profile/memory：${DESKTOP_MEMORY_ERROR}` }
      }
    }
    if (item.kind === 'vm' && item.guestSupportsVirtiofs !== true) {
      return { ok: false, error: `${at}/guestSupportsVirtiofs：请确认客户机支持 virtiofs 后设为 true。` }
    }
    if (item.kind === 'container' && Array.isArray(item.spec.volumes) && item.spec.volumes.some((volume) => volume?.mountPath === '/workspace')) {
      return { ok: false, error: `${at}/spec/volumes：/workspace 由平台挂载，请移除重复挂载。` }
    }
    if (typeof item.deletePolicy !== 'string' || !TEMPLATE_DELETE_POLICIES.includes(item.deletePolicy)) {
      return { ok: false, error: `${at}/deletePolicy 必须是 delete 或 retain。` }
    }
    if (item.dependsOn !== undefined && (!Array.isArray(item.dependsOn) || item.dependsOn.some((dependency) => typeof dependency !== 'string'))) {
      return { ok: false, error: `${at}/dependsOn 必须是字符串数组。` }
    }
  }
  const dependencies = new Map<string, string[]>()
  for (const item of parsed.resources as TemplateResource[]) {
    const targets = item.dependsOn ?? []
    if (targets.some((target) => !names.has(target) || target === item.name) || new Set(targets).size !== targets.length) {
      return { ok: false, error: `成员「${item.name}」只能依赖其他已定义的成员，且不可重复选择。` }
    }
    dependencies.set(item.name, targets)
  }
  const visiting = new Set<string>()
  function cyclic(name: string): boolean {
    if (visiting.has(name)) return true
    const targets = dependencies.get(name)
    if (!targets) return false
    visiting.add(name)
    if (targets.some(cyclic)) return true
    visiting.delete(name)
    dependencies.delete(name)
    return false
  }
  for (const name of names) {
    if (cyclic(name)) return { ok: false, error: `成员「${name}」的依赖链存在循环，请取消相互依赖。` }
  }
  if (parsed.sharedDirectory !== undefined && parsed.sharedDirectory !== null) {
    const directory = parsed.sharedDirectory
    if (!isPlainObject(directory)) return { ok: false, error: 'sharedDirectory 必须是对象。' }
    if (typeof directory.sizeGiB !== 'number' || !Number.isInteger(directory.sizeGiB) || directory.sizeGiB <= 0 || directory.sizeGiB > 4294967295) {
      return { ok: false, error: 'sharedDirectory/sizeGiB 必须是正整数。' }
    }
    if (directory.backing === 'network' && parsed.resources.some((item) => item.kind === 'container')) {
      return { ok: false, error: '容器成员只能使用本地共享目录，请将 sharedDirectory/backing 改为 local。' }
    }
    if (directory.backing !== undefined && (typeof directory.backing !== 'string' || !TEMPLATE_BACKINGS.includes(directory.backing))) {
      return { ok: false, error: 'sharedDirectory/backing 必须是 local 或 network。' }
    }
  }
  if (parsed.parameters !== undefined && !isPlainObject(parsed.parameters)) {
    return { ok: false, error: 'parameters 必须是对象。' }
  }
  if (isPlainObject(parsed.parameters)) {
    for (const [key, parameter] of Object.entries(parsed.parameters)) {
      if (!key || !isPlainObject(parameter) || !Array.isArray(parameter.fields) || !parameter.fields.length) {
        return { ok: false, error: `参数「${key}」必须有名称，并在 fields 中指定至少一个成员字段。` }
      }
    }
  }
  return { ok: true, input: parsed as WorkspaceTemplateInput }
}
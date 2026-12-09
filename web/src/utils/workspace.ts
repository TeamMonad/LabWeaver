import type { Resource, TemplateVersion, Workspace, WorkspaceTemplateInput } from '@labweaver/client-sdk'
import { shortId } from '@/utils/format'

export const WORKSPACE_STATUS_LABEL: Record<string, string> = {
  creating: '创建中',
  ready: '就绪',
  stopped: '已停止',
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
  if (!visibility) return '未标记'
  return TEMPLATE_VISIBILITY_LABEL[visibility] ?? visibility
}
export interface TemplateGroup {
  /** Template name shared by every version row. */
  name: string
  /** Versions newest first, ordered by creation time then version string. */
  versions: TemplateVersion[]
  latest: TemplateVersion
}
export function groupTemplates(versions: readonly TemplateVersion[]): TemplateGroup[] {
  const groups = new Map<string, TemplateVersion[]>()
  for (const version of versions) {
    const list = groups.get(version.name)
    if (list) list.push(version)
    else groups.set(version.name, [version])
  }
  const sorted = [...groups.entries()].map(([name, list]) => {
    const ordered = [...list].sort((a, b) => {
      const byTime = b.createdAt.localeCompare(a.createdAt)
      return byTime !== 0 ? byTime : b.version.localeCompare(a.version)
    })
    return { name, versions: ordered, latest: ordered[0] }
  })
  return sorted.sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))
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
  const input: Record<string, unknown> = { name: version.name, version: version.version }
  if (version.parameters && Object.keys(version.parameters).length > 0) input.parameters = version.parameters
  if (version.sharedDirectory) input.sharedDirectory = version.sharedDirectory
  input.resources = version.resources
  return JSON.stringify(input, null, 2)
}
export const TEMPLATE_INPUT_STARTER = JSON.stringify(
  { name: '', version: 'v1', parameters: {}, resources: [] },
  null,
  2,
)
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
  if (!isPlainObject(parsed)) return { ok: false, error: '模板必须是一个 JSON 对象。' }
  if (typeof parsed.name !== 'string' || !parsed.name.trim()) return { ok: false, error: 'name 必须是非空字符串。' }
  if (typeof parsed.version !== 'string' || !parsed.version.trim()) return { ok: false, error: 'version 必须是非空字符串。' }
  if (!Array.isArray(parsed.resources)) return { ok: false, error: 'resources 必须是数组。' }
  const names = new Set<string>()
  for (const [index, item] of parsed.resources.entries()) {
    const at = `/resources/${index}`
    if (!isPlainObject(item)) return { ok: false, error: `${at} 必须是对象。` }
    if (typeof item.name !== 'string' || !item.name.trim()) return { ok: false, error: `${at}/name 必须是非空字符串。` }
    if (item.name === 'project-work') return { ok: false, error: `${at}/name 不能是保留名 project-work。` }
    if (names.has(item.name)) return { ok: false, error: `${at}/name 重复：${item.name}。` }
    names.add(item.name)
    if (typeof item.kind !== 'string' || !TEMPLATE_RESOURCE_KINDS.includes(item.kind)) {
      return { ok: false, error: `${at}/kind 必须是 ${TEMPLATE_RESOURCE_KINDS.join('、')} 之一。` }
    }
    if (!isPlainObject(item.spec)) return { ok: false, error: `${at}/spec 必须是对象。` }
    if (typeof item.deletePolicy !== 'string' || !TEMPLATE_DELETE_POLICIES.includes(item.deletePolicy)) {
      return { ok: false, error: `${at}/deletePolicy 必须是 delete 或 retain。` }
    }
    if (item.dependsOn !== undefined && (!Array.isArray(item.dependsOn) || item.dependsOn.some((dependency) => typeof dependency !== 'string'))) {
      return { ok: false, error: `${at}/dependsOn 必须是字符串数组。` }
    }
  }
  if (parsed.sharedDirectory !== undefined && parsed.sharedDirectory !== null) {
    const directory = parsed.sharedDirectory
    if (!isPlainObject(directory)) return { ok: false, error: 'sharedDirectory 必须是对象。' }
    if (typeof directory.sizeGiB !== 'number' || !Number.isInteger(directory.sizeGiB) || directory.sizeGiB <= 0) {
      return { ok: false, error: 'sharedDirectory/sizeGiB 必须是正整数。' }
    }
    if (directory.backing !== undefined && (typeof directory.backing !== 'string' || !TEMPLATE_BACKINGS.includes(directory.backing))) {
      return { ok: false, error: 'sharedDirectory/backing 必须是 local 或 network。' }
    }
  }
  if (parsed.parameters !== undefined && !isPlainObject(parsed.parameters)) {
    return { ok: false, error: 'parameters 必须是对象。' }
  }
  return { ok: true, input: parsed as WorkspaceTemplateInput }
}
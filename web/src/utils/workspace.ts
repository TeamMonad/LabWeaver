import type { Resource, TemplateVersion, Workspace } from '@labweaver/client-sdk'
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
import type { Violation } from '@labweaver/client-sdk'
import type { RouteLocationRaw } from 'vue-router'

/** An object that still refers to a project or organization. */
export interface ProjectReference {
  service: string
  kind: string
  objectId: string
}

/**
 * The project references of a refused delete: Supervisor reports each one as a
 * violation with field `projectReference` and message `<service> <kind> <objectId>`
 * (`contracts::platform::ProjectReference::violation`).
 */
export function projectReferencesOf(violations: readonly Violation[] | undefined): ProjectReference[] {
  return (violations ?? []).flatMap((violation) => {
    if (violation.field !== 'projectReference') return []
    const [service, kind, objectId, ...rest] = violation.message.split(' ')
    return service && kind && objectId && rest.length === 0 ? [{ service, kind, objectId }] : []
  })
}

/**
 * Chinese names of the `kind`s the per-service `project_references` views
 * report (supervisor `store::project_references`). `billing_*` kinds are
 * objects of another project that bill to this one.
 */
const KIND_LABEL: Record<string, string> = {
  container: '容器',
  vm: '虚拟机',
  task: '任务',
  volume: '数据卷',
  network: '网络',
  artifact: '产物',
  billing_resource: '计费到本项目的资源',
  credit_account: 'Credits 账户（余额不为 0）',
  usage_interval: '未结算的用量',
  billing_usage_interval: '计费到本项目的未结算用量',
  charge: '扣费记录',
  billing_charge: '计费到本项目的扣费记录',
  sandbox: 'Sandbox 会话',
  billing_sandbox: '计费到本项目的 Sandbox 会话',
  workspace: '工作区',
  course: '课程',
  group: '小组',
  experiment: '实验',
  assignment: '作业',
  consumer: '应用接入',
  billing_project: '以本项目计费的项目',
  external_subject: '外部用户映射',
  // References that keep an organization from being deleted.
  organization: '下级组织',
  project: '项目',
}

export function projectReferenceLabel(reference: ProjectReference): string {
  return KIND_LABEL[reference.kind] ?? `${reference.service} ${reference.kind}`
}

/** The page that shows the referencing object, when one exists for an object of `projectId`. */
export function projectReferenceLink(reference: ProjectReference, projectId: string): RouteLocationRaw | null {
  const query = { projectId }
  switch (reference.kind) {
    case 'sandbox':
      return { path: `/sandboxes/${reference.objectId}`, query }
    case 'vm':
      return { path: `/resources/vms/${reference.objectId}`, query }
    case 'task':
      return { path: `/resources/tasks/${reference.objectId}`, query }
    case 'network':
      return { path: '/resources/networks', query }
    case 'consumer':
      return { path: '/supervisor/clients' }
    default:
      return null
  }
}

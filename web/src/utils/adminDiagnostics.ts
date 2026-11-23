import type { Violation } from '@labweaver/client-sdk'
import { diagnosticFromError, extractProblemDetails, type DiagnosticViewModel } from '@/types/async'

/**
 * Chinese reasons for the Resource diagnostics the Supervisor pages act on. The
 * server detail (English, safe) is kept after the reason because it often names
 * the exact object, such as the stage holding node administration.
 */
const REASONS: Record<string, string> = {
  gpu_in_use: '该节点仍有 Pod 在使用 GPU，必须先删除它们才能切换模式。',
  gpu_mode_fixed: 'VM 直通 GPU 的模式固定，不能切换。',
  node_admin_elsewhere: '节点分组和 GPU 模式由其他环境统一管理，本环境不能修改。',
  policy_in_use: '仍有资源或运行规格使用该出网策略，不能删除。',
  cidr_excluded: 'CIDR 与平台保留网段重叠，不能放行。',
  capability_unavailable: '平台当前不提供这项能力。',
  conflict: '对象已被其他操作修改或仍被使用。',
  idempotency_conflict: '同一请求标识已用于不同的内容，请刷新后重新提交。',
  image_capability_missing: '所选镜像的自检没有报告这项能力。',
  egress_unavailable: '所选节点分组中没有可以直连出网的节点，不能使用这个出网策略。',
  quota_exceeded: '超出配额（项目配额或节点分组的队列配额）。',
  placement_conflict: '所选条件在同一个节点上无法同时满足。',
  execution_unsupported: '这种资源不支持该操作。',
  network_in_use: '仍有容器或 VM 在使用这个网络，不能删除。',
  profile_in_use: '仍有未删除的会话（含失败或删除中）使用该运行规格，不能删除。',
  cluster_not_found: '所选集群未在平台登记。',
  last_owner_required: '项目至少需要保留一名 owner。',
  consent_required: '需要先阅读并同意最新的使用规范和个人信息说明，这次操作没有执行。',
  account_disabled: '该账号已被平台管理员停用。',
  token_expired: '个人访问令牌已过期。',
  organization_pool_exhausted: '所选组织的资源池余量不足，项目没有创建。',
  csv_invalid: 'CSV 内容无法处理：格式、列数或行数不符合要求。',
  ssh_key_invalid: 'SSH 公钥无效或类型不受支持。',
}

export interface AdminFailure {
  diagnostic: DiagnosticViewModel
  /** Objects the server named as the reason (for example the resources still using an image). */
  references: Violation[]
}

export function adminFailure(error: unknown, fallbackCode: string, fallbackMessage: string): AdminFailure {
  const diagnostic = diagnosticFromError(error, fallbackCode, fallbackMessage)
  const reason = REASONS[diagnostic.code]
  // `makeDiagnostic` may already lead with the same reason (keeping the server detail after it).
  if (reason && !diagnostic.message.startsWith(reason)) diagnostic.message = diagnostic.message && diagnostic.message !== fallbackMessage ? `${reason}（${diagnostic.message}）` : reason
  return { diagnostic, references: extractProblemDetails(error)?.violations ?? [] }
}

/** Readable label of a server reference: `resourceId` and `pod` entries carry the object in `message`. */
export function referenceLabel(reference: Violation): string {
  switch (reference.field) {
    case 'resourceId':
      return `资源 ${reference.message}`
    case 'pod':
      return `Pod ${reference.message}`
    case 'sandboxId':
      return `会话 ${reference.message}`
    case 'sandboxProfile':
      return `运行规格 ${reference.message}`
    default:
      return `${reference.field}：${reference.message}`
  }
}

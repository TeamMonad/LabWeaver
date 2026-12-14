import type { ProblemDetails } from '@labweaver/client-sdk'
import { headerRequestId } from '@/api/requestId'
export interface DiagnosticViewModel {
  code: string
  traceId?: string
  requestId?: string
  status?: number
  message: string
  nextStep?: string
  helpLink?: string
  retryable: boolean
}
export type AsyncState<T> =
  | { kind: 'idle' }
  | { kind: 'loading'; message?: string }
  | { kind: 'success'; data: T }
  | { kind: 'empty' }
  | { kind: 'error'; diagnostic: DiagnosticViewModel }
  | { kind: 'blocked'; diagnostic: DiagnosticViewModel }
  | { kind: 'timeout'; diagnostic: DiagnosticViewModel }
  | { kind: 'conflict'; diagnostic: DiagnosticViewModel }
  | { kind: 'unauthorized'; diagnostic: DiagnosticViewModel }
  | { kind: 'revoked'; diagnostic: DiagnosticViewModel }
  | { kind: 'sse-gap'; diagnostic: DiagnosticViewModel }
function readableDiagnosticMessage(code: string, message: string): string {
  switch (code) {
    case 'LW_AUTH_CSRF_REJECTED':
      return '登录会话已在其他页面变化或安全校验已失效，这次操作没有执行。'
    case 'LW_SDK_SESSION_CHANGED':
      return '登录账号已变化，这次操作属于之前的账号，没有执行或结果已丢弃。'
    case 'LW_SDK_IDENTITY_UNCONFIRMED':
      return '暂时无法确认当前登录账号，这次操作没有执行。'
    case 'last_owner_required':
      return '项目至少需要保留一名 owner。'
    case 'consent_required':
      return '需要先阅读并同意最新的使用规范和个人信息说明，这次操作没有执行。'
    case 'account_disabled':
      return '该账号已被平台管理员停用。'
    case 'account_disabling':
      return '账号仍在停用中，会话尚未全部结束，请稍后重试。'
    case 'token_expired':
      return '个人访问令牌已过期。'
    case 'organization_pool_exhausted':
      return '所选组织的资源池余量不足，项目没有创建。'
    case 'ssh_key_duplicate':
      return '你已经登记过这把 SSH 公钥。'
    case 'org_rule_duplicate':
      return '这个 department 值已经有自动加入规则。'
    case 'organization_not_empty':
      return '组织仍有下级组织或项目，没有删除。'
    case 'pool_unconfigured':
      return '平台根池还没有设置上限，这次操作没有执行。'
    case 'course_pool_full':
      return '本课程同时运行的环境数已达上限。'
    case 'insufficient_credits':
      return '付款项目的 Credits 账户余额不足，这次操作没有执行。'
    case 'rate_missing':
      return '这次用量涉及的一项计量没有生效费率，平台无法计价。'
    case 'placement_conflict':
      return withServerDetail('共享目录的放置约束无法满足：网络存储要求成员全部是虚拟机，本地存储要求容器与虚拟机成员在同一节点分组。', code, message)
    case 'request_not_pending':
      return '这份申请已经被处理过。'
    case 'reservation_window_invalid':
      return '预留的星期、时间段或数量不符合要求。'
    case 'csv_invalid':
      return withServerDetail('CSV 内容无法处理：格式、列数或行数不符合要求。', code, message)
    case 'ssh_key_invalid':
      return withServerDetail('SSH 公钥无效或类型不受支持。', code, message)
    case 'username_taken':
      return withServerDetail('该学号或工号已有账号。', code, message)
    case 'eval_limit_reached':
      return '本次实验的评测次数已达 Release 设定的上限，这次评测没有执行。'
    case 'invalid_evidence':
      return '评分器未能产生可信证据，这次评测已转人工复核，不会记为 0 分。'
    default:
      return message
  }
}
function withServerDetail(reason: string, code: string, detail: string): string {
  return detail && detail !== code ? `${reason}（${detail}）` : reason
}
export const DIAGNOSTIC_HELP: Readonly<Record<string, string>> = {
  consent_required: '/help/student#consent_required',
  account_disabled: '/help/student#account_disabled',
  account_disabling: '/help/admin#account_disabling',
  ssh_key_invalid: '/help/student#ssh_key_invalid',
  ssh_key_duplicate: '/help/student#ssh_key_duplicate',
  token_expired: '/help/student#token_expired',
  CONSOLE_UPSTREAM_UNAVAILABLE: '/help/student#console_upstream_unavailable',
  last_owner_required: '/help/teacher#last_owner_required',
  csv_invalid: '/help/admin#csv_invalid',
  username_taken: '/help/admin#username_taken',
  org_rule_duplicate: '/help/admin#org_rule_duplicate',
  organization_not_empty: '/help/admin#organization_not_empty',
  pool_unconfigured: '/help/admin#pool_unconfigured',
  organization_pool_exhausted: '/help/admin#organization_pool_exhausted',
  course_pool_full: '/help/student#course_pool_full',
  placement_conflict: '/help/student#placement_conflict',
  insufficient_credits: '/help/admin#insufficient_credits',
  rate_missing: '/help/admin#rate_missing',
  eval_limit_reached: '/help/student#eval_limit_reached',
  invalid_evidence: '/help/student#invalid_evidence',
}
function codeNextStep(code: string): string | undefined {
  switch (code) {
    case 'LW_AUTH_CSRF_REJECTED':
    case 'LW_SDK_SESSION_CHANGED':
      return '平台会重新确认当前登录账号。请核对页面上的账号和内容，再手动重新提交；平台不会自动重试。'
    case 'LW_SDK_IDENTITY_UNCONFIRMED':
      return '请刷新页面或重新登录，确认账号后核对页面内容，再手动重新提交；平台不会自动重试，未确认的提交仍会保留。'
    case 'last_owner_required':
      return '请先把另一名成员设为 owner，再降级或移除这名成员。'
    case 'profile_in_use':
      return '请先删除下列会话（含失败或删除中的会话），再删除该运行规格。'
    case 'policy_in_use':
      return '请先修改或删除下列资源和运行规格，使它们不再使用该出网策略，再删除。'
    case 'quota_exceeded':
      return '请停止或删除项目中的其他资源，或请平台管理员调整项目配额。'
    case 'consent_required':
      return '请阅读协议并点击“同意并继续”。若已同意，请核对内容后手动重新操作；平台不会自动重新提交。'
    case 'account_disabled':
      return '账号停用后不能登录或调用接口。如需恢复，请联系平台管理员。'
    case 'account_disabling':
      return '停用会先在身份系统中停用该用户并结束其全部会话；这一步完成后（通常不超过一分钟）点击“重试”即可启用。'
    case 'token_expired':
      return '请在“个人设置 → 访问令牌”中创建新令牌，并替换脚本或命令行中的旧令牌。'
    case 'organization_pool_exhausted':
      return '请联系组织管理员扩充组织资源池，或改为不属于组织的项目。'
    case 'csv_invalid':
      return '请按手册中的列格式修改 CSV（不超过 2000 行数据），再重新提交。'
    case 'ssh_key_invalid':
      return '请粘贴一行 OpenSSH 公钥：ed25519、ECDSA P-256/P-384，或不少于 3072 位的 RSA。'
    case 'ssh_key_duplicate':
      return '列表中已有指纹相同的公钥，无需再次添加；要登记另一台电脑，请粘贴那台电脑的公钥。'
    case 'username_taken':
      return '请在“账号列表”中搜索该学号或工号：账号已停用时点击“启用”恢复，不要重复新建；CSV 中同一用户名只保留一行。'
    case 'org_rule_duplicate':
      return '每个 department 值只能对应一个组织。请先在已有该规则的组织中删除它，再在这里添加。'
    case 'organization_not_empty':
      return '请先删除下列下级组织和项目，再删除该组织。'
    case 'pool_unconfigured':
      return '请平台管理员在“Supervisor → 资源池”中给平台根池设置上限后再试。'
    case 'course_pool_full':
      return '本课程同时运行的环境数已达上限，这次启动已进入排队；有环境停止后平台会自动启动它。'
    case 'insufficient_credits':
      return '请给付款项目的 Credits 账户发放或转移 Credits（“Supervisor → 计费 → Credits 操作”），或先关闭计费。'
    case 'rate_missing':
      return '请平台管理员在“Supervisor → 计费 → 费率”中为提示的计量项和资源类别发布生效费率。'
    case 'request_not_pending':
      return '这份申请已经被处理过。请刷新列表查看最新状态。'
    case 'reservation_window_invalid':
      return '请至少选择一天，填写的开始时间早于结束时间，数量为 1–1000 的整数。'
    case 'CONSOLE_UPSTREAM_UNAVAILABLE':
      return '图形或串口控制台的上游连接中断了。请点击“重新连接”；持续失败请把下方诊断信息发给管理员。'
    case 'eval_limit_reached':
      return '请教师调整 Release 的评测次数上限，或等待教师重评——重评不占用学生的评测次数。'
    case 'invalid_evidence':
      return '请联系教师人工复核；无需反复重新提交，复核结果会更新到成绩册。'
    default:
      return undefined
  }
}
export function diagnosticNextStep(status: number | undefined, retryable: boolean): string | undefined {
  switch (status) {
    case 401:
      return '登录已失效，请重新登录后再试。'
    case 403:
      return '当前账号没有这项操作的权限。请确认所选项目，或联系项目 owner 授权。'
    case 404:
      return '对象不存在或已被删除。请刷新列表，或确认所选项目是否正确。'
    case 409:
    case 412:
      return '数据已被其他操作更新。请刷新后确认最新状态，再决定是否重试。'
    case 410:
      return '对象已过期或已回收，无法继续使用。请重新创建。'
    case 422:
    case 400:
      return '请按提示修改输入后重新提交。'
    case 429:
      return '请求过于频繁，请稍等片刻再试。'
    default:
      if (status !== undefined && status >= 500) {
        return retryable ? '平台服务暂时不可用，请稍后重试；多次失败请把下方诊断信息发给管理员。' : '平台服务处理失败，请把下方诊断信息发给管理员。'
      }
      return undefined
  }
}
type DiagnosticProblem = Pick<Partial<ProblemDetails>, 'requestId' | 'status' | 'traceId'> | null | undefined
export function makeDiagnostic(code: string, message: string, retryable = false, problem?: DiagnosticProblem): DiagnosticViewModel {
  const diagnostic: DiagnosticViewModel = { code, message: readableDiagnosticMessage(code, message), retryable }
  const specificNextStep = codeNextStep(code)
  if (specificNextStep) diagnostic.nextStep = specificNextStep
  const helpLink = DIAGNOSTIC_HELP[code]
  if (helpLink) diagnostic.helpLink = helpLink
  if (!problem) return diagnostic
  const requestId = typeof problem.requestId === 'string' && problem.requestId ? problem.requestId : headerRequestId(problem)
  if (requestId) diagnostic.requestId = requestId
  if (typeof problem.traceId === 'string' && problem.traceId) diagnostic.traceId = problem.traceId
  if (typeof problem.status === 'number') {
    diagnostic.status = problem.status
    const nextStep = specificNextStep ?? diagnosticNextStep(problem.status, retryable)
    if (nextStep) diagnostic.nextStep = nextStep
  }
  return diagnostic
}
export function diagnosticFromError(error: unknown, fallbackCode: string, fallbackMessage: string, fallbackRetryable = true): DiagnosticViewModel {
  const problem = extractProblemDetails(error)
  if (problem) {
    const diagnostic = makeDiagnostic(problem.diagnosticCode ?? fallbackCode, problem.detail ?? fallbackMessage, problem.retryable ?? fallbackRetryable, problem)
    if (!diagnostic.requestId) {
      const fromHeader = headerRequestId(error)
      if (fromHeader) diagnostic.requestId = fromHeader
    }
    return diagnostic
  }
  const diagnostic = makeDiagnostic(fallbackCode, fallbackMessage, fallbackRetryable)
  const fromHeader = headerRequestId(error)
  if (fromHeader) diagnostic.requestId = fromHeader
  if (isTransportError(error)) diagnostic.nextStep = '无法连接平台服务。请检查网络连接后重试。'
  return diagnostic
}
function isTransportError(error: unknown): boolean {
  if (!error || typeof error !== 'object') return false
  const candidate = error as { isAxiosError?: boolean; response?: unknown; code?: unknown }
  return candidate.isAxiosError === true && candidate.response === undefined
}
export function extractProblemDetails(error: unknown): ProblemDetails | undefined {
  if (!error || typeof error !== 'object') return undefined
  const axiosBody = (error as { response?: { data?: unknown } }).response?.data
  const candidate = (axiosBody && typeof axiosBody === 'object' ? axiosBody : error) as Partial<ProblemDetails>
  if (typeof candidate.diagnosticCode !== 'string' && typeof candidate.detail !== 'string') {
    return undefined
  }
  return candidate as ProblemDetails
}

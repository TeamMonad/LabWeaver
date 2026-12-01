import type { ProblemDetails } from '@labweaver/client-sdk'
import { headerRequestId } from '@/api/requestId'

export interface DiagnosticViewModel {
  code: string
  traceId?: string
  /**
   * Server request identifier: the RFC 9457 body `requestId`, or else the
   * `x-request-id` response header. Never generated in the browser.
   */
  requestId?: string
  /** HTTP status of the failed request, when the server answered. */
  status?: number
  message: string
  /** Chinese next step shown after the reason. */
  nextStep?: string
  /** Manual section (`/help/<chapter>#<anchor>`) that explains the next step. */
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
    // Browser session codes (#198): the request was not carried out for the current actor.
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
    // The server detail names the offending row or key, so it is kept after the reason.
    case 'csv_invalid':
      return withServerDetail('CSV 内容无法处理：格式、列数或行数不符合要求。', code, message)
    case 'ssh_key_invalid':
      return withServerDetail('SSH 公钥无效或类型不受支持。', code, message)
    // In a CSV the detail names the row that already uses the username.
    case 'username_taken':
      return withServerDetail('该学号或工号已有账号。', code, message)
    default:
      return message
  }
}

function withServerDetail(reason: string, code: string, detail: string): string {
  return detail && detail !== code ? `${reason}（${detail}）` : reason
}

/**
 * Manual sections that explain a diagnostic. Each anchor is an explicit
 * `{#anchor}` heading in `docs/usage/<chapter>.md`; a test keeps them in sync.
 */
export const DIAGNOSTIC_HELP: Readonly<Record<string, string>> = {
  consent_required: '/help/student#consent_required',
  account_disabled: '/help/student#account_disabled',
  account_disabling: '/help/admin#account_disabling',
  ssh_key_invalid: '/help/student#ssh_key_invalid',
  ssh_key_duplicate: '/help/student#ssh_key_duplicate',
  token_expired: '/help/student#token_expired',
  last_owner_required: '/help/teacher#last_owner_required',
  csv_invalid: '/help/admin#csv_invalid',
  username_taken: '/help/admin#username_taken',
  org_rule_duplicate: '/help/admin#org_rule_duplicate',
  organization_not_empty: '/help/admin#organization_not_empty',
}

/** Next step tied to a specific diagnostic code; it takes precedence over the HTTP-status fallback. */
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
      return '请在弹出的对话框中阅读并点击“同意并继续”，然后重新操作。'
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
    default:
      return undefined
  }
}

/**
 * Next step for a failed request, derived only from the HTTP status the
 * server returned. Domain-specific advice belongs in the server detail or in
 * `readableDiagnosticMessage`; this fallback never guesses a business cause.
 */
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

/** Build a diagnostic from a generated-SDK error, keeping requestId and status for support. */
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

/**
 * Extract RFC 9457 ProblemDetails from a generated-SDK error result.
 *
 * The hey-api axios transport exposes the response body as `result.error`
 * (already the ProblemDetails object). Some call sites instead hold the raw
 * AxiosError (e.g. throwOnError flows), where the body lives at
 * `error.response.data`. Both shapes are normalized here; anything that is
 * not a ProblemDetails body (transport errors, cancellations) returns
 * undefined so callers fall back to their own diagnostic.
 */
export function extractProblemDetails(error: unknown): ProblemDetails | undefined {
  if (!error || typeof error !== 'object') return undefined
  const axiosBody = (error as { response?: { data?: unknown } }).response?.data
  const candidate = (axiosBody && typeof axiosBody === 'object' ? axiosBody : error) as Partial<ProblemDetails>
  if (typeof candidate.diagnosticCode !== 'string' && typeof candidate.detail !== 'string') {
    return undefined
  }
  return candidate as ProblemDetails
}

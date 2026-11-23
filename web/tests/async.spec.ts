import { describe, expect, it } from 'vitest'
import { diagnosticFromError, makeDiagnostic } from '@/types/async'

describe('diagnostic messages', () => {
  it('keeps the server detail for codes without a local explanation', () => {
    expect(makeDiagnostic('egress_unavailable', '所选分组没有直连出网的节点。', false)).toEqual({
      code: 'egress_unavailable',
      message: '所选分组没有直连出网的节点。',
      retryable: false,
    })
  })

  it('explains a write refused because the session changed and never offers to resend it silently', () => {
    const diagnostic = makeDiagnostic('LW_SDK_SESSION_CHANGED', 'LW_SDK_SESSION_CHANGED', false)

    expect(diagnostic).toEqual({
      code: 'LW_SDK_SESSION_CHANGED',
      message: '登录账号已变化，这次操作属于之前的账号，没有执行或结果已丢弃。',
      nextStep: '平台会重新确认当前登录账号。请核对页面上的账号和内容，再手动重新提交；平台不会自动重试。',
      retryable: false,
    })
  })

  it('keeps the code-specific next step over the HTTP status fallback', () => {
    const diagnostic = diagnosticFromError(
      { diagnosticCode: 'LW_AUTH_CSRF_REJECTED', detail: 'csrf rejected', status: 403, retryable: false, requestId: 'req-csrf' },
      'FALLBACK',
      'fallback',
    )

    expect(diagnostic.message).toBe('登录会话已在其他页面变化或安全校验已失效，这次操作没有执行。')
    expect(diagnostic.nextStep).toContain('平台不会自动重试')
    expect(diagnostic.requestId).toBe('req-csrf')
    expect(diagnostic.status).toBe(403)
  })

  it('explains a 401 for a disabled account instead of asking to sign in again', () => {
    const diagnostic = diagnosticFromError(
      { diagnosticCode: 'account_disabled', detail: 'Account is disabled', status: 401, retryable: false, requestId: 'req-401' },
      'FALLBACK',
      'fallback',
    )

    expect(diagnostic.message).toBe('该账号已被平台管理员停用。')
    expect(diagnostic.nextStep).toBe('账号停用后不能登录或调用接口。如需恢复，请联系平台管理员。')
    expect(diagnostic.helpLink).toBe('/help/student#account_disabled')
    expect(diagnostic.status).toBe(401)
  })

  it('falls back to the HTTP status next step for a v3 diagnostic code', () => {
    const diagnostic = diagnosticFromError(
      { diagnosticCode: 'conflict', detail: '项目已被其他操作修改。', status: 409, retryable: false, requestId: 'req-409' },
      'FALLBACK',
      'fallback',
    )

    expect(diagnostic.message).toBe('项目已被其他操作修改。')
    expect(diagnostic.nextStep).toBe('数据已被其他操作更新。请刷新后确认最新状态，再决定是否重试。')
  })

  it('explains a refused change to the last project owner with a concrete next step', () => {
    const diagnostic = diagnosticFromError(
      { diagnosticCode: 'last_owner_required', detail: 'Project must keep at least one owner', status: 409, retryable: false },
      'PROJECT_MEMBER_UPDATE_FAILED',
      'fallback',
    )

    expect(diagnostic.message).toBe('项目至少需要保留一名 owner。')
    expect(diagnostic.nextStep).toBe('请先把另一名成员设为 owner，再降级或移除这名成员。')
  })

  it('gives in-use and quota refusals their own next step instead of the concurrent-update fallback', () => {
    const conflictStep = diagnosticFromError({ diagnosticCode: 'conflict', detail: 'x', status: 409, retryable: false }, 'F', 'f').nextStep
    for (const code of ['profile_in_use', 'policy_in_use', 'quota_exceeded']) {
      const diagnostic = diagnosticFromError({ diagnosticCode: code, detail: 'x', status: 409, retryable: false }, 'F', 'f')
      expect(diagnostic.nextStep).toBeTruthy()
      expect(diagnostic.nextStep).not.toBe(conflictStep)
    }
  })
})

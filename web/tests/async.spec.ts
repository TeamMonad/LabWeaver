import { describe, expect, it } from 'vitest'
import { diagnosticFromError, makeDiagnostic } from '@/types/async'

describe('diagnostic messages', () => {
  it('keeps the server detail for codes without a local explanation', () => {
    expect(makeDiagnostic('quota_exceeded', '同一用户的活跃沙箱已达上限。', false)).toEqual({
      code: 'quota_exceeded',
      message: '同一用户的活跃沙箱已达上限。',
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

  it('falls back to the HTTP status next step for a v3 diagnostic code', () => {
    const diagnostic = diagnosticFromError(
      { diagnosticCode: 'conflict', detail: '项目已被其他操作修改。', status: 409, retryable: false, requestId: 'req-409' },
      'FALLBACK',
      'fallback',
    )

    expect(diagnostic.message).toBe('项目已被其他操作修改。')
    expect(diagnostic.nextStep).toBe('数据已被其他操作更新。请刷新后确认最新状态，再决定是否重试。')
  })
})

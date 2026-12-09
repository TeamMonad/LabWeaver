import type { Grade, Score } from '@labweaver/client-sdk'

/**
 * Display labels for the teaching domain. Keyed by the raw wire strings so they can be
 * indexed directly from table rows (which are loosely typed) without casts.
 */
export const COURSE_ROLE_LABEL: Record<string, string> = {
  teacher: '教师',
  assistant: '助教',
  student: '学生',
}

export const ASSIGNMENT_MODE_LABEL: Record<string, string> = {
  individual: '个人',
  group: '小组',
}

export const GRADE_VISIBILITY_LABEL: Record<string, string> = {
  after_release: '发布成绩后可见',
  immediate: '评测完成后立即可见',
}

export const GRADER_TEMPLATE_LABEL: Record<string, string> = {
  io_cases: '输入输出用例',
  script_tests: '脚本测试',
  vm_probe: '虚拟机探测',
  custom: '自定义',
}

export const VERDICT_LABEL: Record<string, string> = {
  accepted: '通过',
  wrong_answer: '答案错误',
  partial: '部分正确',
  runtime_error: '运行错误',
}

export const TEST_STATUS_LABEL: Record<string, string> = {
  passed: '通过',
  failed: '未通过',
  skipped: '跳过',
}

/** Evaluation attempt statuses written by the experiment worker. */
export const EVALUATION_STATUS_LABEL: Record<string, string> = {
  accepted: '已受理',
  queued: '排队中',
  running: '评测中',
  cancelling: '取消中',
  valid: '评测完成',
  succeeded: '评测完成',
  failed: '评测失败',
  cancelled: '已取消',
  infrastructure_failed: '基础设施失败',
}

export const APPEAL_STATUS_LABEL: Record<string, string> = {
  pending: '待处理',
  accepted: '已受理',
  resolved: '已处理',
  rejected: '已驳回',
}

export const SUBMISSION_STATUS_LABEL: Record<string, string> = {
  frozen: '已冻结',
  accepted: '已受理',
  submitted: '已提交',
}

/** Evaluation statuses that still occupy a queue slot or are running. */
export function evaluationInFlight(status: string): boolean {
  return ['accepted', 'queued', 'running', 'cancelling'].includes(status)
}

export function scoreText(score: Score | null | undefined): string {
  if (!score) return '—'
  return `${score.earned} / ${score.max}`
}

/** True when the grader could not produce trustworthy evidence; never a numeric zero. */
export function isInvalidEvidence(diagnosticCode: string | null | undefined, status: string): boolean {
  return diagnosticCode === 'invalid_evidence' || status === 'invalid_evidence'
}

/** Total of the automatic score and the manual rubric sum, as a display string. */
export function gradeTotalText(grade: Grade): string {
  if (grade.pending) return '待评'
  const automatic = grade.score ? Number(grade.score.earned) : null
  const manual = grade.manual != null ? Number(grade.manual) : null
  if (automatic == null && manual == null) return '—'
  const total = (automatic ?? 0) + (manual ?? 0)
  return Number.isInteger(total) ? String(total) : total.toFixed(6).replace(/0+$/, '').replace(/\.$/, '')
}
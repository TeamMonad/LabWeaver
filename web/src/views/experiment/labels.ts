import type { Assignment, CourseMember, Grade, Group, Score, Subject } from '@labweaver/client-sdk'

export function studentDirectory(students: CourseMember[]) {
  const key = (m: Subject) => `${m.issuer}\u0000${m.subjectId}`
  const names = new Map(students.map(m => [key(m), memberName(m)]))
  return {
    includesGroup: (group: Group) => group.members.length > 0 && group.members.every(m => names.has(key(m))),
    display: (m: Subject) => names.get(key(m)) ?? m.subjectId,
  }
}

export function memberName(member: CourseMember) {
  return [member.displayName, member.studentNumber].filter(Boolean).join(' · ') || member.subjectId
}

export function assignmentProgress(item: Assignment): string {
  if (item.status === 'creating' || item.status === 'resetting') {
    switch (item.diagnosticCode) {
      case 'course_pool_full': return '课程并发已满，正在排队。名额释放后自动继续，无需重复创建。'
      case 'quota_exceeded': return '正在等待资源配额。请联系教师检查配额，平台会自动重试。'
      case 'insufficient_credits': return '正在等待付款项目补充 Credits。请联系教师，余额恢复后自动继续。'
    }
  }
  const label = ASSIGNMENT_STATUS_LABEL[item.status] ?? item.status
  return item.diagnosticCode && item.status !== 'ready' ? `${label}（${item.diagnosticCode}）` : label
}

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
  runtime_failed: '评分任务运行失败',
  timed_out: '评分任务超时',
  invalid_evidence: '证据无效',
  manual_review: '待人工复核',
  manually_graded: '已人工评分',
}

export const APPEAL_STATUS_LABEL: Record<string, string> = {
  pending: '待处理',
  accepted: '已受理',
  resolved: '已处理',
  rejected: '已驳回',
}

export const SUBMISSION_STATUS_LABEL: Record<string, string> = {
  freezing: '正在冻结文件',
  freeze_failed: '文件冻结失败',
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
  return diagnosticCode === 'invalid_evidence' || status === 'invalid_evidence' || status === 'manual_review' || status === 'manually_graded'
}

/** Gradebook score already includes manual points and any adjustment. */
export function gradeTotalText(grade: Grade): string {
  return grade.pending ? '待评' : scoreText(grade.score)
}

export const ASSIGNMENT_STATUS_LABEL: Record<string, string> = {
  creating: '正在创建工作区', ready: '作业已就绪', failed: '工作区创建失败',
  resetting: '正在重置', deleting: '正在删除', deleted: '已删除', expired: '已过期',
}

export function evaluationHint(status: string) {
  if (status === 'manually_graded') return '已完成人工评分，请到实验成绩册查看可见的成绩。'
  if (status === 'manual_review') return '证据无效，等待人工复核。'
  if (status === 'valid' || status === 'succeeded') return '评测已完成，结果暂不可见。请在教师发布成绩后刷新。'
  if (status === 'cancelled') return '本次评测已取消；如需重新评测，请检查剩余次数或联系教师。'
  if (status === 'timed_out' || status === 'runtime_failed') return '请联系教师检查评分命令、资源与超时时间。'
  if (status === 'infrastructure_failed' || status === 'failed') return '请将诊断码和评测编号交给教师核查；请勿重复提交。'
  return ''
}
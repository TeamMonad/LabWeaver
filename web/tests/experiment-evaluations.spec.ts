import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { Submission } from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import EvaluationListView from '@/views/experiment/EvaluationListView.vue'
import EvaluationDetailView from '@/views/experiment/EvaluationDetailView.vue'
import SubmissionDetailDialog from '@/views/experiment/components/SubmissionDetailDialog.vue'

const sdk = vi.hoisted(() => ({
  experimentListEvaluations: vi.fn(),
  experimentGet: vi.fn(),
  experimentGetCourse: vi.fn(),
  experimentListReleases: vi.fn(),
  experimentListMembers: vi.fn(),
  experimentGetEvaluation: vi.fn(),
  experimentAdjustGrade: vi.fn(),
  experimentGradebook: vi.fn(),
  experimentRegrade: vi.fn(),
  experimentCancelEvaluation: vi.fn(),
  experimentListAppeals: vi.fn(),
  experimentAppeal: vi.fn(),
  experimentResolveAppeal: vi.fn(),
  experimentEvaluate: vi.fn(),
}))
const meState = vi.hoisted(() => ({
  value: {
    kind: 'success',
    data: {
      issuer: 'keycloak',
      subject: 'teacher-1',
      username: 'teacher1',
      displayName: 'Teachers',
      email: null,
      roles: ['teacher'],
      accountStatus: null,
      organizations: [],
      consent: { required: false, agreedVersion: null },
    },
  },
}))
const routeState = vi.hoisted(() => ({ params: { evaluationId: '' } as Record<string, string>, query: {} as Record<string, string> }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, useRouter: () => ({ push: vi.fn() }), useRoute: () => routeState, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})
vi.mock('@/composables/useAccount', () => ({
  useMe: () => ({ me: meState, load: vi.fn().mockResolvedValue(undefined) }),
}))

const EVAL = '0198f3a4-0000-7000-8000-0000000000v1'
const SUBMISSION = '0198f3a4-0000-7000-8000-0000000000b1'
const APPEAL = '0198f3a4-0000-7000-8000-0000000000p1'

const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-t', retryable: false, diagnosticCode, detail, violations: [] })

const partialEvaluation = {
  id: EVAL,
  submissionId: SUBMISSION,
  sourceReleaseId: 'rel-1',
  targetReleaseId: 'rel-2',
  resourceId: 'res-1',
  status: 'valid',
  diagnosticCode: null,
  createdAt: '2026-03-01T00:00:00.000Z',
  result: {
    version: '1',
    verdict: 'partial',
    score: { earned: '6', max: '10' },
    tests: [
      { name: 'case-1', status: 'passed', feedback: null },
      { name: 'case-2', status: 'failed', feedback: 'expected 2 got 3' },
    ],
    artifacts: [{ path: '/workspace/result.json', mediaType: 'application/json' }],
    feedback: '部分测试点通过',
  },
}
const invalidEvaluation = {
  id: '0198f3a4-0000-7000-8000-0000000000v2',
  submissionId: SUBMISSION,
  sourceReleaseId: 'rel-1',
  targetReleaseId: 'rel-1',
  resourceId: null,
  status: 'infrastructure_failed',
  diagnosticCode: 'invalid_evidence',
  createdAt: '2026-03-01T00:00:00.000Z',
  result: null,
}
const queuedEvaluation = { ...partialEvaluation, id: '0198f3a4-0000-7000-8000-0000000000v3', status: 'queued', result: null }
const appeal = {
  id: APPEAL,
  submissionId: SUBMISSION,
  actor: 'student-1',
  actorIssuer: 'keycloak',
  status: 'pending',
  request: 'case-2 的判定有误，我的输出是正确的。',
  response: null,
  regradeAttemptId: null,
  resolvedBy: null,
  resolvedIssuer: null,
  resolvedAt: null,
  createdAt: '2026-03-02T00:00:00.000Z',
}
const submission: Submission = {
  id: SUBMISSION,
  assignmentId: 'asg-1',
  releaseId: 'rel-1',
  artifactId: null,
  manifest: [{ artifactId: 'art-1', path: '/workspace/main.c', size: 1024, sha256: 'abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789' }],
  late: false,
  status: 'frozen',
  createdAt: '2026-03-01T00:00:00.000Z',
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  routeState.params = { evaluationId: '' }
  routeState.query = {}
  document.body.innerHTML = ''
})

describe('EvaluationListView', () => {
  it('lists evaluations with verdict and score, and filters by status', async () => {
    sdk.experimentListEvaluations.mockResolvedValue({ data: { items: [partialEvaluation, queuedEvaluation], nextCursor: null }, error: undefined })
    const wrapper = mount(EvaluationListView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.experimentListEvaluations).toHaveBeenCalledWith({ query: { limit: 50 } })
    expect(wrapper.text()).toContain('部分正确')
    expect(wrapper.text()).toContain('6 / 10')
    expect(wrapper.findAll('[data-testid="evaluation-status-filter"]').length).toBe(1)
    wrapper.unmount()
  })

  it('shows a readable error when the list fails', async () => {
    sdk.experimentListEvaluations.mockResolvedValue({ data: undefined, error: problem(503, 'LW_INTERNAL_ERROR', 'boom') })
    const wrapper = mount(EvaluationListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('.diagnostic-banner').exists()).toBe(true)
    wrapper.unmount()
  })
})

describe('EvaluationDetailView', () => {
  const review = { ...invalidEvaluation, experimentId: 'experiment', status: 'manual_review' }
  const graded = { ...review, status: 'manually_graded' }
  const grade = { attemptId: graded.id, score: { earned: '8.5', max: '12' }, manual: '1', released: false }
  function permissions(role = 'teacher', immediate = false) {
    sdk.experimentGet.mockResolvedValue({ data: { courseId: 'course' } })
    sdk.experimentGetCourse.mockResolvedValue({ data: { id: 'course' } })
    sdk.experimentListMembers.mockResolvedValue({ data: { items: [{ issuer: 'keycloak', subjectId: 'teacher-1', role, sectionIds: ['a'] }], nextCursor: null } })
    sdk.experimentListReleases.mockResolvedValue({ data: { items: [{ id: 'rel-1', snapshot: { title: '原版', gradeVisibility: immediate ? 'immediate' : 'after_release' } }, { id: 'rel-9', snapshot: { title: '修正版' } }], nextCursor: null } })
  }

  it('requires an independent score, maximum and reason; never seeds or displays an untrusted result', async () => {
    routeState.params = { evaluationId: review.id }
    routeState.query = { experimentId: 'unrelated-experiment' }
    permissions('assistant')
    sdk.experimentGetEvaluation.mockResolvedValueOnce({ data: { ...review, result: partialEvaluation.result } }).mockResolvedValue({ data: graded })
    sdk.experimentGradebook.mockResolvedValue({ data: { items: [grade], nextCursor: null } })
    sdk.experimentAdjustGrade.mockResolvedValue({ data: { earned: '7.5', max: '10', previousGrade: null } })
    const wrapper = mount(EvaluationDetailView, { attachTo: document.body })
    await flushPromises()
    const earned = wrapper.get('[data-testid="adjust-earned"]')
    const maximum = wrapper.get('[data-testid="adjust-max"]')
    expect((earned.element as HTMLInputElement).value).toBe('')
    expect((maximum.element as HTMLInputElement).value).toBe('')
    expect(wrapper.text()).not.toContain('6 / 10')
    expect(wrapper.text()).not.toContain('expected 2 got 3')
    await wrapper.get('[data-testid="adjust-submit"]').trigger('click')
    expect(wrapper.get('[data-testid="adjust-error"]').text()).toContain('非负得分')
    await earned.setValue('7.5')
    await maximum.setValue('0')
    await wrapper.get('[data-testid="adjust-submit"]').trigger('click')
    expect(wrapper.get('[data-testid="adjust-error"]').text()).toContain('大于 0')
    await maximum.setValue('7.499999')
    await wrapper.get('[data-testid="adjust-submit"]').trigger('click')
    expect(wrapper.get('[data-testid="adjust-error"]').text()).toContain('不能超过满分')
    await maximum.setValue('10')
    await wrapper.get('[data-testid="adjust-submit"]').trigger('click')
    expect(wrapper.get('[data-testid="adjust-error"]').text()).toContain('复核依据')
    await wrapper.get('[data-testid="adjust-reason"]').setValue('按原始提交逐项核对')
    await wrapper.get('[data-testid="adjust-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentAdjustGrade).not.toHaveBeenCalled()
    expect(document.querySelector('.confirm-dialog__description')?.textContent).toContain('重新发布')
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.experimentAdjustGrade).toHaveBeenCalledWith({
      path: { id: 'experiment', attemptId: review.id }, headers: { 'Idempotency-Key': expect.any(String) },
      body: { earned: '7.5', max: '10', reason: '按原始提交逐项核对' },
    })
    expect(wrapper.get('[data-testid="evaluation-reviewed"]').text()).toContain('8.5 / 12')
    expect(wrapper.text()).toContain('尚未发布')
    expect(wrapper.find('[data-testid="evaluation-invalid"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('allows an explicit zero on a subsequent adjustment without changing the original maximum', async () => {
    routeState.params = { evaluationId: graded.id }
    permissions('teacher', true)
    sdk.experimentGetEvaluation.mockResolvedValue({ data: graded })
    sdk.experimentGradebook.mockResolvedValue({ data: { items: [{ ...grade, released: true }], nextCursor: null } })
    sdk.experimentAdjustGrade.mockResolvedValue({ data: { earned: '0', max: '10' } })
    const wrapper = mount(EvaluationDetailView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="adjust-open"]').trigger('click')
    expect(wrapper.text()).toContain('立即可见')
    expect(wrapper.find('[data-testid="adjust-max"]').exists()).toBe(false)
    await wrapper.get('[data-testid="adjust-earned"]').setValue('0')
    await wrapper.get('[data-testid="adjust-reason"]').setValue('复查后未达到要求')
    await wrapper.get('[data-testid="adjust-submit"]').trigger('click')
    await flushPromises()
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.experimentAdjustGrade.mock.calls[0][0].body).toEqual({ earned: '0', reason: '复查后未达到要求' })
    wrapper.unmount()
  })

  it('keeps manually graded scores hidden until released and does not let a student adjust them', async () => {
    routeState.params = { evaluationId: graded.id }
    permissions('student')
    sdk.experimentGetEvaluation.mockResolvedValue({ data: graded })
    sdk.experimentGradebook.mockResolvedValueOnce({ data: { items: [grade], nextCursor: null } }).mockResolvedValue({ data: { items: [{ ...grade, released: true }], nextCursor: null } })
    const wrapper = mount(EvaluationDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.text()).toContain('尚未发布')
    expect(wrapper.text()).not.toContain('8.5 / 12')
    expect(wrapper.find('[data-testid="adjust-open"]').exists()).toBe(false)
    await wrapper.findAll('button').find(b => b.text() === '刷新评测')!.trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="evaluation-reviewed"]').text()).toContain('8.5 / 12')
    wrapper.unmount()
  })

  it('shows invalid evidence as a manual-review state, never as a zero score', async () => {
    routeState.params = { evaluationId: invalidEvaluation.id }
    sdk.experimentGetEvaluation.mockResolvedValue({ data: invalidEvaluation, error: undefined })
    const wrapper = mount(EvaluationDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="evaluation-invalid"]').exists()).toBe(true)
    expect(wrapper.text()).toContain('不计为 0 分')
    expect(wrapper.text()).toContain('转人工复核')
    expect(wrapper.find('[data-testid="evaluation-score"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('shows the partial verdict and test points', async () => {
    routeState.params = { evaluationId: EVAL }
    sdk.experimentGetEvaluation.mockResolvedValue({ data: partialEvaluation, error: undefined })
    const wrapper = mount(EvaluationDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[data-testid="evaluation-verdict"]').text()).toContain('部分正确')
    expect(wrapper.get('[data-testid="evaluation-score"]').text()).toContain('6 / 10')
    expect(wrapper.text()).toContain('case-2')
    wrapper.unmount()
  })

  it('triggers a regrade with an optional target release', async () => {
    permissions()
    routeState.params = { evaluationId: EVAL }
    sdk.experimentGetEvaluation.mockResolvedValue({ data: { ...partialEvaluation, experimentId: 'experiment' }, error: undefined })
    sdk.experimentRegrade.mockResolvedValue({ data: { operationId: 'op-1', status: 'running', statusUrl: '/x', objectId: EVAL }, error: undefined })
    const wrapper = mount(EvaluationDetailView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="evaluation-regrade-open"]').trigger('click')
    await flushPromises()
    document.body.querySelector<HTMLInputElement>('[data-testid="regrade-target"]')!.value = 'rel-9'
    document.body.querySelector<HTMLSelectElement>('[data-testid="regrade-target"]')!.dispatchEvent(new Event('change', { bubbles: true }))
    await flushPromises()
    document.body.querySelector<HTMLButtonElement>('[data-testid="regrade-submit"]')?.click()
    await flushPromises()
    expect(sdk.experimentRegrade).toHaveBeenCalledWith({
      path: { id: EVAL },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { targetReleaseId: 'rel-9' },
    })
    wrapper.unmount()
  })

  it('cancels a queued evaluation after confirmation', async () => {
    routeState.params = { evaluationId: queuedEvaluation.id }
    sdk.experimentGetEvaluation.mockResolvedValue({ data: queuedEvaluation, error: undefined })
    sdk.experimentCancelEvaluation.mockResolvedValue({ data: { operationId: 'op-2', status: 'running', statusUrl: '/x', objectId: queuedEvaluation.id }, error: undefined })
    const wrapper = mount(EvaluationDetailView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="evaluation-cancel"]').trigger('click')
    await flushPromises()
    document.body.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')?.click()
    await flushPromises()
    expect(sdk.experimentCancelEvaluation).toHaveBeenCalledWith({
      path: { id: queuedEvaluation.id },
      headers: { 'Idempotency-Key': expect.any(String) },
    })
    wrapper.unmount()
  })
})

describe('SubmissionDetailDialog appeals', () => {
  it('resolves an appeal with a regrade, sending the response and target release', async () => {
    sdk.experimentListAppeals.mockResolvedValue({ data: { items: [appeal], nextCursor: null }, error: undefined })
    sdk.experimentListEvaluations.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.experimentResolveAppeal.mockResolvedValue({ data: { operationId: 'op-3', status: 'running', statusUrl: '/x', objectId: APPEAL }, error: undefined })
    const wrapper = mount(SubmissionDetailDialog, { props: { open: true, submission, isStaff: true, archived: false, attempts: [], releases: [], experimentId: 'exp' }, attachTo: document.body })
    await flushPromises()
    expect(document.body.textContent).toContain('case-2 的判定有误')
    document.body.querySelector<HTMLButtonElement>(`[data-testid="appeal-resolve-open-${APPEAL}"]`)?.click()
    await flushPromises()
    const responseInput = document.body.querySelector<HTMLTextAreaElement>('[data-testid="appeal-response"]')!
    responseInput.value = '同意，case-2 重新评测。'
    responseInput.dispatchEvent(new Event('input', { bubbles: true }))
    await flushPromises()
    const regradeBox = document.body.querySelector<HTMLInputElement>('[data-testid="appeal-regrade"]')!
    regradeBox.checked = true
    regradeBox.dispatchEvent(new Event('change', { bubbles: true }))
    await flushPromises()
    document.body.querySelector<HTMLButtonElement>('[data-testid="appeal-resolve-submit"]')?.click()
    await flushPromises()
    expect(sdk.experimentResolveAppeal).toHaveBeenCalledWith({
      path: { id: APPEAL },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { response: '同意，case-2 重新评测。', regrade: true, targetReleaseId: null },
    })
    wrapper.unmount()
  })

  it('lets a student submit an appeal', async () => {
    sdk.experimentListAppeals.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.experimentListEvaluations.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.experimentAppeal.mockResolvedValue({ data: { operationId: 'op-4', status: 'running', statusUrl: '/x', objectId: SUBMISSION }, error: undefined })
    const wrapper = mount(SubmissionDetailDialog, { props: { open: true, submission, isStaff: false, archived: false, attempts: [], releases: [], experimentId: 'exp' }, attachTo: document.body })
    await flushPromises()
    const requestInput = document.body.querySelector<HTMLTextAreaElement>('[data-testid="appeal-request-input"]')!
    requestInput.value = '我的答案应该得分。'
    requestInput.dispatchEvent(new Event('input', { bubbles: true }))
    await flushPromises()
    document.body.querySelector<HTMLButtonElement>('[data-testid="appeal-submit"]')?.click()
    await flushPromises()
    expect(sdk.experimentAppeal).toHaveBeenCalledWith({
      path: { id: SUBMISSION },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { request: '我的答案应该得分。' },
    })
    wrapper.unmount()
  })
})
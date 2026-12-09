import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import ExperimentListView from '@/views/experiment/ExperimentListView.vue'
import ExperimentDetailView from '@/views/experiment/ExperimentDetailView.vue'

const sdk = vi.hoisted(() => ({
  experimentList: vi.fn(),
  experimentCreate: vi.fn(),
  experimentGet: vi.fn(),
  experimentListReleases: vi.fn(),
  experimentPublishRelease: vi.fn(),
  experimentListAssignments: vi.fn(),
  experimentCreateAssignment: vi.fn(),
  experimentResetAssignment: vi.fn(),
  experimentListExtensions: vi.fn(),
  experimentListSubmissions: vi.fn(),
  experimentGrantExtension: vi.fn(),
  experimentListMembers: vi.fn(),
  experimentGradebook: vi.fn(),
  experimentReleaseGrades: vi.fn(),
  experimentExportGradebook: vi.fn(),
  experimentSetRubricScores: vi.fn(),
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
const routeState = vi.hoisted(() => ({ params: { experimentId: '' } as Record<string, string>, query: {} as Record<string, string> }))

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

const EXPERIMENT = '0198f3a4-0000-7000-8000-0000000000e1'
const COURSE = '0198f3a4-0000-7000-8000-0000000000a1'
const PROJECT = '0198f3a4-0000-7000-8000-0000000000b2'
const RELEASE = '0198f3a4-0000-7000-8000-0000000000r1'
const ASSIGNMENT = '0198f3a4-0000-7000-8000-0000000000s1'

const experiment = { id: EXPERIMENT, courseId: COURSE, projectId: PROJECT, title: 'xv6 系统调用', createdAt: '2026-02-01T00:00:00.000Z' }
const release = {
  id: RELEASE,
  experimentId: EXPERIMENT,
  version: 2,
  createdAt: '2026-02-01T00:00:00.000Z',
  snapshot: {
    title: '第一次实验',
    instructions: '完成系统调用',
    materials: [],
    templateVersionId: 'tpl-1',
    assignmentMode: 'individual',
    opensAt: '2026-02-01T00:00:00.000Z',
    dueAt: '2026-02-14T00:00:00.000Z',
    lateUntil: null,
    piEnabled: false,
    piModelSettings: null,
    grader: { image: 'grader:latest', argv: ['run'], resources: { cpu: '1', memory: '2Gi' }, timeoutSeconds: 300, inputPaths: [], resultPath: '/workspace/result.json' },
    rubric: [{ id: 'style', label: '代码风格', max: '10' }],
    gradeVisibility: 'after_release',
    evalLimit: 5,
    graderTemplate: 'script_tests',
  },
}
const assignment = { id: ASSIGNMENT, releaseId: RELEASE, projectId: PROJECT, clusterId: 'primary', workspaceId: null, preview: false, status: 'ready', createdAt: '2026-02-02T00:00:00.000Z' }
const extension = { id: '0198f3a4-0000-7000-8000-0000000000x1', releaseId: RELEASE, issuer: 'keycloak', subjectId: 'student-1', groupId: null, dueAt: '2026-02-21T00:00:00.000Z', reason: '病假', grantedBy: 'teacher-1', grantedByIssuer: 'keycloak', createdAt: '2026-02-03T00:00:00.000Z' }
const grade = { assignmentId: ASSIGNMENT, submissionId: 'sub-1', attemptId: 'attempt-1', score: { earned: '8', max: '10' }, adjustmentId: null, supersededAdjustmentIds: [], pending: false, released: false, manual: null }
const member = { id: '0198f3a4-0000-7000-8000-0000000000m1', courseId: COURSE, issuer: 'keycloak', subjectId: 'teacher-1', role: 'teacher', createdAt: '2026-01-01T00:00:00.000Z' }

const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-t', retryable: false, diagnosticCode, detail, violations: [] })

function mockExperimentList() {
  sdk.experimentList.mockResolvedValue({ data: { items: [experiment], nextCursor: null }, error: undefined })
}
function mockExperimentDetail(staff = true) {
  sdk.experimentGet.mockResolvedValue({ data: experiment, error: undefined })
  sdk.experimentListMembers.mockResolvedValue({ data: { items: staff ? [member] : [], nextCursor: null }, error: undefined })
  sdk.experimentListReleases.mockResolvedValue({ data: { items: [release], nextCursor: null }, error: undefined })
  sdk.experimentListAssignments.mockResolvedValue({ data: { items: [assignment], nextCursor: null }, error: undefined })
  sdk.experimentListExtensions.mockResolvedValue({ data: { items: [extension], nextCursor: null }, error: undefined })
  sdk.experimentListSubmissions.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
  sdk.experimentGradebook.mockResolvedValue({ data: { items: [grade], nextCursor: null }, error: undefined })
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  meState.value = {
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
  }
  routeState.params = { experimentId: '' }
  routeState.query = {}
  document.body.innerHTML = ''
})

describe('ExperimentListView', () => {
  it('lists experiments with their title', async () => {
    mockExperimentList()
    const wrapper = mount(ExperimentListView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.experimentList).toHaveBeenCalledWith({ query: { limit: 50 } })
    expect(wrapper.text()).toContain('xv6 系统调用')
    expect(wrapper.find('[data-testid="experiment-submit"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('hides the create form from non-teachers', async () => {
    meState.value = { ...meState.value, data: { ...meState.value.data, roles: [] } }
    mockExperimentList()
    const wrapper = mount(ExperimentListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="experiment-submit"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('xv6 系统调用')
    wrapper.unmount()
  })

  it('shows a readable error when the list fails', async () => {
    sdk.experimentList.mockResolvedValue({ data: undefined, error: problem(503, 'LW_INTERNAL_ERROR', 'boom') })
    const wrapper = mount(ExperimentListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('.diagnostic-banner').exists()).toBe(true)
    wrapper.unmount()
  })
})

describe('ExperimentDetailView', () => {
  async function mountDetail(staff = true) {
    routeState.params = { experimentId: EXPERIMENT }
    mockExperimentDetail(staff)
    const wrapper = mount(ExperimentDetailView, { attachTo: document.body })
    await flushPromises()
    return wrapper
  }

  it('shows the release, assignment and extension lists to course staff', async () => {
    const wrapper = await mountDetail(true)
    await wrapper.get('[data-testid="experiment-tab-releases"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('xv6 系统调用')
    expect(wrapper.find('[data-testid="experiment-tab-releases"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="experiment-tab-assignments"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="experiment-tab-extensions"]').exists()).toBe(true)
    expect(wrapper.text()).toContain('第一次实验')
    expect(wrapper.text()).toContain('发布成绩后可见')
    expect(wrapper.text()).toContain('5 次')
    wrapper.unmount()
  })

  it('hides staff tabs from a student who is not course staff', async () => {
    meState.value = { ...meState.value, data: { ...meState.value.data, subject: 'outsider', roles: [] } }
    const wrapper = await mountDetail(false)
    expect(wrapper.find('[data-testid="experiment-tab-releases"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('xv6 系统调用')
    wrapper.unmount()
  })

  it('validates the publish-release dialog before calling the API', async () => {
    const wrapper = await mountDetail(true)
    await wrapper.get('[data-testid="experiment-tab-releases"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="release-publish-open"]').trigger('click')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="release-title"]')).toBeTruthy()
    document.body.querySelector<HTMLButtonElement>('[data-testid="release-submit"]')?.click()
    await flushPromises()
    expect(sdk.experimentPublishRelease).not.toHaveBeenCalled()
    expect(document.body.querySelector('[data-testid="release-error"]')?.textContent).toContain('标题')
    wrapper.unmount()
  })

  it('resets an assignment only after confirmation, sending confirm=true', async () => {
    const wrapper = await mountDetail(true)
    sdk.experimentResetAssignment.mockResolvedValue({ data: { operationId: 'op-1', status: 'running', statusUrl: '/api/v1/experiments/operations/op-1', objectId: ASSIGNMENT }, error: undefined })
    await wrapper.get('[data-testid="experiment-tab-assignments"]').trigger('click')
    await flushPromises()
    await wrapper.get(`[data-testid="assignment-reset-${ASSIGNMENT}"]`).trigger('click')
    await flushPromises()
    expect(document.body.querySelector('.confirm-dialog__description')?.textContent).toContain('重建学生环境')
    document.body.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')?.click()
    await flushPromises()
    expect(sdk.experimentResetAssignment).toHaveBeenCalledWith({
      path: { id: ASSIGNMENT },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { confirm: true },
    })
    wrapper.unmount()
  })

  it('lists extensions with the granted due date', async () => {
    const wrapper = await mountDetail(true)
    await wrapper.get('[data-testid="experiment-tab-extensions"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('student-1')
    expect(wrapper.text()).toContain('病假')
    wrapper.unmount()
  })

  it('releases grades only after double confirmation', async () => {
    const wrapper = await mountDetail(true)
    sdk.experimentReleaseGrades.mockResolvedValue({ data: { experimentId: EXPERIMENT, releasedAt: '2026-03-01T00:00:00.000Z' }, error: undefined })
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="gradebook-total"]').text()).toContain('8')
    await wrapper.get('[data-testid="gradebook-release"]').trigger('click')
    await flushPromises()
    expect(document.body.querySelector('.confirm-dialog__description')?.textContent).toContain('发布后学生将看到')
    document.body.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')?.click()
    await flushPromises()
    expect(sdk.experimentReleaseGrades).toHaveBeenCalledWith({
      path: { id: EXPERIMENT },
      headers: { 'Idempotency-Key': expect.any(String) },
    })
    wrapper.unmount()
  })

  it('saves manual rubric scores for an attempt', async () => {
    const wrapper = await mountDetail(true)
    sdk.experimentSetRubricScores.mockResolvedValue({ data: { attemptId: 'attempt-1', items: [], manual: '7' }, error: undefined })
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="rubric-score-attempt-1-style"]').setValue('7')
    await wrapper.get(`[data-testid="rubric-save-${ASSIGNMENT}"]`).trigger('click')
    await flushPromises()
    expect(sdk.experimentSetRubricScores).toHaveBeenCalledWith({
      path: { id: EXPERIMENT },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { attemptId: 'attempt-1', items: [{ rubricItemId: 'style', score: '7' }] },
    })
    wrapper.unmount()
  })
})
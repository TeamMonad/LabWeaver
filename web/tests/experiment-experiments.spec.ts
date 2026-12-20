import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import ExperimentListView from '@/views/experiment/ExperimentListView.vue'
import ExperimentDetailView from '@/views/experiment/ExperimentDetailView.vue'

const sdk = vi.hoisted(() => ({
  experimentList: vi.fn(),
  experimentListCourses: vi.fn(),
  experimentGetCourse: vi.fn(),
  experimentListEvaluations: vi.fn(),
  listPlatformProjects: vi.fn(),
  listTemplates: vi.fn(),
  listImages: vi.fn(),
  listResources: vi.fn(),
  listResourceArtifacts: vi.fn(),
  getArtifact: vi.fn(),
  downloadArtifact: vi.fn(),
  listClusters: vi.fn(),
  experimentCreate: vi.fn(),
  experimentGet: vi.fn(),
  experimentListReleases: vi.fn(),
  experimentPublishRelease: vi.fn(),
  experimentListAssignments: vi.fn(),
  experimentCreateAssignment: vi.fn(),
  experimentResetAssignment: vi.fn(),
  experimentGetOperation: vi.fn(),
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
    grader: { image: 'grader:latest', argv: ['run'], resources: { cpu: '1', memory: '2Gi' }, timeoutSeconds: 300, inputPaths: ['main.cpp'], resultPath: 'result.json' },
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

const course = { id: COURSE, name: '系统课', term: '春季', archivedAt: null, viewerRole: 'teacher' }
const profile = { name: '开发环境', imageId: 'dev-image', cpu: '1', memory: '1Gi', diskGiB: 5, egressPolicy: 'offline', maxTimeoutSeconds: 3600 }
const template = { id: 'tpl-1', name: '教学容器', version: 'v1', resources: [{ name: 'dev', kind: 'container', spec: { profile } }] }
const devImage = { imageId: 'dev-image', kind: 'container', source: { builtin: { name: 'ubuntu' } }, status: 'ready', projectId: null }
const digest = `harbor.example.edu/teaching/grader@sha256:${'d'.repeat(64)}`
const image = { imageId: 'image-1', kind: 'container', source: { builtin: { name: 'grader-reference' } }, status: 'ready', digest, projectId: null }
function page(items: unknown[]) { return { data: { items, nextCursor: null } } }
function mockExperimentList() {
  sdk.experimentListCourses.mockResolvedValue(page([course]))
  sdk.experimentGetCourse.mockResolvedValue({ data: course })
  sdk.listPlatformProjects.mockResolvedValue(page([{ id: PROJECT, name: '教学项目', effectiveRole: 'editor' }, { id: 'view', name: '只读项目', effectiveRole: 'viewer' }]))
  sdk.experimentList.mockResolvedValue({ data: { items: [experiment], nextCursor: null }, error: undefined })
}
function mockExperimentDetail(staff = true) {
  sdk.experimentGetCourse.mockResolvedValue({ data: course })
  sdk.listImages.mockResolvedValue({ data: { items: [image, devImage] } })
  sdk.listTemplates.mockResolvedValue(page([template]))
  sdk.listClusters.mockResolvedValue(page([{ id: 'cluster-1', status: 'ready', name: '运行集群' }]))
  sdk.experimentListEvaluations.mockResolvedValue(page([{ id: grade.attemptId, targetReleaseId: RELEASE, status: 'valid' }]))
  sdk.experimentGet.mockResolvedValue({ data: experiment, error: undefined })
  sdk.experimentListMembers.mockResolvedValue(page([staff ? member : { ...member, role: 'student', subjectId: 'outsider' }]))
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

  it('keeps the current course when creating an experiment with an existing writable project', async () => {
    routeState.query = { courseId: COURSE }
    mockExperimentList()
    sdk.experimentCreate.mockResolvedValue({ data: experiment })
    const wrapper = mount(ExperimentListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[data-testid="experiment-project"]').text()).not.toContain('只读项目')
    await wrapper.get('[data-testid="experiment-title"]').setValue('进程调度')
    await wrapper.get('[data-testid="experiment-project"]').setValue(PROJECT)
    await wrapper.get('[data-testid="experiment-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentCreate).toHaveBeenCalledWith(expect.objectContaining({ body: { title: '进程调度', projectId: PROJECT, courseId: COURSE } }))
    wrapper.unmount()
  })

  it('keeps readable course names but restricts creation choices to active teaching assignments', async () => {
    mockExperimentList()
    const attending = { ...course, id: 'attending', name: '旁听课程', viewerRole: 'student' }
    const assisting = { ...course, id: 'assisting', name: '助教课程', viewerRole: 'assistant' }
    sdk.experimentListCourses.mockResolvedValue(page([
      course, attending, assisting, { ...course, id: 'old', archivedAt: '2026-12-12' }, { id: 'unspecified', name: '角色未知' },
    ]))
    sdk.experimentList.mockResolvedValue(page([{ ...experiment, courseId: attending.id }]))
    const view = mount(ExperimentListView, { attachTo: document.body })
    await flushPromises()
    expect(view.text()).toContain(attending.name)
    const options = view.get('[data-testid="experiment-course"]').findAll('option')
    expect(options.map(option => option.attributes('value'))).toEqual(['', COURSE])
    expect(sdk.experimentListMembers).not.toHaveBeenCalled()
    expect(sdk.experimentGetCourse).not.toHaveBeenCalled()
    view.unmount()
  })

  it('does not replay a failed course check or switch to a standalone experiment on retry', async () => {
    mockExperimentList()
    const view = mount(ExperimentListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="experiment-title"]').setValue('实验一')
    await view.get('[data-testid="experiment-project"]').setValue(PROJECT)
    const selection = view.get('[data-testid="experiment-course"]')
    await selection.setValue(COURSE)
    sdk.experimentGetCourse.mockResolvedValueOnce({ error: problem(503, 'unavailable', '课程状态暂不可用') })
    await view.get('[data-testid="experiment-submit"]').trigger('click')
    await flushPromises()
    expect(view.text()).toContain('课程状态暂不可用')
    expect((selection.element as HTMLSelectElement).value).toBe(COURSE)
    await view.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(sdk.experimentCreate).not.toHaveBeenCalled()
    expect((selection.element as HTMLSelectElement).value).toBe(COURSE)
    sdk.experimentCreate.mockResolvedValue({ data: experiment })
    await view.get('[data-testid="experiment-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentCreate).toHaveBeenCalledTimes(1)
    expect(sdk.experimentCreate.mock.calls[0][0].body.courseId).toBe(COURSE)
    expect(sdk.experimentListMembers).not.toHaveBeenCalled()
    view.unmount()
  })

  it('blocks a revoked course create without falling back to an independent experiment', async () => {
    mockExperimentList()
    const view = mount(ExperimentListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="experiment-title"]').setValue('进程调度')
    await view.get('[data-testid="experiment-project"]').setValue(PROJECT)
    await view.get('[data-testid="experiment-course"]').setValue(COURSE)
    sdk.experimentGetCourse.mockResolvedValue({ data: { ...course, viewerRole: 'student' } })
    await view.get('[data-testid="experiment-submit"]').trigger('click')
    await flushPromises()
    expect(view.text()).toContain('任课权限已变化')
    expect(sdk.experimentCreate).not.toHaveBeenCalled()
    await view.get('[data-testid="experiment-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentCreate).not.toHaveBeenCalled()
    sdk.experimentCreate.mockResolvedValue({ data: { ...experiment, courseId: null } })
    await view.get('[data-testid="experiment-course"]').setValue('')
    await view.get('[data-testid="experiment-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentCreate).toHaveBeenCalledWith(expect.objectContaining({ body: { title: '进程调度', projectId: PROJECT, courseId: null } }))
    view.unmount()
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

  it('limits assistant delegation to assigned classes even when the account is also a global teacher', async () => {
    sdk.experimentListMembers.mockResolvedValueOnce(page([
      { ...member, role: 'assistant', sectionIds: ['class-a'] },
      { ...member, role: 'student', id: 's1', subjectId: 'other-user', sectionIds: ['class-b'] },
      { ...member, role: 'student', id: 's2', subjectId: 'own-user', sectionIds: ['class-a'] },
    ]))
    const wrapper = await mountDetail()
    expect(wrapper.text()).toContain('助教视图')
    expect(wrapper.find('[data-testid="release-publish-open"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="experiment-tab-extensions"]').exists()).toBe(false)
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="gradebook-export"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="gradebook-release"]').exists()).toBe(false)
    await wrapper.get('[data-testid="experiment-tab-assignments"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="assignment-create-open"]').trigger('click')
    await flushPromises()
    const options = document.querySelector('[data-testid="assignment-subject"]')!.textContent!
    expect(options).toContain('own-user')
    expect(options).not.toContain('other-user')
    wrapper.unmount()
  })

  it('clears a gradebook and unsaved scores when an assistant loses their class, then recovers after assignment', async () => {
    const wrapper = await mountDetail()
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="rubric-score-attempt-1-style"]').setValue('7')
    sdk.experimentListMembers.mockResolvedValue(page([{ ...member, role: 'assistant', sectionIds: [] }]))
    sdk.experimentSetRubricScores.mockResolvedValue({ error: problem(404, 'not_found', 'unavailable') })
    await wrapper.get(`[data-testid="rubric-save-${ASSIGNMENT}"]`).trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('尚未分配班级')
    expect(wrapper.find('[data-testid="gradebook-total"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="experiment-tab-gradebook"]').exists()).toBe(false)
    sdk.experimentListMembers.mockResolvedValue(page([{ ...member, role: 'assistant', sectionIds: ['class-a'] }]))
    await wrapper.get('[data-testid="experiment-refresh"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    expect((wrapper.get('[data-testid="rubric-score-attempt-1-style"]').element as HTMLInputElement).value).toBe('')
    expect(sdk.experimentSetRubricScores).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('validates the publish-release dialog before calling the API', async () => {
    const wrapper = await mountDetail(true)
    await wrapper.get('[data-testid="experiment-tab-releases"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="release-publish-open"]').trigger('click')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="release-title"]')).toBeTruthy()
    const input = document.body.querySelector<HTMLInputElement>('[data-testid="release-title"]')!
    input.value = ''
    input.dispatchEvent(new Event('input', { bubbles: true }))
    document.body.querySelector<HTMLButtonElement>('[data-testid="release-submit"]')?.click()
    await flushPromises()
    expect(sdk.experimentPublishRelease).not.toHaveBeenCalled()
    expect(document.body.querySelector('[data-testid="release-error"]')?.textContent).toContain('标题')
    wrapper.unmount()
  })

  it('pins the trusted reference grader, ignoring spoofed project images and non-ready copies', async () => {
    const wrapper = await mountDetail()
    const otherDigest = `example.org/other@sha256:${'1'.repeat(64)}`
    sdk.listImages.mockResolvedValue({ data: { items: [{ ...image, projectId: PROJECT, digest: otherDigest }, { ...image, status: 'importing', digest: otherDigest }, image, devImage] } })
    sdk.experimentPublishRelease.mockResolvedValue({ data: release })
    await wrapper.get('[data-testid="release-publish-open"]').trigger('click')
    await flushPromises()
    const date = document.querySelector<HTMLInputElement>('[data-testid="release-opens"]')!.value
    document.querySelector<HTMLButtonElement>('[data-testid="release-submit"]')!.click()
    await flushPromises()
    expect(sdk.experimentPublishRelease).toHaveBeenCalledWith(expect.objectContaining({
      body: expect.objectContaining({
        templateVersionId: template.id, opensAt: new Date(date).toISOString(), graderTemplate: 'io_cases',
        grader: expect.objectContaining({ image: digest, argv: ['python3', '/opt/lw-grader.py', 'main.cpp'], inputPaths: ['main.cpp'], resultPath: 'result.json' }),
      }),
    }))
    wrapper.unmount()
  })

  it('does not silently fall back to a similarly named image when the reference grader is missing', async () => {
    const wrapper = await mountDetail()
    sdk.listImages.mockResolvedValue({ data: { items: [{ ...image, source: { builtin: { name: 'grader-reference-dev' } } }, { ...image, projectId: PROJECT }, devImage, { ...image, source: { builtin: { name: 'grader-templates' } } }] } })
    await wrapper.get('[data-testid="release-publish-open"]').trigger('click')
    await flushPromises()
    expect(document.body.textContent).toContain('暂无就绪的内置参考评分器')
    const choices = document.querySelector<HTMLSelectElement>('[data-testid="release-grader-image"]')!
    expect(Array.from(choices.options).filter(option => !option.disabled)).toEqual([])
    expect(document.querySelector('[data-testid="release-custom-image"]')).toBeNull()
    expect(document.querySelector('[data-testid="release-grader-argv"]')).toBeNull()
    document.querySelector<HTMLButtonElement>('[data-testid="release-submit"]')!.click()
    await flushPromises()
    expect(document.querySelector('[data-testid="release-error"]')?.textContent).toContain('请选择就绪的评分器')
    expect(sdk.experimentPublishRelease).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  const material = {
    artifactId: 'private', name: 'cases.json', projectId: PROJECT, resourceId: 'dev', size: 300,
    createdAt: '2026-01-01T00:00:00Z', expiresAt: '2099-08-01T00:00:00Z', sha256: 'a'.repeat(64),
    downloadUrl: 'never-include-in-release',
  }
  function click(testId: string) {
    document.querySelector<HTMLButtonElement>(`[data-testid="${testId}"]`)!.click()
  }
  function choose(testId: string, value: string) {
    const field = document.querySelector<HTMLSelectElement>(`[data-testid="${testId}"]`)!
    field.value = value
    field.dispatchEvent(new Event('change', { bubbles: true }))
  }
  async function privateRelease() {
    const wrapper = await mountDetail()
    const resource = { resourceId: 'dev', kind: 'container', owner: { ownerService: 'workspace' }, projectId: PROJECT, createdAt: '2026-01-01T00:00:00Z' }
    sdk.listResources.mockResolvedValue(page([resource, { ...resource, resourceId: 'foreign', projectId: 'another-project' }]))
    sdk.listResourceArtifacts.mockResolvedValueOnce({ data: { items: [
      { ...material, artifactId: 'empty', size: 0 },
      { ...material, artifactId: 'oversized', size: 2 * 1024 * 1024 + 1 },
      { ...material, artifactId: 'expired', expiresAt: '2020-01-01T00:00:00Z' },
      { ...material, artifactId: 'wrong-name', name: 'secret.json' },
      { ...material, artifactId: 'wrong-project', projectId: 'foreign' },
      { ...material, artifactId: 'wrong-resource', resourceId: 'another' },
    ], nextCursor: 'more' } }).mockResolvedValue(page([material]))
    sdk.getArtifact.mockResolvedValue({ data: material })
    sdk.experimentPublishRelease.mockResolvedValue({ data: release })
    await wrapper.get('[data-testid="release-publish-open"]').trigger('click')
    await flushPromises()
    click('release-main.c')
    click('cases-private')
    await flushPromises()
    const input = document.querySelector<HTMLTextAreaElement>('[data-testid="release-instructions"]')!
    expect(input.value).toBe('')
    input.value = '从标准输入读取一个整数，输出平方。'
    input.dispatchEvent(new Event('input', { bubbles: true }))
    return wrapper
  }

  it('publishes exactly one rechecked metadata ID from a nonempty private C test artifact, never its contents or link', async () => {
    const wrapper = await privateRelease()
    const options = document.querySelector<HTMLSelectElement>('[data-testid="cases-artifact"]')!.options
    expect(Array.from(options).filter(o => !o.disabled).map(o => o.value)).toEqual(['private'])
    expect(sdk.listResourceArtifacts.mock.calls[1][0].query.cursor).toBe('more')
    click('release-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('请选择一个非空')
    expect(sdk.experimentPublishRelease).not.toHaveBeenCalled()
    choose('cases-artifact', 'private')
    click('release-submit')
    await flushPromises()
    expect(sdk.getArtifact).toHaveBeenCalledWith(expect.objectContaining({ path: { artifactId: 'private' } }))
    const { body } = sdk.experimentPublishRelease.mock.calls[0][0]
    expect(body.materials).toEqual(['private'])
    expect(body.grader.argv).toEqual(['python3', '/opt/lw-grader.py', 'main.c'])
    expect(body.grader.inputPaths).toEqual(['main.c'])
    expect(body.instructions).toBe('从标准输入读取一个整数，输出平方。')
    expect(JSON.stringify(body)).not.toContain(material.downloadUrl)
    expect(sdk.downloadArtifact).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('rejects replaced or expired materials at publish time, including an expiry inside the late window', async () => {
    const wrapper = await privateRelease()
    choose('cases-artifact', 'private')
    sdk.getArtifact.mockResolvedValueOnce({ data: { ...material, projectId: 'other' } })
    click('release-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('产物与所选版本或实验项目不符')
    const late = document.querySelector<HTMLInputElement>('[data-testid="release-late"]')!
    late.value = '2099-10-01T00:00'
    late.dispatchEvent(new Event('input', { bubbles: true }))
    await flushPromises()
    click('release-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('保留期限不足')
    expect(sdk.experimentPublishRelease).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('rechecks the 2 MiB limit even if the selected metadata initially qualified', async () => {
    const wrapper = await privateRelease()
    choose('cases-artifact', 'private')
    sdk.getArtifact.mockResolvedValueOnce({ data: { ...material, size: 2 * 1024 * 1024 + 1 } })
    click('release-submit')
    await flushPromises()
    expect(document.querySelector('[data-testid="cases-error"]')?.textContent).toContain('超过 2 MiB')
    expect(sdk.experimentPublishRelease).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('enforces the compile and built-in Python time budgets without forcing the Python default on private cases', async () => {
    const wrapper = await privateRelease()
    const timeout = document.querySelector<HTMLInputElement>('[data-testid="release-grader-timeout"]')!
    timeout.value = '19'
    timeout.dispatchEvent(new Event('input', { bubbles: true }))
    click('release-submit')
    await flushPromises()
    expect(document.activeElement).toBe(timeout)
    expect(document.querySelector('[data-testid="timeout-error"]')?.textContent).toContain('20 至 86400')
    click('cases-default')
    click('release-solution.py')
    await flushPromises()
    click('release-submit')
    await flushPromises()
    expect(document.querySelector('[data-testid="timeout-error"]')?.textContent).toContain('30 至 86400')
    expect(sdk.experimentPublishRelease).not.toHaveBeenCalled()
    click('cases-private')
    await flushPromises()
    choose('cases-artifact', 'private')
    click('release-submit')
    await flushPromises()
    expect(sdk.experimentPublishRelease.mock.calls[0][0].body.grader.timeoutSeconds).toBe(19)
    wrapper.unmount()
  })

  it('uses only the approved Python command when switching away from private cases', async () => {
    const wrapper = await privateRelease()
    choose('cases-artifact', 'private')
    click('cases-default')
    click('release-solution.py')
    await flushPromises()
    click('release-submit')
    await flushPromises()
    const { body } = sdk.experimentPublishRelease.mock.calls[0][0]
    expect(body.materials).toEqual([])
    expect(body.grader.argv).toEqual(['python3', '/opt/lw-grader.py'])
    expect(body.grader.inputPaths).toEqual(['solution.py'])
    wrapper.unmount()
  })

  it('offers the fixed xv6 script only with a ready public lab image, its matching template and grader', async () => {
    const wrapper = await mountDetail()
    const xv6 = { ...image, imageId: 'xv6-grader', source: { builtin: { name: 'grader-xv6' } }, digest: `harbor.example.edu/grader-xv6@sha256:${'a'.repeat(64)}` }
    const lab = { ...devImage, imageId: 'lab', source: { builtin: { name: 'xv6-lab' } } }
    const xv6Template = { ...template, id: 'xv6-template', resources: [{ ...template.resources[0], spec: { profile: { ...profile, imageId: 'lab' } } }] }
    sdk.listTemplates.mockResolvedValue(page([template, xv6Template]))
    sdk.listImages.mockResolvedValueOnce({ data: { items: [image, devImage, xv6, { ...lab, projectId: PROJECT }] } })
      .mockResolvedValue({ data: { items: [image, devImage, xv6, lab] } })
    sdk.experimentPublishRelease.mockResolvedValue({ data: release })
    await wrapper.get('[data-testid="release-publish-open"]').trigger('click')
    await flushPromises()
    expect(document.querySelector('[data-testid="release-grader-image"]')?.textContent).not.toContain('xv6')
    document.querySelector<HTMLButtonElement>('.form-dialog__actions .text-button')!.click()
    await flushPromises()
    await wrapper.get('[data-testid="release-publish-open"]').trigger('click')
    await flushPromises()
    choose('release-grader-image', xv6.digest)
    await flushPromises()
    expect(document.querySelector('[data-testid="cases-private"]')).toBeNull()
    expect(document.querySelector<HTMLTextAreaElement>('[data-testid="release-instructions"]')!.value).toContain('xv6-start')
    click('release-submit')
    await flushPromises()
    expect(sdk.experimentPublishRelease.mock.calls[0][0].body).toMatchObject({
      templateVersionId: 'xv6-template', graderTemplate: 'script_tests', materials: [],
      grader: { image: xv6.digest, argv: ['python3', '/opt/lw-xv6-grader.py'], inputPaths: ['student.c'], resultPath: 'result.json', timeoutSeconds: 180, resources: { cpu: '2', memory: '2Gi' } },
    })
    wrapper.unmount()
  })

  it('lets a student start a new personal assignment without entering project or resource IDs', async () => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    sdk.experimentListAssignments.mockResolvedValueOnce(page([]))
    sdk.experimentCreateAssignment.mockResolvedValue({ data: { objectId: ASSIGNMENT } })
    const wrapper = await mountDetail(false)
    await wrapper.get('[data-testid="assignment-create-open"]').trigger('click')
    await flushPromises()
    document.querySelector<HTMLButtonElement>('[data-testid="assignment-submit"]')!.click()
    await flushPromises()
    expect(sdk.experimentCreateAssignment).toHaveBeenCalledWith(expect.objectContaining({
      path: { id: EXPERIMENT }, body: { releaseId: RELEASE, projectId: null, clusterId: 'cluster-1', parameters: {} },
    }))
    wrapper.unmount()
  })

  it('rebuilds an authorized deleted personal workspace in place, keeping released grades accessible without redoing work', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    const deleted = { ...assignment, status: 'workspace_deleted', workspaceId: 'old', canRestore: true }
    sdk.experimentListAssignments.mockResolvedValueOnce(page([deleted]))
      .mockResolvedValueOnce(page([{ ...deleted, status: 'creating', workspaceId: null, canRestore: false }]))
      .mockResolvedValueOnce(page([{ ...deleted, status: 'ready', workspaceId: 'new', canRestore: false }]))
    sdk.experimentResetAssignment.mockResolvedValue({ data: { operationId: 'restore-op', objectId: ASSIGNMENT } })
    sdk.experimentGetOperation.mockResolvedValue({ data: { status: 'succeeded' } })
    sdk.experimentGradebook.mockResolvedValueOnce(page([{ ...grade, released: true }]))
    const wrapper = await mountDetail(false)
    try {
      expect(wrapper.text()).toContain('工作区已删除')
      expect(wrapper.text()).toContain('无需为了查看结果重做作业')
      expect(wrapper.find('[data-testid="assignment-workspace"]').exists()).toBe(false)
      expect(wrapper.find('[data-testid="assignment-create-open"]').exists()).toBe(false)
      await wrapper.get('[data-testid="assignment-restore"]').trigger('click')
      await flushPromises()
      expect(document.querySelector('.confirm-dialog__description')?.textContent).toContain('历史提交、评测与成绩保留')
      expect(document.activeElement?.textContent).toBe('返回，不操作')
      document.querySelector<HTMLButtonElement>('.confirm-dialog .text-button')!.click()
      await flushPromises()
      expect(sdk.experimentResetAssignment).not.toHaveBeenCalled()
      await wrapper.get('[data-testid="assignment-restore"]').trigger('click')
      await flushPromises()
      document.querySelector<HTMLButtonElement>('.confirm-dialog .filled-button')!.click()
      await flushPromises()
      expect(sdk.experimentResetAssignment).toHaveBeenCalledWith({
        path: { id: ASSIGNMENT }, headers: { 'Idempotency-Key': expect.any(String) }, body: { confirm: true },
      })
      expect(sdk.experimentCreateAssignment).not.toHaveBeenCalled()
      expect(wrapper.find('[data-testid="assignment-workspace"]').exists()).toBe(false)
      expect(wrapper.text()).toContain('操作已受理')
      await vi.advanceTimersByTimeAsync(2100)
      await flushPromises()
      expect(wrapper.get('[data-testid="assignment-workspace"]').attributes('data-to')).toContain(ASSIGNMENT)
      sdk.experimentGradebook.mockResolvedValue(page([{ ...grade, released: true }]))
      await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
      await flushPromises()
      expect(wrapper.get('[data-testid="gradebook-total"]').text()).toContain('8')
    } finally {
      wrapper.unmount()
      vi.useRealTimers()
    }
  })

  it.each([
    ['workspace_deleted', 'group', true, '小组联系任课教师'],
    ['workspace_deleted', 'individual', false, '工作区已删除'],
    ['workspace_deleted', 'individual', undefined, '工作区已删除'],
    ['workspace_deleting', 'individual', true, '正在释放原工作区'],
    ['workspace_updating', 'individual', true, '工作区准备中'],
    ['workspace_failed', 'individual', true, '工作区操作失败'],
    ['workspace_unavailable', 'individual', true, '工作区暂不可用'],
    ['failed', 'individual', false, '工作区创建失败'],
  ])('keeps %s / %s out of the editor and never offers unauthorized restoration (%s)', async (status, assignmentMode, canRestore, label) => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    sdk.experimentListReleases.mockResolvedValueOnce(page([{ ...release, snapshot: { ...release.snapshot, assignmentMode } }]))
    sdk.experimentListAssignments.mockResolvedValueOnce(page([{ ...assignment, status, workspaceId: 'old', canRestore }]))
    const wrapper = await mountDetail(false)
    expect(wrapper.text()).toContain(label)
    expect(wrapper.find('[data-testid="assignment-workspace"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="assignment-create-open"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="assignment-restore"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="assignment-stopped"]').exists()).toBe(false)
    expect(sdk.experimentResetAssignment).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('offers the original workspace for startup, not editing or rebuilding, after an explicit stop', async () => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    sdk.experimentListAssignments.mockResolvedValueOnce(page([{ ...assignment, status: 'workspace_stopped', workspaceId: 'old', canRestore: true }]))
    const wrapper = await mountDetail(false)
    expect(JSON.parse(wrapper.get('[data-testid="assignment-stopped"]').attributes('data-to'))).toEqual({ path: '/workspaces/old', query: { projectId: PROJECT } })
    expect(wrapper.find('[data-testid="assignment-restore"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="assignment-workspace"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it.each([null, 'old-workspace'])('uses server recovery permission, not a failed workspace identifier (%s)', async workspaceId => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    const failed = { ...assignment, status: 'failed', workspaceId, canRestore: true }
    sdk.experimentListAssignments.mockResolvedValueOnce(page([failed])).mockResolvedValueOnce(page([{ ...failed, canRestore: false }]))
    sdk.experimentResetAssignment.mockResolvedValue({ error: problem(409, 'conflict', '提交时段已结束') })
    const wrapper = await mountDetail(false)
    await wrapper.get('[data-testid="assignment-restore"]').trigger('click')
    await flushPromises()
    document.querySelector<HTMLButtonElement>('.confirm-dialog .filled-button')!.click()
    await flushPromises()
    expect(wrapper.text()).toContain('提交时段已结束')
    expect(wrapper.find('[data-testid="assignment-restore"]').exists()).toBe(false)
    expect(sdk.experimentResetAssignment).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('hides resets for previews, unauthorized staff rows and workspaces that are still deleting', async () => {
    sdk.experimentListAssignments.mockResolvedValueOnce(page([
      { ...assignment, id: 'ready', workspaceId: 'w', canRestore: false },
      { ...assignment, id: 'preview', status: 'workspace_deleted', preview: true, canRestore: true },
      { ...assignment, id: 'removing', status: 'workspace_deleting', canRestore: true },
      { ...assignment, id: 'recover', status: 'workspace_deleted', workspaceId: 'gone', canRestore: true },
    ]))
    const wrapper = await mountDetail()
    await wrapper.get('[data-testid="experiment-tab-assignments"]').trigger('click')
    await flushPromises()
    expect(wrapper.findAll('[data-testid^="assignment-reset-"]').map(button => button.attributes('data-testid'))).toEqual(['assignment-reset-recover'])
    expect(wrapper.get('[data-testid="assignment-reset-recover"]').text()).toBe('重建工作区')
    wrapper.unmount()
  })

  it('does not allow an empty course experiment to publish grades', async () => {
    sdk.experimentListReleases.mockResolvedValueOnce(page([]))
    sdk.experimentGradebook.mockResolvedValueOnce(page([]))
    const wrapper = await mountDetail()
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="gradebook-release"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('暂无可发布的成绩')
    wrapper.unmount()
  })

  it('never offers grade publication without an unreleased valid grade', async () => {
    sdk.experimentGradebook.mockResolvedValueOnce(page([{ ...grade, released: true }, { ...grade, assignmentId: 'pending', pending: true, score: null }]))
    const wrapper = await mountDetail()
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="gradebook-release"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('暂无可发布的成绩')
    wrapper.unmount()
  })

  it('uses the authoritative total and leaves only released grades visible to students', async () => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    // Landing on "我的作业" loads grades once for the status summary; opening
    // the gradebook reloads, and the manual refresh gets the released total.
    sdk.experimentGradebook.mockResolvedValueOnce(page([{ ...grade, score: null, manual: null }]))
      .mockResolvedValueOnce(page([{ ...grade, score: null, manual: null }]))
      .mockResolvedValueOnce(page([{ ...grade, released: true, manual: '3', score: { earned: '11', max: '20' } }]))
    const wrapper = await mountDetail(false)
    expect(wrapper.get('[data-testid="student-grade-status"]').text()).toContain('待发布')
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('成绩未发布')
    expect(wrapper.find('[data-testid="gradebook-total"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="gradebook-export"]').exists()).toBe(false)
    await wrapper.findAll('button').find(button => button.text() === '刷新成绩')!.trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="gradebook-total"]').text()).toContain('11 / 20')
    expect(wrapper.text()).toContain('其中人工评分项：3')
    wrapper.unmount()
  })

  it('lands a student on the version they already have work on and links straight to their grades', async () => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    const newer = { ...release, id: 'rel-new', version: 3, snapshot: { ...release.snapshot, title: '第三次实验', instructions: '新版说明' } }
    const older = { ...release, id: 'rel-old', version: 2, snapshot: { ...release.snapshot, title: '第二次实验', instructions: '旧版说明' } }
    const oldAssignment = { ...assignment, id: 'old-assignment', releaseId: 'rel-old' }
    const releasedGrade = page([{ ...grade, assignmentId: 'old-assignment', released: true }])
    sdk.experimentListReleases.mockResolvedValueOnce(page([newer, older]))
    sdk.experimentListAssignments.mockResolvedValueOnce(page([oldAssignment]))
    sdk.experimentGradebook.mockResolvedValueOnce(releasedGrade)
    const wrapper = await mountDetail(false)
    expect(wrapper.text()).not.toContain('还没有作业')
    expect(wrapper.text()).toContain('旧版说明')
    expect((wrapper.get('[data-testid="assignment-version"]').element as HTMLSelectElement).value).toBe('rel-old')
    const status = wrapper.get('[data-testid="student-grade-status"]')
    expect(status.text()).toContain('已发布')
    expect(status.text()).toContain('8 / 10')
    expect(wrapper.find('[data-testid="assignment-create-open"]').exists()).toBe(false)
    await wrapper.get('[data-testid="assignment-version"]').setValue('rel-new')
    await flushPromises()
    expect(wrapper.get('[data-testid="student-grade-status"]').text()).toContain('未提交')
    expect(wrapper.get('[data-testid="student-grade-status"]').text()).not.toContain('8 / 10')
    expect(wrapper.text()).toContain('当前版本还没有你的作业')
    sdk.experimentGradebook.mockResolvedValue(releasedGrade)
    await wrapper.get('[data-testid="student-gradebook-open"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="gradebook-total"]').text()).toContain('8')
    await wrapper.get('[data-testid="experiment-tab-assignments"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="student-submissions-open"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="experiment-tab-submissions"]').classes()).toContain('active')
    wrapper.unmount()
  })

  it.each([
    ['未提交', { ...grade, score: null, manual: null, attemptId: null, submissionId: null }],
    ['待发布', { ...grade }],
    ['正在评测', { ...grade, pending: true, score: null, attemptId: null }],
  ])('shows the accurate student grade status (%s) without leaking an unreleased score', async (label, gradeRow) => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    sdk.experimentGradebook.mockResolvedValueOnce(page([gradeRow]))
    const wrapper = await mountDetail(false)
    const status = wrapper.get('[data-testid="student-grade-status"]')
    expect(status.text()).toContain(label)
    if (label === '待发布') expect(status.text()).not.toContain('8 / 10')
    wrapper.unmount()
  })

  it('shows unsubmitted with direct grade links when a student has no assignment yet', async () => {
    meState.value.data = { ...meState.value.data, subject: 'outsider', roles: [] }
    sdk.experimentListAssignments.mockResolvedValueOnce(page([]))
    sdk.experimentGradebook.mockResolvedValueOnce(page([]))
    const wrapper = await mountDetail(false)
    expect(wrapper.get('[data-testid="student-grade-status"]').text()).toContain('未提交')
    expect(wrapper.text()).toContain('还没有作业')
    expect(wrapper.find('[data-testid="assignment-create-open"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="student-gradebook-open"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="student-submissions-open"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('resets an assignment only after confirmation, sending confirm=true', async () => {
    sdk.experimentListAssignments.mockResolvedValueOnce(page([{ ...assignment, workspaceId: 'workspace', canRestore: true }]))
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

  it.each(['\uFEFF', ''])('downloads the original UTF-8 gradebook including its optional BOM (%j)', async (bom) => {
    const wrapper = await mountDetail()
    const csv = new Uint8Array(new TextEncoder().encode(`${bom}学号,姓名,总分\r\n202601,李同学,17\r\n`))
    sdk.experimentExportGradebook.mockResolvedValue({ data: csv.buffer, headers: { 'content-type': 'text/csv; charset=utf-8' } })
    const clicked = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => undefined)
    const objectUrl = vi.fn((_blob: Blob) => 'blob:gradebook')
    vi.stubGlobal('URL', Object.assign(class extends URL {}, { createObjectURL: objectUrl, revokeObjectURL: vi.fn() }))
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
      await flushPromises()
      await wrapper.get('[data-testid="gradebook-export"]').trigger('click')
      await flushPromises()
      expect(sdk.experimentExportGradebook).toHaveBeenCalledWith(expect.objectContaining({ path: { id: EXPERIMENT }, responseType: 'arraybuffer' }))
      expect(clicked.mock.instances[0]).toHaveProperty('download', `gradebook-${EXPERIMENT}.csv`)
      await vi.advanceTimersByTimeAsync(1)
      const file = objectUrl.mock.calls[0][0]
      expect(file.type).toBe('text/csv;charset=utf-8')
      const reader = new FileReader()
      const { promise, resolve } = Promise.withResolvers<Uint8Array>()
      reader.onload = () => resolve(new Uint8Array(reader.result as ArrayBuffer))
      reader.readAsArrayBuffer(file)
      expect(await promise).toEqual(csv)
    } finally {
      vi.useRealTimers()
      vi.unstubAllGlobals()
      clicked.mockRestore()
      wrapper.unmount()
    }
  })

  it('clears stale grades and recovers course permissions on a refused CSV export', async () => {
    const wrapper = await mountDetail()
    await wrapper.get('[data-testid="experiment-tab-gradebook"]').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="gradebook-total"]').exists()).toBe(true)
    sdk.experimentExportGradebook.mockResolvedValue({ error: problem(403, 'forbidden', '无法导出成绩册') })
    await wrapper.get('[data-testid="gradebook-export"]').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="gradebook-total"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('重新读取权限')
    expect(wrapper.text()).toContain('forbidden')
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
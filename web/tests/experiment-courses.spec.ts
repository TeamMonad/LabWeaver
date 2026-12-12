import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { computed } from 'vue'
import type * as Sdk from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import CourseListView from '@/views/experiment/CourseListView.vue'
import CourseDetailView from '@/views/experiment/CourseDetailView.vue'

const sdk = vi.hoisted(() => ({
  experimentListCourses: vi.fn(),
  listPlatformProjects: vi.fn(),
  experimentCreateCourse: vi.fn(),
  experimentGetCourse: vi.fn(),
  experimentListMembers: vi.fn(),
  experimentSetMember: vi.fn(),
  experimentListGroups: vi.fn(),
  experimentList: vi.fn(),
  experimentListReleases: vi.fn(),
  experimentCreateGroup: vi.fn(),
  experimentListSections: vi.fn(),
  experimentCreateSection: vi.fn(),
  experimentGetInvite: vi.fn(),
  experimentSetInvite: vi.fn(),
  experimentImportRoster: vi.fn(),
  experimentCopyCourse: vi.fn(),
  experimentArchiveCourse: vi.fn(),
  experimentForceUpgrade: vi.fn(),
}))
const meState = vi.hoisted(() => ({
  value: {
    kind: 'success',
    data: {
      issuer: 'keycloak',
      subject: 'teacher-1',
      username: 'teacher1',
      displayName: ' Teachers ',
      email: null,
      roles: ['teacher'],
      accountStatus: null,
      organizations: [{ id: '00000000-0000-0000-0000-0000000000c0', name: '计算机学院', kind: 'college', member: true, admin: false }],
      consent: { required: false, agreedVersion: null },
    },
  },
}))
const routeState = vi.hoisted(() => ({ params: { courseId: '' } as Record<string, string>, query: {} as Record<string, string> }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, useRouter: () => ({ push: vi.fn() }), useRoute: () => routeState, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})
vi.mock('@/composables/useAccount', () => ({
  useMe: () => ({ me: computed(() => meState.value), load: vi.fn().mockResolvedValue(undefined) }),
}))

const COURSE = '0198f3a4-0000-7000-8000-0000000000a1'
const ORG = '00000000-0000-0000-0000-0000000000c0'

const course = {
  id: COURSE,
  name: '操作系统原理',
  billingProjectId: '0198f3a4-0000-7000-8000-0000000000b2',
  organizationId: ORG,
  term: '2026-春',
  archivedAt: null,
  concurrencyCap: 50,
  inviteEnabled: false,
  groupMin: 2,
  groupMax: 4,
  groupLockAt: null,
  createdAt: '2026-01-01T00:00:00.000Z',
}
const archivedCourse = { ...course, id: '0198f3a4-0000-7000-8000-0000000000a2', name: '离散数学', archivedAt: '2026-06-01T00:00:00.000Z', term: '2025-秋' }

const member = { id: '0198f3a4-0000-7000-8000-0000000000m1', courseId: COURSE, issuer: 'keycloak', subjectId: 'teacher-1', role: 'teacher', createdAt: '2026-01-01T00:00:00.000Z' }
const studentMember = { ...member, id: '0198f3a4-0000-7000-8000-0000000000m2', subjectId: 'student-1', role: 'student' }

const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-t', retryable: false, diagnosticCode, detail, violations: [] })

function mockCourseList() {
  sdk.listPlatformProjects.mockResolvedValue({ data: { items: [{ id: course.billingProjectId, effectiveRole: 'owner', name: '教学项目' }], nextCursor: null } })
  sdk.experimentListCourses.mockResolvedValue({ data: { items: [course, archivedCourse], nextCursor: null }, error: undefined })
}
function mockCourseDetail(staff = true) {
  sdk.experimentList.mockResolvedValue({ data: { items: [{ id: 'lab', courseId: COURSE, title: '进程' }], nextCursor: null } })
  sdk.experimentListReleases.mockResolvedValue({ data: { items: [{ id: 'rel-1', version: 1, snapshot: { title: '实验一' } }], nextCursor: null } })
  sdk.experimentGetCourse.mockResolvedValue({ data: course, error: undefined })
  sdk.experimentListMembers.mockResolvedValue({ data: { items: staff ? [member, studentMember] : [member], nextCursor: null }, error: undefined })
  sdk.experimentListGroups.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
  sdk.experimentListSections.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
  sdk.experimentGetInvite.mockResolvedValue({ data: { enabled: false, hasCode: false }, error: undefined })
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
      organizations: [{ id: ORG, name: '计算机学院', kind: 'college', member: true, admin: false }],
      consent: { required: false, agreedVersion: null },
    },
  }
  routeState.params = { courseId: '' }
  routeState.query = {}
  document.body.innerHTML = ''
})

describe('CourseListView', () => {
  it('lists courses with term and status, and shows the create form to teachers', async () => {
    mockCourseList()
    const wrapper = mount(CourseListView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.experimentListCourses).toHaveBeenCalledWith({ query: { limit: 50 } })
    expect(wrapper.text()).toContain('操作系统原理')
    expect(wrapper.text()).toContain('2026-春')
    expect(wrapper.text()).toContain('进行中')
    expect(wrapper.text()).toContain('已归档')
    expect(wrapper.find('[data-testid="course-submit"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('hides the create form from non-teachers', async () => {
    meState.value = { ...meState.value, data: { ...meState.value.data, roles: [] } }
    mockCourseList()
    const wrapper = mount(CourseListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="course-submit"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('操作系统原理')
    wrapper.unmount()
  })

  it('shows a readable error when the course list fails', async () => {
    sdk.experimentListCourses.mockResolvedValue({ data: undefined, error: problem(503, 'LW_INTERNAL_ERROR', 'boom') })
    const wrapper = mount(CourseListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('.diagnostic-banner').exists()).toBe(true)
    wrapper.unmount()
  })

  it('validates the create form before calling the API', async () => {
    mockCourseList()
    const wrapper = mount(CourseListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="course-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentCreateCourse).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('请填写课程名称')
    wrapper.unmount()
  })

  it('joins the linked course using the signed-in identity and the separately entered code', async () => {
    const id = '0198f3a4-0000-7000-8000-0000000000a3'
    routeState.query = { join: id }
    meState.value.data = { ...meState.value.data, issuer: 'campus', subject: 's-123', roles: [] }
    mockCourseList()
    sdk.experimentSetMember.mockResolvedValue({ data: studentMember })
    const wrapper = mount(CourseListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="join-code"]').setValue('new-code')
    await wrapper.get('[data-testid="join-course"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentSetMember).toHaveBeenCalledWith({
      path: { id }, headers: { 'Idempotency-Key': expect.any(String) },
      body: { issuer: 'campus', subjectId: 's-123', role: 'student', inviteCode: 'new-code' },
    })
    expect((wrapper.get('[data-testid="join-code"]').element as HTMLInputElement).value).toBe('')
    wrapper.unmount()
  })

  it('does not demote existing teachers when opening their own invitation', async () => {
    routeState.query = { join: COURSE }
    mockCourseList()
    const wrapper = mount(CourseListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="join-code"]').setValue('new-code')
    await wrapper.get('[data-testid="join-course"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentSetMember).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('creates a course using a selected owner billing project', async () => {
    mockCourseList()
    sdk.experimentCreateCourse.mockResolvedValue({ data: course, error: undefined })
    const wrapper = mount(CourseListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="course-name"]').setValue('编译原理')
    await wrapper.get('[data-testid="course-billing"]').setValue(course.billingProjectId)
    await wrapper.get('[data-testid="course-term"]').setValue('2026-秋')
    await wrapper.get('[data-testid="course-concurrency"]').setValue('30')
    await wrapper.get('[data-testid="course-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentCreateCourse).toHaveBeenCalledWith({
      headers: { 'Idempotency-Key': expect.any(String) },
      body: {
        name: '编译原理',
        term: '2026-秋',
        organizationId: null,
        concurrencyCap: 30,
        groupMin: null,
        groupMax: null,
        billingProjectId: course.billingProjectId,
      },
    })
    wrapper.unmount()
  })
})

describe('CourseDetailView', () => {
  async function mountDetail() {
    routeState.params = { courseId: COURSE }
    mockCourseDetail(true)
    const wrapper = mount(CourseDetailView, { attachTo: document.body })
    await flushPromises()
    return wrapper
  }

  it('shows staff tabs for course staff and hides them from students', async () => {
    const staff = await mountDetail()
    expect(staff.text()).toContain('操作系统原理')
    expect(staff.find('[data-testid="course-tab-members"]').exists()).toBe(true)
    expect(staff.find('[data-testid="course-tab-invite"]').exists()).toBe(true)
    expect(staff.find('[data-testid="course-tab-roster"]').exists()).toBe(true)
    staff.unmount()

    // A student (not in the member list) sees no staff tabs.
    meState.value = { ...meState.value, data: { ...meState.value.data, subject: 'outsider', roles: [] } }
    routeState.params = { courseId: COURSE }
    mockCourseDetail(false)
    const student = mount(CourseDetailView, { attachTo: document.body })
    await flushPromises()
    expect(student.find('[data-testid="course-tab-members"]').exists()).toBe(false)
    expect(student.find('[data-testid="course-experiments-link"]').exists()).toBe(true)
    student.unmount()
  })

  it('generates an invite code and shows it once', async () => {
    const wrapper = await mountDetail()
    sdk.experimentSetInvite.mockResolvedValue({ data: { enabled: true, hasCode: true, code: 'INVITE-XYZ' }, error: undefined })
    await wrapper.get('[data-testid="course-tab-invite"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="invite-toggle"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentSetInvite).toHaveBeenCalledWith({
      path: { id: COURSE },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { enabled: true, reset: true },
    })
    expect(wrapper.get('[data-testid="invite-code"]').text()).toContain('INVITE-XYZ')
    expect(wrapper.get('[data-testid="invite-link"]').text()).toBe(`${location.origin}/experiments/courses?join=${COURSE}`)
    wrapper.unmount()
  })

  it('imports a roster and shows the preview result', async () => {
    const wrapper = await mountDetail()
    sdk.experimentImportRoster.mockResolvedValue({ data: { imported: 2, pending: 1, sections: 1 }, error: undefined })
    await wrapper.get('[data-testid="course-tab-roster"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="roster-csv"]').setValue('2023001,张三,一班,student\n2023002,李四,二班,student')
    await wrapper.get('[data-testid="roster-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentImportRoster).toHaveBeenCalledWith({
      path: { id: COURSE },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { csv: '2023001,张三,一班,student\n2023002,李四,二班,student' },
    })
    expect(wrapper.get('[data-testid="roster-result"]').text()).toContain('直接加入 2 人')
    expect(wrapper.get('[data-testid="roster-result"]').text()).toContain('待加入 1 人')
    wrapper.unmount()
  })

  it('schedules a force-upgrade more than 24h out with an idempotency key', async () => {
    const wrapper = await mountDetail()
    const executeAt = '2099-05-15T18:30'
    sdk.experimentForceUpgrade.mockResolvedValue({ data: { courseId: COURSE, releaseId: 'rel-1', executeAt, assignments: 3 }, error: undefined })
    await wrapper.get('[data-testid="course-force-upgrade"]').trigger('click')
    await flushPromises()
    const version = document.querySelector<HTMLSelectElement>('[data-testid="force-release"]')!
    version.value = 'rel-1'
    version.dispatchEvent(new Event('change'))
    const time = document.querySelector<HTMLInputElement>('[data-testid="force-execute-at"]')!
    time.value = executeAt
    time.dispatchEvent(new Event('input', { bubbles: true }))
    await flushPromises()
    document.body.querySelector<HTMLButtonElement>('[data-testid="force-submit"]')?.click()
    await flushPromises()
    expect(sdk.experimentForceUpgrade).toHaveBeenCalledWith({
      path: { id: COURSE },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { releaseId: 'rel-1', executeAt: new Date(executeAt).toISOString() },
    })
    wrapper.unmount()
  })

  it('refuses a force-upgrade scheduled less than 24h out', async () => {
    const wrapper = await mountDetail()
    await wrapper.get('[data-testid="course-force-upgrade"]').trigger('click')
    await flushPromises()
    const view = wrapper.vm as unknown as { forceForm: { releaseId: string; executeAt: string } }
    view.forceForm.releaseId = 'rel-1'
    view.forceForm.executeAt = '2020-01-01T12:00'
    await flushPromises()
    document.body.querySelector<HTMLButtonElement>('[data-testid="force-submit"]')?.click()
    await flushPromises()
    expect(sdk.experimentForceUpgrade).not.toHaveBeenCalled()
    expect(document.body.querySelector('[data-testid="force-error"]')?.textContent).toContain('24 小时')
    wrapper.unmount()
  })
})
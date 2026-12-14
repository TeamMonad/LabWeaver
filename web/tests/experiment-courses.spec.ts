import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { computed, reactive } from 'vue'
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
  experimentRemoveMember: vi.fn(),
  searchDirectoryUsers: vi.fn(),
  listPools: vi.fn(),
  getPoolAllocation: vi.fn(),
  getAdminCourseLimits: vi.fn(),
  getAdminProjectLimits: vi.fn(),
  putAdminProjectLimits: vi.fn(),
  listReservations: vi.fn(),
  createReservation: vi.fn(),
  approveReservation: vi.fn(),
  cancelReservation: vi.fn(),
  listTemplates: vi.fn(),
  listNodeGroups: vi.fn(),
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
const routeState = reactive({ params: { courseId: '' } as Record<string, string>, query: {} as Record<string, string> })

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
  sdk.experimentListMembers.mockResolvedValue({ data: { items: staff ? [member, studentMember] : [{ ...studentMember, subjectId: 'outsider' }], nextCursor: null }, error: undefined })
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

    // Students can see their own membership but no staff tabs.
    meState.value = { ...meState.value, data: { ...meState.value.data, subject: 'outsider', roles: [] } }
    routeState.params = { courseId: COURSE }
    mockCourseDetail(false)
    const student = mount(CourseDetailView, { attachTo: document.body })
    await flushPromises()
    expect(student.find('[data-testid="course-tab-members"]').exists()).toBe(false)
    expect(student.find('[data-testid="course-experiments-link"]').exists()).toBe(true)
    student.unmount()
  })

  const sections = [{ id: 'a', courseId: COURSE, name: '甲班' }, { id: 'b', courseId: COURSE, name: '乙班' }]
  const assistant = { ...studentMember, id: 'ta', role: 'assistant', subjectId: 'ta-1', sectionIds: ['a'] }
  const page = (items: unknown[]) => ({ data: { items, nextCursor: null } })
  async function membersPage(rows: unknown[]) {
    routeState.params = { courseId: COURSE }
    mockCourseDetail()
    sdk.experimentListMembers.mockResolvedValue(page(rows))
    sdk.experimentListSections.mockResolvedValue(page(sections))
    const wrapper = mount(CourseDetailView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="course-tab-members"]').trigger('click')
    return wrapper
  }
  function click(id: string) {
    document.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`)!.click()
  }
  function enter(id: string, value: string) {
    const input = document.querySelector<HTMLInputElement | HTMLSelectElement>(`[data-testid="${id}"]`)!
    input.value = value
    input.dispatchEvent(new Event(input instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }))
  }

  it('saves only the selected assistant classes, then clears all classes explicitly', async () => {
    const wrapper = await membersPage([member, assistant, studentMember])
    sdk.experimentSetMember.mockResolvedValue({ data: assistant })
    await wrapper.get('[data-testid="member-edit-ta"]').trigger('click')
    await flushPromises()
    expect(document.querySelector<HTMLInputElement>('[data-testid="member-section-a"]')!.checked).toBe(true)
    click('member-section-b')
    click('member-submit')
    await flushPromises()
    expect(sdk.experimentSetMember.mock.calls[0][0].body).toEqual({ issuer: assistant.issuer, subjectId: assistant.subjectId, role: 'assistant', sectionIds: ['a', 'b'] })
    await wrapper.get('[data-testid="member-edit-ta"]').trigger('click')
    await flushPromises()
    click('member-section-a')
    click('member-submit')
    await flushPromises()
    expect(sdk.experimentSetMember.mock.calls[1][0].body.sectionIds).toEqual([])
    wrapper.unmount()
  })

  it('changes roles only after confirmation and does not carry assistant classes over to a student', async () => {
    const wrapper = await membersPage([member, { ...assistant, sectionIds: ['a', 'b'] }])
    sdk.experimentSetMember.mockResolvedValue({ data: studentMember })
    await wrapper.get('[data-testid="member-edit-ta"]').trigger('click')
    await flushPromises()
    enter('member-role', 'student')
    await flushPromises()
    expect(document.querySelector<HTMLSelectElement>('[data-testid="member-section"]')!.value).toBe('')
    enter('member-section', 'b')
    click('member-submit')
    await flushPromises()
    expect(sdk.experimentSetMember).not.toHaveBeenCalled()
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.experimentSetMember.mock.calls[0][0].body).toEqual({ issuer: assistant.issuer, subjectId: assistant.subjectId, role: 'student', sectionIds: ['b'] })
    wrapper.unmount()
  })

  it('selects a directory identity and a single class without typing an issuer or subject', async () => {
    const wrapper = await membersPage([member])
    sdk.searchDirectoryUsers.mockResolvedValue({ data: [{ username: '24001', displayName: '学生甲', issuer: 'campus', subjectId: 'account' }] })
    sdk.experimentSetMember.mockResolvedValue({ data: studentMember })
    await wrapper.get('[data-testid="member-add"]').trigger('click')
    await flushPromises()
    enter('member-search', '24001')
    click('member-search-submit')
    await flushPromises()
    document.querySelector<HTMLInputElement>('input[name="account"]')!.click()
    enter('member-section', 'b')
    click('member-submit')
    await flushPromises()
    expect(sdk.experimentSetMember.mock.calls[0][0].body).toEqual({ issuer: 'campus', subjectId: 'account', role: 'student', sectionIds: ['b'] })
    wrapper.unmount()
  })

  it('excludes mixed groups and drops the previous student list after the assistant is reassigned', async () => {
    const own = { ...assistant, subjectId: member.subjectId }
    const student = { ...studentMember, sectionIds: ['a'] }
    const foreign = { ...studentMember, id: 'outside', issuer: 'unrelated', sectionIds: ['b'] }
    sdk.experimentListGroups.mockResolvedValueOnce(page([{ id: 'ours', name: '可管理小组', projectId: 'proj', members: [student] }, { id: 'mixed', name: '混班小组', projectId: 'proj', members: [student, foreign] }]))
    const wrapper = await membersPage([own, student, foreign])
    expect(wrapper.find('[data-testid="member-add"]').exists()).toBe(false)
    await wrapper.get('[data-testid="course-tab-groups"]').trigger('click')
    expect(wrapper.text()).toContain('可管理小组')
    expect(wrapper.text()).not.toContain('混班小组')
    sdk.experimentListMembers.mockResolvedValue(page([{ ...own, sectionIds: ['b'] }]))
    document.dispatchEvent(new Event('visibilitychange'))
    await flushPromises()
    expect(wrapper.text()).not.toContain('可管理小组')
    expect(wrapper.text()).not.toContain('student-1')
    wrapper.unmount()
  })

  it('keeps the last teacher, confirms removal by identity, then refreshes the authoritative roster', async () => {
    const wrapper = await membersPage([member, { ...studentMember, studentNumber: '24123', displayName: '王同学' }])
    expect(wrapper.find(`[data-testid="member-remove-${member.id}"]`).exists()).toBe(false)
    expect(wrapper.text()).toContain('王同学 · 24123')
    sdk.experimentRemoveMember.mockResolvedValue({ data: studentMember })
    sdk.experimentListMembers.mockResolvedValue(page([member]))
    await wrapper.get(`[data-testid="member-remove-${studentMember.id}"]`).trigger('click')
    await flushPromises()
    expect(document.body.textContent).toContain('不会自动回组')
    expect(sdk.experimentRemoveMember).not.toHaveBeenCalled()
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.experimentRemoveMember).toHaveBeenCalledWith({ path: { id: COURSE }, headers: { 'Idempotency-Key': expect.any(String) }, body: { issuer: studentMember.issuer, subjectId: studentMember.subjectId } })
    expect(wrapper.text()).not.toContain('24123')
    expect(wrapper.text()).toContain('成员已移除')
    wrapper.unmount()
  })

  it('discards open editor and private data when the member mutation is denied after reassignment', async () => {
    const wrapper = await membersPage([member, assistant, { ...studentMember, displayName: '不可见学生' }])
    sdk.experimentSetMember.mockResolvedValue({ error: problem(403, 'forbidden', 'role changed') })
    sdk.experimentListMembers.mockResolvedValue(page([{ ...member, role: 'assistant', sectionIds: [] }]))
    await wrapper.get('[data-testid="member-edit-ta"]').trigger('click')
    await flushPromises()
    click('member-section-b')
    click('member-submit')
    await flushPromises()
    expect(document.querySelector('[data-testid="member-submit"]')).toBeNull()
    expect(wrapper.text()).not.toContain('不可见学生')
    expect(wrapper.text()).toContain('未分班的助教')
    expect(wrapper.find('[data-testid="course-tab-members"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="course-tab-invite"]').exists()).toBe(false)
    expect(sdk.experimentSetMember).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('does not retain a previous course’s invite code or uncommitted roster while switching', async () => {
    const wrapper = await mountDetail()
    sdk.experimentSetInvite.mockResolvedValue({ data: { enabled: true, hasCode: true, code: 'old-invite' } })
    await wrapper.get('[data-testid="course-tab-invite"]').trigger('click')
    await wrapper.get('[data-testid="invite-toggle"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="course-tab-roster"]').trigger('click')
    await wrapper.get('[data-testid="roster-csv"]').setValue('old-student')
    const second = { ...course, id: 'other', name: '另一门课' }
    sdk.experimentGetCourse.mockResolvedValue({ data: second })
    sdk.experimentListMembers.mockResolvedValue(page([{ ...member, courseId: second.id }]))
    routeState.params = { courseId: second.id }
    await flushPromises()
    expect(wrapper.text()).toContain(second.name)
    await wrapper.get('[data-testid="course-tab-invite"]').trigger('click')
    expect(wrapper.text()).not.toContain('old-invite')
    await wrapper.get('[data-testid="course-tab-roster"]').trigger('click')
    expect((wrapper.get('[data-testid="roster-csv"]').element as HTMLTextAreaElement).value).toBe('')
    wrapper.unmount()
  })

  it('scopes the pool, timezone-aware current window and teacher request to the opened course', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(new Date('2026-06-07T16:30:00Z'))
    const wrapper = await mountDetail()
    try {
      sdk.listPools.mockResolvedValue(page([{ id: 'other', kind: 'course', ownerId: 'other' }, { id: 'mine', kind: 'course', ownerId: COURSE }]))
      sdk.getPoolAllocation.mockResolvedValue({ data: { runningEnvironments: 4, concurrencyCap: 4, waiting: 2 } })
      const reservation = { id: 'own', courseId: COURSE, startTime: '00:00:00', endTime: '01:00:00', timezone: 'Asia/Shanghai', weekdayMask: 1, count: 3, templateVersionId: 'tpl', status: 'approved', nodeGroup: '' }
      sdk.listReservations.mockResolvedValue(page([reservation, { ...reservation, courseId: 'other', id: 'foreign', nodeGroup: 'foreign-group' }]))
      sdk.listTemplates.mockResolvedValue(page([{ id: 'tpl', visibility: 'platform', name: 'C++', version: 'v1' }, { id: 'foreign', visibility: 'course', ownerId: 'other', name: '其他模板' }]))
      sdk.listNodeGroups.mockResolvedValue({ data: { items: [{ name: 'cpu' }] } })
      sdk.createReservation.mockResolvedValue({ data: { ...reservation, status: 'pending' } })
      await wrapper.get('[data-testid="course-tab-capacity"]').trigger('click')
      await flushPromises()
      expect(sdk.getPoolAllocation).toHaveBeenCalledWith({ path: { id: 'mine' } })
      expect(wrapper.text()).toContain('已批准 · 当前时段')
      expect(wrapper.text()).not.toContain('foreign-group')
      expect(wrapper.get('[data-testid="course-capacity"]').text()).toContain('排队等待 2')
      expect(wrapper.find('[data-testid="course-limits"]').exists()).toBe(false)
      expect(sdk.getAdminCourseLimits).not.toHaveBeenCalled()
      expect(sdk.getAdminProjectLimits).not.toHaveBeenCalled()
      await wrapper.get('[data-testid="reservation-open"]').trigger('click')
      await flushPromises()
      expect(document.body.textContent).not.toContain('其他模板')
      enter('reservation-template', 'tpl')
      enter('reservation-start', '10:00')
      enter('reservation-end', '09:00')
      click('weekday-0')
      await flushPromises()
      click('weekday-6')
      await flushPromises()
      click('reservation-submit')
      await flushPromises()
      expect(sdk.createReservation).not.toHaveBeenCalled()
      expect(document.body.textContent).toContain('不可跨午夜')
      enter('reservation-end', '11:00')
      click('reservation-submit')
      await flushPromises()
      expect(sdk.createReservation.mock.calls[0][0].body).toEqual({ courseId: COURSE, templateVersionId: 'tpl', count: 1, weekdayMask: 65, nodeGroup: '', startTime: '10:00', endTime: '11:00', timezone: 'Asia/Shanghai' })
      expect(wrapper.text()).toContain('课堂预留：待审批')
    } finally { wrapper.unmount(); vi.useRealTimers() }
  })

  const payer = course.billingProjectId
  const baseLimits = {
    projectId: payer, cpu: '1500m', memory: '4Gi', storageGiB: 20, vmCount: 2,
    gpu: 0, privilegedContainers: false, isDefault: false, revision: 4,
  } satisfies Sdk.ProjectLimits
  const quota = {
    courseId: COURSE, coursePoolId: 'course-pool', payerProjectId: payer, limits: baseLimits,
    approved: true, overcommitted: false, concurrencyCap: course.concurrencyCap, missingIndividualProjects: 2,
    available: { cpu: '4000m', memory: String(9 * 2 ** 30), storageGib: 60, vmCount: 6, gpu: '0' },
    students: [
      { projectId: 'reserved-private', limits: { ...baseLimits, projectId: 'reserved-private' }, reserved: true },
      { projectId: 'custom-private', limits: { ...baseLimits, projectId: 'custom-private', cpu: '1', memory: '2Gi' }, reserved: false },
    ],
  } satisfies Sdk.CourseLimits
  async function showQuota(override: Partial<Sdk.Course> = {}) {
    meState.value.data.roles = ['platform_admin']
    routeState.params = { courseId: COURSE }
    mockCourseDetail()
    sdk.experimentGetCourse.mockResolvedValue({ data: { ...course, ...override } })
    sdk.listPools.mockResolvedValue(page([{ kind: 'course', ownerId: COURSE, id: 'course-pool' }]))
    sdk.getPoolAllocation.mockResolvedValue({ data: { poolId: 'course-pool', concurrencyCap: course.concurrencyCap, runningEnvironments: 1, waiting: 0 } })
    sdk.listTemplates.mockResolvedValue(page([]))
    sdk.listReservations.mockResolvedValue(page([]))
    const view = mount(CourseDetailView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.getAdminCourseLimits).not.toHaveBeenCalled()
    await view.get('[data-testid="course-tab-capacity"]').trigger('click')
    await flushPromises()
    return view
  }

  it('does not fetch hidden-payer details for a personal or archived course', async () => {
    for (const override of [{ organizationId: null }, { archivedAt: '2031-03-01T00:00:00Z' }]) {
      const view = await showQuota(override)
      expect(view.find('[data-testid="course-limits"]').exists()).toBe(false)
      expect(sdk.getAdminCourseLimits).not.toHaveBeenCalled()
      expect(sdk.getAdminProjectLimits).not.toHaveBeenCalled()
      view.unmount()
    }
  })

  it('budgets only unreserved personal projects, includes missing students and exposes no individual identifiers', async () => {
    sdk.getAdminCourseLimits.mockResolvedValue({ data: quota })
    const view = await showQuota()
    const summary = view.get('[data-testid="course-limit-summary"]').text()
    expect(summary).toContain('已批准')
    expect(summary).toContain('已预留个人项目 1 / 2')
    expect(summary).toContain('尚缺个人项目 2 人')
    const rows = view.get('[data-testid="course-limits"]').findAll('tbody tr')
    expect(rows[0].text()).toContain('4 核')
    expect(rows[0].text()).not.toContain('余量不足')
    expect(rows[1].text()).toContain('9.00 GiB')
    expect(rows[1].text()).toContain('10.00 GiB（余量不足）')
    expect(view.html()).not.toMatch(/reserved-private|custom-private/)
    const link = JSON.parse(view.get('[data-testid="course-pool-link"]').attributes('data-to'))
    expect(link).toEqual({ path: '/supervisor/pools', query: { poolId: 'course-pool' } })
    await view.get('[data-testid="capacity-refresh"]').trigger('click')
    await flushPromises()
    expect(sdk.getAdminCourseLimits).toHaveBeenCalledTimes(1)
    expect(sdk.getAdminProjectLimits).not.toHaveBeenCalled()
    expect(sdk.putAdminProjectLimits).not.toHaveBeenCalled()
    view.unmount()
  })

  it('requires explicit confirmation even for unchanged defaults and refreshes the approval independently of the project receipt', async () => {
    const defaultLimits = { ...baseLimits, revision: 0, isDefault: true }
    sdk.getAdminCourseLimits.mockResolvedValueOnce({ data: { ...quota, limits: defaultLimits, approved: false } }).mockResolvedValue({ data: { ...quota, overcommitted: true } })
    sdk.getAdminProjectLimits.mockResolvedValue({ data: { ...defaultLimits, gpu: 2 } })
    sdk.putAdminProjectLimits.mockResolvedValue({ data: { ...baseLimits, gpu: 2 } })
    const view = await showQuota()
    expect(sdk.getAdminCourseLimits).toHaveBeenCalledWith({ path: { courseId: COURSE } })
    expect(view.get('[data-testid="course-limit-summary"]').text()).toContain('未批准')
    await view.get('[data-testid="course-limits-edit"]').trigger('click')
    await flushPromises()
    expect(sdk.getAdminProjectLimits).toHaveBeenCalledWith({ path: { projectId: payer } })
    expect(view.get<HTMLInputElement>('[data-testid="limits-gpu"]').element.readOnly).toBe(true)
    await view.get('[data-testid="limits-save"]').trigger('click')
    await flushPromises()
    expect(document.activeElement?.textContent).toBe('返回，不修改')
    expect(document.querySelector('.confirm-dialog__description')?.textContent).toContain('同时批准单学生上限')
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .text-button')!.click()
    await flushPromises()
    expect(sdk.putAdminProjectLimits).not.toHaveBeenCalled()
    await view.get('[data-testid="limits-save"]').trigger('click')
    await flushPromises()
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.putAdminProjectLimits).toHaveBeenCalledWith({
      path: { projectId: payer }, headers: { 'If-Match': '"0"' },
      body: { cpu: '1500m', memory: '4Gi', storageGiB: 20, gpu: 2, vmCount: 2, privilegedContainers: false },
    })
    expect(sdk.getAdminCourseLimits).toHaveBeenCalledTimes(2)
    expect(view.get('[data-testid="course-limit-summary"]').text()).toContain('已批准')
    expect(view.text()).toContain('课程池或上级池已超配')
    expect(view.find('[data-testid="limits-save"]').exists()).toBe(false)
    view.unmount()
  })

  it('refuses to edit missing, forbidden or mismatched course bindings', async () => {
    for (const response of [
      { error: problem(403, 'forbidden', 'denied') },
      { error: problem(404, 'not_found', 'not linked') },
      { data: { ...quota, payerProjectId: 'other-payer' } },
      { data: { ...quota, coursePoolId: 'other-pool' } },
      { data: { ...quota, limits: { ...baseLimits, projectId: 'other-payer' } } },
    ]) {
      sdk.getAdminCourseLimits.mockResolvedValueOnce(response)
      const view = await showQuota()
      expect(view.get('[data-testid="course-limits"]').find('[role="alert"]').exists()).toBe(true)
      expect(view.find('[data-testid="course-limits-edit"]').exists()).toBe(false)
      expect(sdk.getAdminProjectLimits).not.toHaveBeenCalled()
      view.unmount()
      sdk.getAdminCourseLimits.mockClear()
    }
  })

  it('keeps an approval draft on revision conflict without retrying or reusing the stale revision', async () => {
    sdk.getAdminCourseLimits.mockResolvedValue({ data: quota })
    sdk.getAdminProjectLimits.mockResolvedValueOnce({ data: baseLimits }).mockResolvedValue({ data: { ...baseLimits, revision: 5, memory: '6Gi' } })
    sdk.putAdminProjectLimits.mockResolvedValue({ error: problem(409, 'conflict', 'If-Match revision is stale') })
    const view = await showQuota()
    await view.get('[data-testid="course-limits-edit"]').trigger('click')
    await flushPromises()
    await view.get('[data-testid="limits-memory"]').setValue('9Gi')
    await view.get('[data-testid="limits-save"]').trigger('click')
    await flushPromises()
    expect(document.querySelector('.confirm-dialog__description')?.textContent).toContain('4Gi → 9Gi')
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(view.get<HTMLInputElement>('[data-testid="limits-memory"]').element.value).toBe('9Gi')
    expect(view.get('[role="alert"]').text()).toContain('不会自动重试')
    expect(view.find('[data-testid="limits-save"]').exists()).toBe(false)
    await view.get('[data-testid="limits-reload"]').trigger('click')
    await flushPromises()
    expect(view.get<HTMLInputElement>('[data-testid="limits-memory"]').element.value).toBe('6Gi')
    expect(view.get('[data-testid="limits-source"]').text()).toContain('版本 5')
    expect(sdk.putAdminProjectLimits).toHaveBeenCalledTimes(1)
    view.unmount()
  })

  it('approves the original revision without recreating or rounding a teacher’s requested window', async () => {
    meState.value.data.roles = ['platform_admin']
    const wrapper = await mountDetail()
    const request = { courseId: COURSE, templateVersionId: 'tpl', count: 5, weekdayMask: 20, nodeGroup: 'gpu', startTime: '13:00', endTime: '14:30', timezone: 'UTC' }
    const pending = { ...request, id: 'pending', status: 'pending', revision: 9, startTime: '13:00:12', endTime: '14:30:05' }
    sdk.listPools.mockResolvedValue(page([]))
    sdk.listTemplates.mockResolvedValue(page([]))
    sdk.listReservations.mockResolvedValue(page([pending]))
    sdk.approveReservation.mockResolvedValue({ data: { ...pending, status: 'approved', revision: 10 } })
    await wrapper.get('[data-testid="course-tab-capacity"]').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="approve-pending"]').trigger('click')
    await flushPromises()
    expect(sdk.approveReservation).not.toHaveBeenCalled()
    expect(document.querySelector('.confirm-dialog__description')?.textContent).toContain('13:00:12')
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.approveReservation).toHaveBeenCalledWith({
      path: { reservationId: pending.id },
      headers: { 'If-Match': '"9"', 'Idempotency-Key': expect.any(String) },
    })
    expect(sdk.createReservation).not.toHaveBeenCalled()
    expect(wrapper.find('[data-testid="approve-pending"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="cancel-pending"]').exists()).toBe(true)
    expect(wrapper.text()).toContain('已批准')
    wrapper.unmount()
  })

  const weekly = {
    courseId: COURSE, templateVersionId: 'tpl', count: 5, weekdayMask: 5, nodeGroup: 'gpu',
    startTime: '13:00:00', endTime: '14:30:00', timezone: 'UTC', id: 'request', status: 'pending', revision: 7,
  }
  async function capacity(rows: typeof weekly[]) {
    sdk.listPools.mockResolvedValue(page([]))
    sdk.listTemplates.mockResolvedValue(page([{ id: 'tpl', name: '操作系统', version: 'v2', visibility: 'platform' }]))
    sdk.listReservations.mockResolvedValue(page(rows))
    const wrapper = await mountDetail()
    await wrapper.get('[data-testid="course-tab-capacity"]').trigger('click')
    await flushPromises()
    return wrapper
  }

  it('allows a teacher to withdraw only pending course reservations and keeps the cancellation history', async () => {
    const wrapper = await capacity([weekly, { ...weekly, id: 'confirmed', status: 'approved' }, { ...weekly, courseId: 'other', id: 'other' }])
    sdk.cancelReservation.mockResolvedValue({ data: { ...weekly, status: 'cancelled', revision: 8 } })
    expect(wrapper.find('[data-testid="approve-request"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="withdraw-other"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="cancel-confirmed"]').exists()).toBe(false)
    await wrapper.get('[data-testid="withdraw-request"]').trigger('click')
    await flushPromises()
    expect(document.querySelector('.confirm-dialog__description')?.textContent).toContain('周一、周三')
    expect(document.activeElement?.textContent).toBe('返回，不修改')
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .text-button')!.click()
    await flushPromises()
    expect(sdk.cancelReservation).not.toHaveBeenCalled()
    await wrapper.get('[data-testid="withdraw-request"]').trigger('click')
    await flushPromises()
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.cancelReservation).toHaveBeenCalledWith({
      path: { reservationId: weekly.id }, headers: { 'If-Match': '"7"', 'Idempotency-Key': expect.any(String) },
    })
    expect(wrapper.find('[data-testid="withdraw-request"]').exists()).toBe(false)
    expect(wrapper.get('table').text()).toContain('已取消')
    wrapper.unmount()
  })

  it('refreshes a stale approval without re-registering a withdrawn reservation', async () => {
    meState.value.data.roles = ['platform_admin']
    const wrapper = await capacity([weekly])
    sdk.approveReservation.mockResolvedValue({ error: problem(409, 'conflict', '版本已变更') })
    sdk.listReservations.mockResolvedValue(page([{ ...weekly, status: 'cancelled', revision: 8 }]))
    await wrapper.get('[data-testid="approve-request"]').trigger('click')
    await flushPromises()
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(sdk.approveReservation).toHaveBeenCalledTimes(1)
    expect(sdk.createReservation).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('预留已刷新')
    expect(wrapper.get('table').text()).toContain('已取消')
    expect(wrapper.find('[data-testid="approve-request"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('removes capacity actions when the course role is denied during withdrawal', async () => {
    const wrapper = await capacity([weekly])
    sdk.cancelReservation.mockResolvedValue({ error: problem(403, 'forbidden', '权限变化') })
    sdk.experimentListMembers.mockResolvedValue(page([{ ...member, role: 'student' }]))
    await wrapper.get('[data-testid="withdraw-request"]').trigger('click')
    await flushPromises()
    document.querySelector<HTMLButtonElement>('.confirm-dialog__actions .filled-button')!.click()
    await flushPromises()
    expect(wrapper.find('[data-testid="course-tab-capacity"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('已重新读取课程权限')
    expect(sdk.cancelReservation).toHaveBeenCalledTimes(1)
    wrapper.unmount()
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
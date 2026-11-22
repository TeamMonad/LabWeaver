import { defineComponent, effectScope, ref } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { useDirectoryUsers, useProjectMemberships, useProjects } from '@/composables/useProjects'
import { resetProjectCatalog } from './projectCatalog'

const listProjectMemberships = vi.hoisted(() => vi.fn())
const searchDirectoryUsers = vi.hoisted(() => vi.fn())
const listProjects = vi.hoisted(() => vi.fn())
const createProject = vi.hoisted(() => vi.fn())
const deleteProject = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, listPlatformMembers: listProjectMemberships, searchDirectoryUsers, listPlatformProjects: listProjects, createPlatformProject: createProject, deletePlatformProject: deleteProject }
})

function result(items: unknown[], nextCursor: string | null = null) {
  return { data: { items, nextCursor }, error: undefined as never }
}

function membership(subjectId: string) {
  return { id: `member-${subjectId}`, issuer: 'https://issuer.example.test/realms/lw-dev', subjectId, projectId: 'project-1', role: 'viewer', createdAt: '' } as never
}

afterEach(() => {
  listProjectMemberships.mockReset()
  searchDirectoryUsers.mockReset()
  listProjects.mockReset()
  createProject.mockReset()
  deleteProject.mockReset()
})

describe('useProjects shared catalog', () => {
  const Consumer = defineComponent({
    setup() {
      useProjects()
      return () => null
    },
  })
  const project = { id: 'project-1', name: '项目', billingProjectId: 'project-1', revision: 1, createdAt: '', updatedAt: '' }

  it('reads an unread catalog once and does not reload it when more consumers mount', async () => {
    resetProjectCatalog()
    listProjects.mockResolvedValue(result([project]))
    const first = mount(Consumer)
    // A second consumer mounting while the first read is in flight joins it.
    const second = mount(Consumer)
    await flushPromises()
    expect(listProjects).toHaveBeenCalledTimes(1)
    expect(useProjects().projects).toEqual({ kind: 'success', data: [project] })

    // A consumer mounting on a loaded catalog keeps it loaded instead of returning it to `loading`.
    const third = mount(Consumer)
    expect(useProjects().projects.kind).toBe('success')
    await flushPromises()
    expect(listProjects).toHaveBeenCalledTimes(1)

    // An explicit refresh still reads the list again.
    await useProjects().load()
    expect(listProjects).toHaveBeenCalledTimes(2)
    for (const wrapper of [first, second, third]) wrapper.unmount()
  })

  it('reads the catalog again when a consumer mounts after a failed read', async () => {
    resetProjectCatalog()
    listProjects.mockResolvedValueOnce({ data: undefined, error: { status: 503, diagnosticCode: 'LW_HTTP_SERVICE_UNAVAILABLE', detail: '项目服务暂时不可用', retryable: true } })
    const first = mount(Consumer)
    await flushPromises()
    expect(useProjects().projects.kind).toBe('error')

    listProjects.mockResolvedValueOnce(result([project]))
    const second = mount(Consumer)
    await flushPromises()
    expect(listProjects).toHaveBeenCalledTimes(2)
    expect(useProjects().projects).toEqual({ kind: 'success', data: [project] })
    first.unmount()
    second.unmount()
  })

  it('rejects a project name longer than 120 characters before calling the API', async () => {
    const projects = useProjects()
    expect(await projects.create('名'.repeat(121))).toBeNull()
    expect(createProject).not.toHaveBeenCalled()
    expect(projects.outcome).toMatchObject({ kind: 'error', diagnostic: { code: 'PROJECT_NAME_TOO_LONG', message: '项目名称最多 120 个字符。' } })
    projects.outcome = null
  })

  it('explains a refused delete by the projectReference violations instead of a concurrent update', async () => {
    const reference = { service: 'resource', kind: 'artifact', objectId: '0198f3a4-0000-7000-8000-0000000000a9' }
    deleteProject.mockResolvedValueOnce({
      data: undefined,
      error: {
        status: 409,
        retryable: false,
        diagnosticCode: 'conflict',
        detail: 'Project still has references',
        violations: [
          { field: 'projectReference', code: 'conflict', message: `resource artifact ${reference.objectId}` },
          { field: 'name', code: 'conflict', message: 'not a reference' },
        ],
      },
    })
    const projects = useProjects()

    expect(await projects.remove(project as never)).toBe(false)
    expect(projects.outcome).toMatchObject({
      kind: 'error',
      references: [reference],
      diagnostic: { nextStep: '项目中仍有资源或数据，请先删除下列对象。' },
    })
    projects.outcome = null
  })
})

describe('useProjectMemberships', () => {
  it('loads members when the composable is mounted', async () => {
    listProjectMemberships.mockResolvedValueOnce(result([membership('student-1')]))
    const projectId = ref<string | null>('project-1')
    const scope = effectScope()
    let state!: ReturnType<typeof useProjectMemberships>
    scope.run(() => { state = useProjectMemberships(projectId) })

    await vi.waitFor(() => expect(state.memberships).toEqual({
      kind: 'success',
      data: [membership('student-1')],
    }))
    expect(listProjectMemberships).toHaveBeenCalledWith({ path: { id: 'project-1' }, query: { limit: 50 } })
    expect(state.hasMore).toBe(false)
    scope.stop()
  })

  it('clears the previous members and outcome while switching projects', async () => {
    let resolveFirst!: (value: unknown) => void
    let resolveSecond!: (value: unknown) => void
    const first = new Promise((resolve) => { resolveFirst = resolve })
    const second = new Promise((resolve) => { resolveSecond = resolve })
    listProjectMemberships
      .mockImplementationOnce(() => first)
      .mockImplementationOnce(() => second)

    const projectId = ref<string | null>('project-1')
    const scope = effectScope()
    let state!: ReturnType<typeof useProjectMemberships>
    scope.run(() => { state = useProjectMemberships(projectId) })
    await vi.waitFor(() => expect(listProjectMemberships).toHaveBeenCalledTimes(1))
    resolveFirst(result([membership('student-1')]))
    await vi.waitFor(() => expect(state.memberships.kind).toBe('success'))

    state.outcome = { kind: 'success', diagnostic: { code: 'TEST', message: '已更新', retryable: false } }
    projectId.value = 'project-2'
    await vi.waitFor(() => expect(listProjectMemberships).toHaveBeenCalledTimes(2))
    expect(state.memberships).toEqual({ kind: 'loading', message: '加载项目成员…' })
    expect(state.outcome).toBeNull()

    resolveSecond(result([membership('student-2')]))
    await vi.waitFor(() => expect(state.memberships).toEqual({
      kind: 'success',
      data: [membership('student-2')],
    }))
    scope.stop()
  })

  it('does not let a late response from the previous project overwrite members', async () => {
    let resolveFirst!: (value: unknown) => void
    let resolveSecond!: (value: unknown) => void
    const first = new Promise((resolve) => { resolveFirst = resolve })
    const second = new Promise((resolve) => { resolveSecond = resolve })
    listProjectMemberships
      .mockImplementationOnce(() => first)
      .mockImplementationOnce(() => second)

    const projectId = ref<string | null>('project-1')
    const scope = effectScope()
    let state!: ReturnType<typeof useProjectMemberships>
    scope.run(() => { state = useProjectMemberships(projectId) })
    await vi.waitFor(() => expect(listProjectMemberships).toHaveBeenCalledTimes(1))

    projectId.value = 'project-2'
    await vi.waitFor(() => expect(listProjectMemberships).toHaveBeenCalledTimes(2))
    resolveSecond(result([membership('student-2')]))
    await vi.waitFor(() => expect(state.memberships).toEqual({
      kind: 'success',
      data: [membership('student-2')],
    }))

    resolveFirst(result([membership('student-1')]))
    await Promise.resolve()
    expect(state.memberships).toEqual({
      kind: 'success',
      data: [membership('student-2')],
    })
    scope.stop()
  })

  it('appends the next cursor page and stops at the last page', async () => {
    listProjectMemberships
      .mockResolvedValueOnce(result([membership('student-1')], 'cursor-2'))
      .mockResolvedValueOnce(result([membership('student-2')]))
    const projectId = ref<string | null>('project-1')
    const scope = effectScope()
    let state!: ReturnType<typeof useProjectMemberships>
    scope.run(() => { state = useProjectMemberships(projectId) })
    await vi.waitFor(() => expect(state.hasMore).toBe(true))

    await state.loadMore()
    expect(listProjectMemberships).toHaveBeenLastCalledWith({ path: { id: 'project-1' }, query: { limit: 50, cursor: 'cursor-2' } })
    expect(state.memberships).toEqual({ kind: 'success', data: [membership('student-1'), membership('student-2')] })
    expect(state.hasMore).toBe(false)

    await state.loadMore()
    expect(listProjectMemberships).toHaveBeenCalledTimes(2)
    scope.stop()
  })

  it.each([false, 0, undefined, ''])('rejects invalid member page continuation %j instead of presenting a complete list', async (nextCursor) => {
    listProjectMemberships.mockResolvedValueOnce({ data: { items: [membership('student-partial')], nextCursor } })
    const scope = effectScope()
    const state = scope.run(() => useProjectMemberships(ref('project-1')))
    if (!state) throw new Error('项目成员查询未进入测试作用域')

    await vi.waitFor(() => expect(state.memberships).toMatchObject({ kind: 'error', diagnostic: { code: 'PROJECT_MEMBERS_LIST_FAILED' } }))
    expect(state.memberships).not.toHaveProperty('data')
    expect(state.hasMore).toBe(false)
    scope.stop()
  })

  it('keeps the valid member prefix on a repeated cursor and retries the rejected page', async () => {
    listProjectMemberships
      .mockResolvedValueOnce(result([membership('student-1')], 'cursor-2'))
      .mockResolvedValueOnce(result([membership('student-invalid')], 'cursor-2'))
      .mockResolvedValueOnce(result([membership('student-2')]))
    const scope = effectScope()
    const state = scope.run(() => useProjectMemberships(ref('project-1')))
    if (!state) throw new Error('项目成员查询未进入测试作用域')
    await vi.waitFor(() => expect(state.hasMore).toBe(true))

    await state.loadMore()
    expect(state.memberships).toEqual({ kind: 'success', data: [membership('student-1')] })
    expect(state.loadMoreError).toMatchObject({ code: 'PROJECT_MEMBERS_LIST_MORE_FAILED' })
    expect(state.hasMore).toBe(true)
    await state.loadMore()
    expect(state.memberships).toEqual({ kind: 'success', data: [membership('student-1'), membership('student-2')] })
    expect(state.loadMoreError).toBeNull()
    expect(state.hasMore).toBe(false)
    scope.stop()
  })

  it('keeps loaded members when a later page fails and drops a page that arrives after a project switch', async () => {
    let resolveLate!: (value: unknown) => void
    listProjectMemberships
      .mockResolvedValueOnce(result([membership('student-1')], 'cursor-2'))
      .mockResolvedValueOnce({ data: undefined, error: { diagnosticCode: 'LW_HTTP_SERVICE_UNAVAILABLE', detail: '成员服务暂时不可用', retryable: true } })
      .mockImplementationOnce(() => new Promise((resolve) => { resolveLate = resolve }))
      .mockResolvedValueOnce(result([membership('student-9')]))
    const projectId = ref<string | null>('project-1')
    const scope = effectScope()
    let state!: ReturnType<typeof useProjectMemberships>
    scope.run(() => { state = useProjectMemberships(projectId) })
    await vi.waitFor(() => expect(state.hasMore).toBe(true))

    await state.loadMore()
    expect(state.loadMoreError).toMatchObject({ code: 'LW_HTTP_SERVICE_UNAVAILABLE', message: '成员服务暂时不可用' })
    expect(state.memberships).toEqual({ kind: 'success', data: [membership('student-1')] })
    expect(state.hasMore).toBe(true)

    const late = state.loadMore()
    projectId.value = 'project-2'
    await vi.waitFor(() => expect(state.memberships).toEqual({ kind: 'success', data: [membership('student-9')] }))
    resolveLate(result([membership('student-2')]))
    await late
    expect(state.memberships).toEqual({ kind: 'success', data: [membership('student-9')] })
    expect(state.loadMoreError).toBeNull()
    scope.stop()
  })
})

describe('useDirectoryUsers', () => {
  const user = { issuer: 'https://id.example.test/realms/lw-dev', subjectId: 'sub-1', username: 'student-1', displayName: '学生一' }

  it('searches the directory with the entered query', async () => {
    searchDirectoryUsers.mockResolvedValueOnce({ data: [user], error: undefined })
    const scope = effectScope()
    let state!: ReturnType<typeof useDirectoryUsers>
    scope.run(() => { state = useDirectoryUsers() })

    await state.load(' student ')
    expect(searchDirectoryUsers).toHaveBeenCalledWith({ query: { query: 'student' } })
    expect(state.users).toEqual({ kind: 'success', data: [user] })
    scope.stop()
  })

  it('reports no match as empty and keeps the diagnostic of a refused search', async () => {
    searchDirectoryUsers
      .mockResolvedValueOnce({ data: [], error: undefined })
      .mockResolvedValueOnce({ data: undefined as never, error: { status: 403, diagnosticCode: 'LW_FORBIDDEN', detail: 'owners only', retryable: false } as never })
    const scope = effectScope()
    let state!: ReturnType<typeof useDirectoryUsers>
    scope.run(() => { state = useDirectoryUsers() })

    await state.load('nobody')
    expect(state.users).toEqual({ kind: 'empty' })
    await state.load('student')
    expect(state.users).toMatchObject({ kind: 'error', diagnostic: { code: 'LW_FORBIDDEN', status: 403 } })
    scope.stop()
  })

  it('ignores a late result after a new query or clear', async () => {
    let resolveFirst!: (value: unknown) => void
    let resolveSecond!: (value: unknown) => void
    searchDirectoryUsers
      .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve }))
      .mockImplementationOnce(() => new Promise((resolve) => { resolveSecond = resolve }))

    const scope = effectScope()
    let state!: ReturnType<typeof useDirectoryUsers>
    scope.run(() => { state = useDirectoryUsers() })
    const first = state.load('old')
    const second = state.load('new')
    resolveSecond({ data: [user], error: undefined })
    await second
    expect(state.users).toEqual({ kind: 'success', data: [user] })

    state.clear()
    resolveFirst({ data: [{ ...user, subjectId: 'old' }], error: undefined })
    await first
    expect(state.users).toEqual({ kind: 'idle' })
    scope.stop()
  })

  it('does not query for a too short or overlong search', async () => {
    const scope = effectScope()
    let state!: ReturnType<typeof useDirectoryUsers>
    scope.run(() => { state = useDirectoryUsers() })

    await state.load('x')
    expect(searchDirectoryUsers).not.toHaveBeenCalled()
    await state.load('x'.repeat(201))
    expect(searchDirectoryUsers).not.toHaveBeenCalled()
    expect(state.users).toMatchObject({ kind: 'error', diagnostic: { code: 'DIRECTORY_QUERY_TOO_LONG' } })
    scope.stop()
  })
})

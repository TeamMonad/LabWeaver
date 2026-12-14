import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { computed } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { createMemoryHistory, createRouter, RouterView } from 'vue-router'
import type * as Sdk from '@labweaver/client-sdk'
import AssignmentWorkspaceView from '@/views/experiment/AssignmentWorkspaceView.vue'
import ExperimentDetailView from '@/views/experiment/ExperimentDetailView.vue'

const sdk = vi.hoisted(() => ({
  experimentGet: vi.fn(), experimentGetCourse: vi.fn(), experimentListMembers: vi.fn(), experimentListReleases: vi.fn(),
  experimentGetAssignment: vi.fn(), getWorkspace: vi.fn(), getResource: vi.fn(), getResourceFiles: vi.fn(), putResourceFile: vi.fn(),
  experimentSubmit: vi.fn(), experimentListSubmissions: vi.fn(), experimentListEvaluations: vi.fn(), experimentGradebook: vi.fn(),
}))
vi.mock('@labweaver/client-sdk', async original => ({ ...await original<typeof Sdk>(), ...sdk }))
vi.mock('@/composables/useAccount', () => ({
  useMe: () => ({ me: computed(() => ({ kind: 'success', data: { issuer: 'issuer', subject: 'student', roles: [] } })), load: async () => undefined }),
}))
const assignment = { id: 'assignment', releaseId: 'release', status: 'ready', projectId: 'student-project', workspaceId: 'student-workspace', preview: false }
const release = { id: 'release', experimentId: 'experiment', version: 1, snapshot: { title: '加法', instructions: '计算和', grader: { inputPaths: ['main.cpp'] } } }
const workspace = {
  id: 'student-workspace', status: 'ready', projectId: 'student-project', name: '我的工作区',
  resources: ['storage', 'first', 'second'].map(resourceId => ({ resourceId, logicalName: `member-${resourceId}` })),
}
const submission = { id: 'received', assignmentId: 'assignment', status: 'frozen', late: false, manifest: [], createdAt: '2026-01-01T01:02:00Z' }
const evaluation = { id: 'evaluation', submissionId: submission.id, result: null }
const path = '/experiments/experiments/experiment/assignments/assignment'
function page(items: unknown[]) { return { data: { items, nextCursor: null } } }
async function open() {
  const router = createRouter({ history: createMemoryHistory(), routes: [
    { path: '/experiments/experiments/:experimentId/assignments/:assignmentId', component: AssignmentWorkspaceView },
    { path: '/experiments/experiments/:experimentId', component: ExperimentDetailView },
    { path: '/experiments/experiments', component: () => import('@/views/experiment/ExperimentListView.vue') },
    { path: '/workspaces/:workspaceId', component: () => import('@/views/workspace/WorkspaceDetailView.vue') },
  ] })
  await router.push(`${path}?resourceId=foreign&projectId=foreign`)
  const wrapper = mount(RouterView, { global: { plugins: [router] }, attachTo: document.body })
  await flushPromises()
  return { wrapper, router }
}

beforeEach(() => {
  sdk.experimentGet.mockResolvedValue({ data: { id: 'experiment', courseId: 'course', title: '实验' } })
  sdk.experimentGetCourse.mockResolvedValue({ data: { id: 'course', name: '课程', archivedAt: null } })
  sdk.experimentListMembers.mockResolvedValue(page([{ issuer: 'issuer', subjectId: 'student', role: 'student' }]))
  sdk.experimentListReleases.mockResolvedValue(page([release]))
  sdk.experimentGetAssignment.mockResolvedValue({ data: assignment })
  sdk.getWorkspace.mockResolvedValue({ data: workspace })
  sdk.getResource.mockImplementation(async ({ path: { id } }) => ({ data: {
    resourceId: id, status: 'ready', kind: id === 'storage' ? 'volume' : 'container', projectId: assignment.projectId,
    owner: { ownerId: workspace.id, ownerService: 'workspace' },
  } }))
  sdk.getResourceFiles.mockResolvedValue({ data: { text: 'int main() {}', sha256: 'current-hash' } })
})
afterEach(() => {
  vi.useRealTimers()
  vi.resetAllMocks()
  document.body.innerHTML = ''
})

describe('作业工作区', () => {
  it('opens only the authorized workspace, writes the selected container and follows freezing and grading to the hidden terminal result', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    sdk.experimentGetAssignment.mockResolvedValueOnce({ data: { ...assignment, status: 'creating', workspaceId: null } })
    sdk.putResourceFile.mockResolvedValue({ data: { path: 'main.cpp', sha256: 'saved-hash', size: 13 } })
    sdk.experimentSubmit.mockResolvedValue({ data: { objectId: submission.id } })
    sdk.experimentListSubmissions.mockResolvedValueOnce(page([{ ...submission, status: 'freezing' }])).mockResolvedValue(page([submission]))
    sdk.experimentListEvaluations.mockResolvedValueOnce(page([{ ...evaluation, status: 'running' }])).mockResolvedValue(page([{ ...evaluation, status: 'valid' }]))
    sdk.experimentGradebook.mockResolvedValue(page([{ assignmentId: assignment.id, released: false, score: null, manual: null }]))
    const { wrapper, router } = await open()
    expect(wrapper.text()).toContain('正在创建工作区')
    expect(sdk.getWorkspace).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(2500)
    await flushPromises()
    expect(sdk.getWorkspace).toHaveBeenCalledWith({ path: { id: workspace.id } })
    const selector = wrapper.get('[data-testid="submit-resource"]')
    expect(selector.text()).not.toContain('storage')
    await selector.setValue('second')
    await flushPromises()
    const editor = wrapper.get('[data-testid="file-text"]')
    expect((editor.element as HTMLTextAreaElement).value).toBe('int main() {}')
    await editor.setValue('int main() { return 0; }')
    expect(wrapper.get('[data-testid="submit-confirm"]').attributes('disabled')).toBeDefined()
    await wrapper.get('[data-testid="file-save"]').trigger('click')
    await flushPromises()
    expect(sdk.putResourceFile).toHaveBeenCalledWith({
      path: { id: 'second' }, query: { path: 'main.cpp' }, headers: { 'If-Match': 'current-hash', 'Idempotency-Key': expect.any(String) }, body: expect.any(Blob),
    })
    const reader = new FileReader()
    const { promise: text, resolve } = Promise.withResolvers<string | ArrayBuffer | null>()
    reader.onload = () => resolve(reader.result)
    reader.readAsText(sdk.putResourceFile.mock.calls[0][0].body)
    expect(await text).toBe('int main() { return 0; }')
    await wrapper.get('[data-testid="submit-confirm"]').trigger('click')
    await flushPromises()
    expect(sdk.experimentSubmit).toHaveBeenCalledWith(expect.objectContaining({ body: { assignmentId: assignment.id, resourceId: 'second', paths: ['main.cpp'] } }))
    expect(router.currentRoute.value.query.submission).toBe(submission.id)
    expect(wrapper.text()).toContain('正在冻结文件')
    await vi.advanceTimersByTimeAsync(2500)
    expect(wrapper.text()).toContain('评测中')
    await vi.advanceTimersByTimeAsync(3500)
    await flushPromises()
    expect(wrapper.text()).toContain('结果暂不可见')
    expect(wrapper.text()).not.toContain('0 /')
    await vi.advanceTimersByTimeAsync(15000)
    expect(sdk.experimentListEvaluations).toHaveBeenCalledTimes(2)
    expect(sdk.experimentGradebook).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })

  it('distinguishes a queued course assignment from failure and resumes without a second creation', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    sdk.experimentGetAssignment.mockResolvedValueOnce({ data: { ...assignment, status: 'creating', diagnosticCode: 'course_pool_full', workspaceId: null } })
    const { wrapper } = await open()
    expect(wrapper.text()).toContain('课程并发已满，正在排队')
    expect(sdk.getWorkspace).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(2500)
    await flushPromises()
    expect(wrapper.find('[data-testid="file-text"]').exists()).toBe(true)
    expect(wrapper.text()).not.toContain('正在排队')
    wrapper.unmount()
  })

  it.each([
    ['workspace_deleted', '工作区已删除'],
    ['workspace_deleting', '工作区正在删除'],
    ['workspace_updating', '工作区准备中'],
    ['workspace_failed', '工作区操作失败'],
    ['workspace_unavailable', '工作区暂不可用'],
  ])('does not follow an old workspace id from an assignment marked %s', async (status, label) => {
    sdk.experimentGetAssignment.mockResolvedValue({ data: { ...assignment, status } })
    const { wrapper } = await open()
    expect(wrapper.get('[data-testid="assignment-workspace-state"]').text()).toContain(label)
    expect(wrapper.find('[data-testid="assignment-stopped"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="submit-confirm"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('请在工作区详情启动')
    expect(sdk.getWorkspace).not.toHaveBeenCalled()
    expect(sdk.getResource).not.toHaveBeenCalled()
    if (status === 'workspace_deleted') {
      expect(wrapper.text()).toContain('已发布的成绩仍保留')
      expect(wrapper.find('a[href$="?tab=gradebook"]').exists()).toBe(true)
    }
    wrapper.unmount()
  })

  it.each(['deleted', 'deleting', 'updating', 'failed'])('does not load still-listed resources when the workspace changed to %s between reads', async status => {
    sdk.getWorkspace.mockResolvedValue({ data: { ...workspace, status } })
    const { wrapper } = await open()
    expect(wrapper.find('[data-testid="file-text"]').exists()).toBe(false)
    expect(wrapper.find('a[href^="/workspaces/"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('请在工作区详情启动')
    expect(sdk.getResource).not.toHaveBeenCalled()
    expect(sdk.getResourceFiles).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('uses only the authorized assignment identity for an explicitly stopped workspace', async () => {
    sdk.experimentGetAssignment.mockResolvedValue({ data: { ...assignment, status: 'workspace_stopped' } })
    const { wrapper } = await open()
    expect(wrapper.get('[data-testid="assignment-stopped"]').attributes('href')).toBe('/workspaces/student-workspace?projectId=student-project')
    expect(sdk.getResource).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('distinguishes automatically stopped containers from a ready workspace without a container', async () => {
    sdk.getResource.mockImplementation(async ({ path: { id } }) => ({ data: {
      resourceId: id, kind: 'container', status: 'stopped', projectId: assignment.projectId,
      owner: { ownerId: workspace.id, ownerService: 'workspace' },
    } }))
    const { wrapper } = await open()
    expect(wrapper.text()).toContain('作业容器已停止')
    expect(wrapper.find('[data-testid="file-text"]').exists()).toBe(false)
    sdk.getWorkspace.mockResolvedValue({ data: { ...workspace, resources: [] } })
    await wrapper.findAll('button').find(button => button.text() === '刷新资源')!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('联系教师核对模板和资源状态')
    expect(wrapper.text()).not.toContain('启动对应容器')
    wrapper.unmount()
  })

  it('rejects traversal and duplicate paths and preserves the draft on a write conflict', async () => {
    const { wrapper } = await open()
    for (const paths of ['main.cpp\n/etc/file', 'main.cpp\n../file', 'main.cpp\nmain.cpp', 'file.c']) {
      await wrapper.get('[data-testid="submit-paths"]').setValue(paths)
      await wrapper.get('[data-testid="submit-confirm"]').trigger('click')
      expect(wrapper.text()).toContain('评分器需要的全部文件')
    }
    expect(sdk.experimentSubmit).not.toHaveBeenCalled()
    sdk.putResourceFile.mockResolvedValue({ error: { status: 409, diagnosticCode: 'conflict', detail: 'File changed' } })
    await wrapper.get('[data-testid="file-text"]').setValue('keep draft')
    await wrapper.get('[data-testid="file-save"]').trigger('click')
    await flushPromises()
    expect((wrapper.get('[data-testid="file-text"]').element as HTMLTextAreaElement).value).toBe('keep draft')
    expect(wrapper.text()).toContain('文件可能已变化')
    wrapper.unmount()
  })

  it('does not open resources for an assignment belonging to a different experiment', async () => {
    sdk.experimentListReleases.mockResolvedValue(page([{ ...release, experimentId: 'other' }]))
    const { wrapper } = await open()
    expect(wrapper.text()).toContain('作业不属于此实验')
    expect(sdk.getWorkspace).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('offers a new file on a missing path, never on a permission failure', async () => {
    sdk.getResourceFiles.mockResolvedValueOnce({ error: { diagnosticCode: 'not_found', status: 404 } }).mockResolvedValue({ error: { diagnosticCode: 'forbidden', status: 403 } })
    const { wrapper } = await open()
    expect(wrapper.text()).toContain('保存时将新建')
    expect(wrapper.find('[data-testid="file-text"]').exists()).toBe(true)
    await wrapper.get('[data-testid="submit-resource"]').setValue('second')
    await flushPromises()
    expect(wrapper.find('[data-testid="file-text"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('没有这项操作的权限')
    wrapper.unmount()
  })
})

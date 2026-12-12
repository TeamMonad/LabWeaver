import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { Resource } from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import TaskListView from '@/views/resources/TaskListView.vue'
import TaskDetailView from '@/views/resources/TaskDetailView.vue'
import { ARTIFACT_DELETE_DESCRIPTION } from '@/utils/artifacts'
import { taskOutcomeLabel, taskQueueReasonLabel } from '@/utils/queues'
import { DELETE_RETRY_NEXT_STEP } from '@/utils/resourceDelete'
import { TASK_DELETE_DESCRIPTION, emptyTaskForm, inputRow, relativeWorkspacePath, taskDeletable, taskProblemField, taskStateLabel, validateTaskForm, type TaskForm } from '@/utils/tasks'

const sdk = vi.hoisted(() => ({
  listResources: vi.fn(),
  createResource: vi.fn(),
  getResource: vi.fn(),
  stopResource: vi.fn(),
  deleteResource: vi.fn(),
  getResourceOperation: vi.fn(),
  getResourceLogs: vi.fn(),
  listResourceArtifacts: vi.fn(),
  downloadArtifact: vi.fn(),
  deleteArtifact: vi.fn(),
  listImages: vi.fn(),
  listNodeGroups: vi.fn(),
  listEgressPolicySummaries: vi.fn(),
  listClusters: vi.fn(),
}))
const projectState = vi.hoisted(() => ({ role: 'editor' as string }))
const routeState = vi.hoisted(() => ({ params: { resourceId: '' } as Record<string, string>, query: {} as Record<string, string> }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, useRouter: () => ({ push: vi.fn() }), useRoute: () => routeState, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({
    selectedProjectId: PROJECT,
    selectedProject: { id: PROJECT, effectiveRole: projectState.role },
    projects: { kind: 'success', data: [{ id: PROJECT, name: '机器学习课题组' }] },
  }),
}))

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const CLUSTER = '0198f3a4-0000-7000-8000-0000000000c9'
const IMAGE = '0198f3a4-0000-7000-8000-0000000000e9'
const TASK_ID = '0198f3a4-0000-7000-8000-0000000000f1'
const ARTIFACT = '0198f3a4-0000-7000-8000-0000000000a7'
const OP = '0198f3a4-0000-7000-8000-0000000000aa'

const task: Resource = {
  resourceId: TASK_ID,
  projectId: PROJECT,
  clusterId: CLUSTER,
  billingProjectId: PROJECT,
  kind: 'task',
  status: 'creating',
  revision: 1,
  createdAt: '2026-11-14T08:00:00.000Z',
  owner: { projectId: PROJECT, ownerService: 'project', ownerId: PROJECT },
  conditions: [],
  references: [],
  spec: { class: 'batch', imageId: IMAGE, argv: ['python3', 'main.py'], cpu: '1', memory: '2Gi', timeoutSeconds: 600, egressPolicy: 'offline', outputPaths: ['result.txt'] },
  observation: { phase: 'queued', reason: 'Pending', message: 'couldn\'t assign flavors to pod set main: insufficient quota for cpu in flavor default, request > maximum capacity (2 > 1)' },
}

const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-t', retryable: false, diagnosticCode, detail, violations: [] })

function mockOptions() {
  sdk.listImages.mockResolvedValue({ data: { items: [{ imageId: IMAGE, name: 'ubuntu-24.04', kind: 'container', status: 'ready', source: { builtin: { name: 'ubuntu-24.04' } }, references: 0, revision: 1, createdAt: '2026-11-13T00:00:00.000Z' }] }, error: undefined })
  sdk.listNodeGroups.mockResolvedValue({ data: { items: [{ name: 'general', nodes: ['dase-97'], gpu: [] }] }, error: undefined })
  sdk.listEgressPolicySummaries.mockResolvedValue({ data: { items: [{ name: 'offline', mode: 'none', description: '' }] }, error: undefined })
  sdk.listClusters.mockResolvedValue({ data: { items: [{ id: CLUSTER, name: 'primary' }], nextCursor: null }, error: undefined })
  sdk.listResources.mockResolvedValue({ data: { items: [task], nextCursor: null }, error: undefined })
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  projectState.role = 'editor'
  routeState.params = { resourceId: '' }
  document.body.innerHTML = ''
})

describe('task helpers', () => {
  const valid: TaskForm = { ...emptyTaskForm(), imageId: IMAGE, argv: 'python3\nmain.py', egressPolicy: 'offline', outputPaths: 'result.txt' }

  it('applies the server shape rules', () => {
    expect(relativeWorkspacePath('data/input.csv')).toBe(true)
    expect(relativeWorkspacePath('/etc/passwd')).toBe(false)
    expect(relativeWorkspacePath('a/../b')).toBe(false)
    const input = inputRow('not-a-uuid', 'in.csv')
    const result = validateTaskForm({ ...valid, argv: '', cpu: '0.5', timeoutSeconds: '90000', outputPaths: '/abs', inputs: [input] })
    const errors = 'errors' in result ? result.errors : {}
    expect(Object.keys(errors).sort()).toEqual(['argv', 'cpu', 'inputs', 'outputPaths', 'timeoutSeconds'])
    expect(errors.inputs?.[input.key]).toContain('UUID')
    // The Resource service takes integer cores or millicores only; 0.5 core is written 500m.
    expect(errors.cpu).toBeTruthy()
    expect('spec' in validateTaskForm({ ...valid, cpu: '500m' })).toBe(true)
  })

  it('reads Kueue and Job reasons in Chinese without the raw text', () => {
    const queued = taskQueueReasonLabel(task.observation?.reason, task.observation?.message)
    expect(queued).toContain('CPU')
    expect(queued).not.toMatch(/Pending|flavor/)
    expect(taskQueueReasonLabel('SomethingNew', null)).not.toContain('SomethingNew')
    expect(taskQueueReasonLabel('ExceedsMaxQuota', 'couldn\'t assign flavors to pod set main: insufficient quota for memory in flavor default')).toBe('超出队列配额，无法准入：内存不足')
    expect(taskQueueReasonLabel('WaitingForQuota', null)).toBe('等待队列配额')
    expect(taskOutcomeLabel('failed', 'OOMKilled', 'task exit 137')).not.toBe(taskOutcomeLabel('failed', 'DeadlineExceeded', null))
    expect(taskOutcomeLabel('failed', 'Unknown', null)).toBeTruthy()
    expect(taskOutcomeLabel('succeeded', 'CompletionsReached', null)).toBeNull()
    expect(taskOutcomeLabel('succeeded', null, `Built image ${IMAGE}`)).toContain(IMAGE)
  })

  it('builds batch and build specs without GPU', () => {
    expect(validateTaskForm(valid)).toEqual({
      spec: { class: 'batch', imageId: IMAGE, argv: ['python3', 'main.py'], outputPaths: ['result.txt'], env: {}, cpu: '1', memory: '2Gi', timeoutSeconds: 3600, inputArtifacts: [], nodeGroup: null, egressPolicy: 'offline' },
    })
    const build = { ...valid, taskClass: 'build' as const, imageName: 'my-tool', inputs: [inputRow(ARTIFACT, 'Containerfile')] }
    const result = validateTaskForm(build)
    expect('spec' in result && result.spec).toMatchObject({ class: 'build', imageName: 'my-tool', inputArtifacts: [{ artifactId: ARTIFACT, path: 'Containerfile' }] })
    expect('spec' in result && 'imageId' in result.spec).toBe(false)
    expect(validateTaskForm({ ...build, inputs: [] })).toMatchObject({ errors: { inputsTotal: expect.stringContaining('Containerfile') } })
  })

  it('offers delete only for finished tasks and labels deletion states', () => {
    expect(taskDeletable({ status: 'stopped', observation: { phase: 'succeeded' } })).toBe(true)
    expect(taskDeletable({ status: 'stopped', observation: { phase: 'failed' } })).toBe(true)
    expect(taskDeletable({ status: 'stopped', observation: { phase: 'cancelled' } })).toBe(true)
    expect(taskDeletable({ status: 'failed', observation: null })).toBe(true)
    expect(taskDeletable({ status: 'creating', observation: { phase: 'queued' } })).toBe(false)
    expect(taskDeletable({ status: 'ready', observation: { phase: 'running' } })).toBe(false)
    expect(taskDeletable({ status: 'deleting', observation: { phase: 'succeeded' } })).toBe(false)
    expect(taskDeletable({ status: 'deleted', observation: { phase: 'succeeded' } })).toBe(false)
    expect(taskStateLabel({ status: 'deleted', observation: { phase: 'succeeded' } })).toBe('已删除')
    expect(taskStateLabel({ status: 'deleting', observation: { phase: 'succeeded' } })).toBe('删除中')
    expect(taskStateLabel({ status: 'stopped', observation: { phase: 'succeeded' } })).toBe('已完成')
  })

  it('maps a quota_exceeded violation onto the form field it names', () => {
    const named = (field: string) => [{ field, message: `${field} quota exceeded` }]
    expect(taskProblemField('quota_exceeded', 'x', named('memory'))).toBe('memory')
    expect(taskProblemField('quota_exceeded', 'x', named('cpu'))).toBe('cpu')
    expect(taskProblemField('quota_exceeded', 'x', named('nodeGroup'))).toBe('nodeGroup')
    // No form field for these: the banner shows the server detail.
    expect(taskProblemField('quota_exceeded', 'x', named('ephemeralStorage'))).toBeNull()
    expect(taskProblemField('quota_exceeded', 'x', named('gpu'))).toBeNull()
    expect(taskProblemField('quota_exceeded', 'x')).toBe('cpu')
  })
})

describe('TaskListView', () => {
  it('lists tasks with the queue reason and shows GPU as unavailable', async () => {
    mockOptions()
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.listResources).toHaveBeenCalledWith({ query: { projectId: PROJECT, kind: 'task', limit: 50 } })
    expect(sdk.listImages).toHaveBeenCalledWith({ query: { kind: 'container', projectId: PROJECT } })
    expect(wrapper.text()).toContain('排队中')
    expect(wrapper.text()).toContain(taskQueueReasonLabel(task.observation?.reason, task.observation?.message))
    expect(wrapper.text()).not.toContain('Pending')
    const gpu = wrapper.get('[data-testid="task-gpu"]').element as HTMLInputElement
    expect(gpu.disabled).toBe(true)
    expect(wrapper.get('[data-testid="task-gpu-hint"]').text()).toContain('capability_unavailable')
    wrapper.unmount()
  })

  it('hides image, command and outputs for a build', async () => {
    mockOptions()
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="task-class-build"]').setValue(true)
    expect(wrapper.find('[data-testid="task-image"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-argv"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-outputs"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-image-name"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('shows validation errors, then maps a 409 egress_unavailable to the policy field', async () => {
    mockOptions()
    sdk.createResource.mockResolvedValue({ data: undefined, error: problem(409, 'egress_unavailable', 'No direct-egress node in the node group for this egress policy') })
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="task-timeout"]').setValue('0')
    await wrapper.get('[data-testid="task-submit"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="task-error-imageId"]').text()).toContain('容器镜像')
    expect(wrapper.get('[data-testid="task-error-argv"]').text()).toContain('每行一个参数')
    expect(wrapper.get('[data-testid="task-error-timeoutSeconds"]').text()).toContain('1–86400')
    expect(sdk.createResource).not.toHaveBeenCalled()

    const view = wrapper.vm as unknown as { form: TaskForm }
    view.form.imageId = IMAGE
    view.form.egressPolicy = 'offline'
    await wrapper.get('[data-testid="task-argv"]').setValue('echo\nhello')
    await wrapper.get('[data-testid="task-timeout"]').setValue('600')
    await wrapper.get('[data-testid="task-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.createResource).toHaveBeenCalledWith({
      headers: { 'Idempotency-Key': expect.any(String) },
      body: {
        projectId: PROJECT,
        clusterId: CLUSTER,
        kind: 'task',
        owner: { projectId: PROJECT, ownerService: 'project', ownerId: PROJECT },
        spec: expect.objectContaining({ class: 'batch', imageId: IMAGE, argv: ['echo', 'hello'], timeoutSeconds: 600 }),
      },
    })
    expect(sdk.createResource.mock.calls[0][0].body.spec).not.toHaveProperty('gpu')
    expect(wrapper.get('[data-testid="task-error-egressPolicy"]').text()).toContain('没有可以直连出网的节点')
    wrapper.unmount()
  })

  it('shows a 409 quota_exceeded under the field the violation names, with the server detail', async () => {
    mockOptions()
    const detail = 'Project memory quota exceeded: requested 64Gi, available 8Gi'
    sdk.createResource.mockResolvedValue({ data: undefined, error: { ...problem(409, 'quota_exceeded', detail), violations: [{ field: 'memory', message: detail }] } })
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    const view = wrapper.vm as unknown as { form: TaskForm }
    view.form.imageId = IMAGE
    view.form.egressPolicy = 'offline'
    await wrapper.get('[data-testid="task-argv"]').setValue('echo\nhello')
    await wrapper.get('[data-testid="task-memory"]').setValue('64Gi')
    await wrapper.get('[data-testid="task-submit"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="task-error-memory"]').text()).toContain(detail)
    expect(wrapper.find('[data-testid="task-error-cpu"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('is read-only for viewers', async () => {
    projectState.role = 'viewer'
    mockOptions()
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="task-readonly"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="task-submit"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('deletes a finished task from its row after confirmation and follows the operation', async () => {
    const queued = { ...task, resourceId: '0198f3a4-0000-7000-8000-0000000000f0' }
    const finished = { ...task, status: 'stopped' as const, observation: { phase: 'succeeded' } }
    const deleted = { ...finished, resourceId: '0198f3a4-0000-7000-8000-0000000000f2', status: 'deleted' as const }
    mockOptions()
    sdk.listResources.mockResolvedValue({ data: { items: [queued, finished, deleted], nextCursor: null }, error: undefined })
    sdk.deleteResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'succeeded', result: { resourceId: TASK_ID, deleted: true } }, error: undefined })
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find(`[data-testid="task-delete-${queued.resourceId}"]`).exists()).toBe(false)
    expect(wrapper.find(`[data-testid="task-delete-${deleted.resourceId}"]`).exists()).toBe(false)
    expect(wrapper.text()).toContain('已删除')

    await wrapper.get(`[data-testid="task-delete-${TASK_ID}"]`).trigger('click')
    await flushPromises()
    expect(document.body.querySelector('.confirm-dialog__description')?.textContent).toBe(TASK_DELETE_DESCRIPTION)
    expect(sdk.deleteResource).not.toHaveBeenCalled()
    const listCalls = sdk.listResources.mock.calls.length
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除任务').at(-1)?.click()
    await flushPromises()
    expect(sdk.deleteResource).toHaveBeenCalledWith({ path: { id: TASK_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.getResourceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    expect(sdk.listResources.mock.calls.length).toBeGreaterThan(listCalls)
    wrapper.unmount()

    projectState.role = 'viewer'
    const readOnly = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    expect(readOnly.find(`[data-testid="task-delete-${TASK_ID}"]`).exists()).toBe(false)
    readOnly.unmount()
  })

  it('retries the delete of a task left deleting, and explains the next step when it fails again', async () => {
    mockOptions()
    sdk.listResources.mockResolvedValue({ data: { items: [{ ...task, status: 'deleting', observation: { phase: 'succeeded' } }], nextCursor: null }, error: undefined })
    sdk.deleteResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'failed', diagnosticCode: 'cluster_unavailable', detail: 'Job delete failed', result: null }, error: undefined })
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find(`[data-testid="task-delete-${TASK_ID}"]`).exists()).toBe(false)
    await wrapper.get(`[data-testid="task-delete-retry-${TASK_ID}"]`).trigger('click')
    await flushPromises()
    expect(sdk.deleteResource).toHaveBeenCalledWith({ path: { id: TASK_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(wrapper.text()).toContain(DELETE_RETRY_NEXT_STEP)
    expect(wrapper.find(`[data-testid="task-delete-retry-${TASK_ID}"]`).exists()).toBe(true)
    wrapper.unmount()
  })

  it('reads a refusal while outputs are still being published as wait and retry', async () => {
    mockOptions()
    sdk.listResources.mockResolvedValue({ data: { items: [{ ...task, status: 'stopped', observation: { phase: 'succeeded' } }], nextCursor: null }, error: undefined })
    sdk.deleteResource.mockResolvedValue({ data: undefined, error: { ...problem(409, 'conflict', 'Task outputs are still being published; retry shortly'), violations: [{ field: 'taskOutputs', message: 'Task outputs are still being published; retry shortly' }] } })
    const wrapper = mount(TaskListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get(`[data-testid="task-delete-${TASK_ID}"]`).trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除任务').at(-1)?.click()
    await flushPromises()
    expect(wrapper.text()).toContain('任务产物仍在发布，请稍后再删除。')
    expect(wrapper.text()).not.toContain('对象已被其他操作修改或仍被使用')
    expect(sdk.getResourceOperation).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})

describe('TaskDetailView', () => {
  it('shows phase, queue reason, log tail and artifacts, and cancels after confirmation', async () => {
    routeState.params = { resourceId: TASK_ID }
    sdk.getResource.mockResolvedValue({ data: task, error: undefined })
    sdk.getResourceLogs.mockResolvedValue({ data: 'epoch 1\nepoch 2\n', error: undefined })
    sdk.listResourceArtifacts.mockResolvedValue({ data: { items: [{ artifactId: ARTIFACT, name: 'result.txt', mediaType: 'text/plain', size: 4, sha256: 'a'.repeat(64), projectId: PROJECT, resourceId: TASK_ID, createdAt: '2026-11-14T08:10:00.000Z', expiresAt: '2099-01-01T00:00:00.000Z', downloadUrl: `/api/v1/artifacts/${ARTIFACT}/download` }], nextCursor: null }, error: undefined })
    sdk.stopResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'running', result: null }, error: undefined })
    const wrapper = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()

    expect(wrapper.get('[data-testid="task-phase"]').text()).toContain('排队中')
    expect(wrapper.get('[data-testid="task-reason"]').text()).toContain(taskQueueReasonLabel(task.observation?.reason, task.observation?.message))
    expect(wrapper.get('[data-testid="task-reason"]').text()).not.toContain('Pending')
    expect(wrapper.get('[data-testid="task-raw"] details').attributes('open')).toBeUndefined()
    expect(wrapper.get('[data-testid="task-raw"]').text()).toContain('insufficient quota')
    expect(sdk.getResourceLogs).toHaveBeenCalledWith({ path: { id: TASK_ID }, query: { tailLines: 500 } })
    expect(wrapper.get('[data-testid="task-logs"]').text()).toContain('epoch 2')
    expect(wrapper.text()).toContain('result.txt')

    sdk.getResourceLogs.mockResolvedValue({ data: 'epoch 3\n', error: undefined })
    await wrapper.get('[data-testid="task-logs-refresh"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="task-logs"]').text()).toContain('epoch 3')

    await wrapper.get('[data-testid="task-cancel"]').trigger('click')
    await flushPromises()
    expect(sdk.stopResource).not.toHaveBeenCalled()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '取消任务').at(-1)?.click()
    await flushPromises()
    expect(sdk.stopResource).toHaveBeenCalledWith({ path: { id: TASK_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.getResourceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    wrapper.unmount()
  })

  it('hides cancel and the queue reason for a finished task and explains a log failure', async () => {
    routeState.params = { resourceId: TASK_ID }
    sdk.getResource.mockResolvedValue({ data: { ...task, status: 'stopped', observation: { phase: 'succeeded', reason: 'CompletionsReached' } }, error: undefined })
    sdk.getResourceLogs.mockResolvedValue({ data: undefined, error: problem(404, 'not_found', 'Task Pod not found') })
    sdk.listResourceArtifacts.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    const wrapper = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="task-cancel"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-reason"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-outcome"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="task-raw"]').text()).toContain('CompletionsReached')
    expect(wrapper.text()).toContain('Task Pod not found')
    wrapper.unmount()
  })

  it('deletes a finished task after confirmation; the deleted task keeps its artifact downloadable and drops its logs', async () => {
    routeState.params = { resourceId: TASK_ID }
    const finished = { ...task, status: 'stopped' as const, observation: { phase: 'failed', reason: 'BackoffLimitExceeded' } }
    const artifact = { artifactId: ARTIFACT, name: 'result.txt', mediaType: 'text/plain', size: 4, sha256: 'a'.repeat(64), projectId: PROJECT, resourceId: TASK_ID, createdAt: '2026-11-14T08:10:00.000Z', expiresAt: '2099-01-01T00:00:00.000Z', downloadUrl: `/api/v1/artifacts/${ARTIFACT}/download` }
    sdk.getResource.mockResolvedValueOnce({ data: finished, error: undefined })
    sdk.getResource.mockResolvedValue({ data: { ...finished, status: 'deleted' }, error: undefined })
    sdk.getResourceLogs.mockResolvedValue({ data: 'epoch 1\n', error: undefined })
    sdk.listResourceArtifacts.mockResolvedValue({ data: { items: [artifact], nextCursor: null }, error: undefined })
    sdk.deleteResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'succeeded', result: { resourceId: TASK_ID, deleted: true } }, error: undefined })
    const wrapper = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="task-cancel"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-logs"]').exists()).toBe(true)

    await wrapper.get('[data-testid="task-delete"]').trigger('click')
    await flushPromises()
    expect(sdk.deleteResource).not.toHaveBeenCalled()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除任务').at(-1)?.click()
    await flushPromises()
    expect(sdk.deleteResource).toHaveBeenCalledWith({ path: { id: TASK_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.getResourceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    expect(wrapper.get('[data-testid="task-phase"]').text()).toContain('已删除')
    expect(wrapper.find('[data-testid="task-delete"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-delete-retry"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-cancel"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-logs"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-logs-refresh"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="task-logs-deleted"]').exists()).toBe(true)
    const download = wrapper.get(`[data-testid="task-artifact-download-${ARTIFACT}"]`)
    expect(download.attributes('disabled')).toBeUndefined()
    wrapper.unmount()

    // Opening an already deleted task does not ask for logs of a Pod that is gone.
    sdk.getResourceLogs.mockClear()
    const reopened = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.getResourceLogs).not.toHaveBeenCalled()
    expect(reopened.findAll('[data-testid^="task-artifact-download-"]')).toHaveLength(1)
    reopened.unmount()
  })

  it('offers a delete retry for a task left deleting and gives the next step when the delete fails', async () => {
    routeState.params = { resourceId: TASK_ID }
    sdk.getResource.mockResolvedValue({ data: { ...task, status: 'deleting', observation: { phase: 'succeeded' } }, error: undefined })
    sdk.getResourceLogs.mockResolvedValue({ data: '', error: undefined })
    sdk.listResourceArtifacts.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.deleteResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    let finish: (value: unknown) => void = () => {}
    sdk.getResourceOperation.mockReturnValue(new Promise((resolve) => { finish = resolve }))
    const wrapper = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="task-delete"]').exists()).toBe(false)

    await wrapper.get('[data-testid="task-delete-retry"]').trigger('click')
    await flushPromises()
    expect(sdk.deleteResource).toHaveBeenCalledWith({ path: { id: TASK_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    // While the new delete is followed, no second retry is offered.
    expect(wrapper.find('[data-testid="task-delete-retry"]').exists()).toBe(false)

    finish({ data: { status: 'failed', diagnosticCode: 'cluster_unavailable', detail: 'Job delete failed', result: null }, error: undefined })
    await flushPromises()
    expect(wrapper.text()).toContain(DELETE_RETRY_NEXT_STEP)
    expect(wrapper.find('[data-testid="task-delete-retry"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('offers no task delete while a task runs or to viewers', async () => {
    routeState.params = { resourceId: TASK_ID }
    sdk.getResource.mockResolvedValue({ data: { ...task, status: 'ready', observation: { phase: 'running' } }, error: undefined })
    sdk.getResourceLogs.mockResolvedValue({ data: '', error: undefined })
    sdk.listResourceArtifacts.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    const running = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()
    expect(running.find('[data-testid="task-cancel"]').exists()).toBe(true)
    expect(running.find('[data-testid="task-delete"]').exists()).toBe(false)
    running.unmount()

    projectState.role = 'viewer'
    sdk.getResource.mockResolvedValue({ data: { ...task, status: 'stopped', observation: { phase: 'succeeded' } }, error: undefined })
    const readOnly = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()
    expect(readOnly.find('[data-testid="task-delete"]').exists()).toBe(false)
    readOnly.unmount()
  })

  it('deletes a task artifact after confirmation and hides delete from viewers', async () => {
    routeState.params = { resourceId: TASK_ID }
    const row = { artifactId: ARTIFACT, name: 'result.txt', mediaType: 'text/plain', size: 4, sha256: 'a'.repeat(64), projectId: PROJECT, resourceId: TASK_ID, createdAt: '2026-11-14T08:10:00.000Z', expiresAt: '2000-01-01T00:00:00.000Z', downloadUrl: `/api/v1/artifacts/${ARTIFACT}/download` }
    sdk.getResource.mockResolvedValue({ data: { ...task, status: 'stopped', observation: { phase: 'succeeded' } }, error: undefined })
    sdk.getResourceLogs.mockResolvedValue({ data: '', error: undefined })
    sdk.listResourceArtifacts.mockResolvedValueOnce({ data: { items: [row], nextCursor: null }, error: undefined })
    sdk.listResourceArtifacts.mockResolvedValueOnce({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.deleteArtifact.mockResolvedValue({ status: 204, data: '', error: undefined })
    const wrapper = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()

    // Expired artifacts cannot be downloaded but can still be deleted.
    expect(wrapper.get(`[data-testid="task-artifact-download-${ARTIFACT}"]`).attributes('disabled')).toBeDefined()
    await wrapper.get(`[data-testid="task-artifact-delete-${ARTIFACT}"]`).trigger('click')
    await flushPromises()
    expect(document.body.querySelector('.confirm-dialog__description')?.textContent).toBe(ARTIFACT_DELETE_DESCRIPTION)
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除').at(-1)?.click()
    await flushPromises()
    expect(sdk.deleteArtifact).toHaveBeenCalledWith({ path: { artifactId: ARTIFACT }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.listResourceArtifacts).toHaveBeenCalledTimes(2)
    expect(wrapper.find(`[data-testid="task-artifact-delete-${ARTIFACT}"]`).exists()).toBe(false)
    wrapper.unmount()

    projectState.role = 'viewer'
    sdk.listResourceArtifacts.mockResolvedValue({ data: { items: [row], nextCursor: null }, error: undefined })
    const readOnly = mount(TaskDetailView, { attachTo: document.body })
    await flushPromises()
    expect(readOnly.text()).toContain('result.txt')
    expect(readOnly.find(`[data-testid="task-artifact-delete-${ARTIFACT}"]`).exists()).toBe(false)
    readOnly.unmount()
  })
})

import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { QueueOverview } from '@labweaver/client-sdk'
import QueuesAdminView from '@/views/supervisor/QueuesAdminView.vue'
import { emptyQueueQuotaForm, flavorUsage, validateQueueQuotaForm } from '@/utils/queues'

const sdk = vi.hoisted(() => ({
  listAdminQueues: vi.fn(),
  putAdminQueueQuota: vi.fn(),
  stopResource: vi.fn(),
  getResourceOperation: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({ projects: { kind: 'success', data: [{ id: PROJECT, name: '编译原理课题组' }] } }),
}))

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const TASK = '0198f3a4-0000-7000-8000-0000000000f1'
const OP = '0198f3a4-0000-7000-8000-0000000000aa'

function overview(usage: QueueOverview['usage']): QueueOverview {
  return {
    clusterQueue: 'lw-dev-tasks',
    quotas: [{ nodeGroup: 'general', cpu: '1', memory: '64Gi', ephemeralStorage: '100Gi', gpu: 0, gpuShared: 0, revision: 3, applied: true }],
    usage,
    workloads: [{ resourceId: TASK, projectId: PROJECT, phase: 'queued', reason: 'Pending' }],
  }
}

const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-q', retryable: false, diagnosticCode, detail, violations: [] })

function testId(id: string) {
  return document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`)
}

function setInput(id: string, value: string) {
  const input = testId(id) as HTMLInputElement
  input.value = value
  input.dispatchEvent(new Event('input'))
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  document.body.innerHTML = ''
})

describe('queue helpers', () => {
  it('applies the queue quota rules and reads unknown usage as null', () => {
    const result = validateQueueQuotaForm({ ...emptyQueueQuotaForm(), nodeGroup: 'GPU_A', cpu: '0', memory: '64GB', gpu: '65', gpuShared: '-1' })
    expect(Object.keys('errors' in result ? result.errors : {}).sort()).toEqual(['cpu', 'gpu', 'gpuShared', 'memory', 'nodeGroup'])
    expect(validateQueueQuotaForm({ ...emptyQueueQuotaForm(), nodeGroup: 'cpu-a' })).toEqual({
      nodeGroup: 'cpu-a',
      body: { cpu: '16', memory: '64Gi', ephemeralStorage: '100Gi', gpu: 0, gpuShared: 0 },
    })
    expect(flavorUsage(null, 'general')).toBeNull()
    expect(flavorUsage([], 'general')).toEqual({})
  })
})

describe('QueuesAdminView', () => {
  it('shows quotas with admitted usage, “不可用” when unreadable, and the Kueue reason', async () => {
    sdk.listAdminQueues.mockResolvedValue({ data: overview([{ nodeGroup: 'general', usage: { cpu: '1', memory: '2Gi' } }]), error: undefined })
    const wrapper = mount(QueuesAdminView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.text()).toContain('lw-dev-tasks')
    expect(wrapper.text()).toContain('已用 2Gi')
    expect(wrapper.text()).toContain('编译原理课题组')
    expect(wrapper.text()).toContain('排队中')
    expect(wrapper.text()).toContain('Pending')
    wrapper.unmount()

    sdk.listAdminQueues.mockResolvedValue({ data: overview(null), error: undefined })
    const unknown = mount(QueuesAdminView, { attachTo: document.body })
    await flushPromises()
    expect(unknown.get('[data-testid="queue-usage-unavailable"]').text()).toContain('不可用')
    expect(unknown.text()).toContain('已用 不可用')
    unknown.unmount()
  })

  it('validates before sending and adds a group with If-Match 0', async () => {
    sdk.listAdminQueues.mockResolvedValue({ data: overview([]), error: undefined })
    sdk.putAdminQueueQuota.mockResolvedValue({ data: { nodeGroup: 'cpu-a', cpu: '8', memory: '64Gi', ephemeralStorage: '100Gi', gpu: 0, gpuShared: 0, revision: 1, applied: false }, error: undefined })
    const wrapper = mount(QueuesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="queue-add"]').trigger('click')
    await flushPromises()
    setInput('queue-node-group', 'Bad_Group')
    setInput('queue-cpu', '1.5')
    ;(testId('queue-save') as HTMLButtonElement).click()
    await flushPromises()
    expect(testId('queue-error-nodeGroup')?.textContent).toContain('分组名为 1–32 个小写字母')
    expect(testId('queue-error-cpu')?.textContent).toContain('CPU 为正整数核或毫核')
    expect(sdk.putAdminQueueQuota).not.toHaveBeenCalled()

    setInput('queue-node-group', 'cpu-a')
    setInput('queue-cpu', '8')
    ;(testId('queue-save') as HTMLButtonElement).click()
    await flushPromises()
    expect(sdk.putAdminQueueQuota).toHaveBeenCalledWith({
      path: { nodeGroup: 'cpu-a' },
      headers: { 'If-Match': '"0"' },
      body: { cpu: '8', memory: '64Gi', ephemeralStorage: '100Gi', gpu: 0, gpuShared: 0 },
    })
    wrapper.unmount()
  })

  it('edits with the current revision and explains a stale If-Match', async () => {
    sdk.listAdminQueues.mockResolvedValue({ data: overview([]), error: undefined })
    sdk.putAdminQueueQuota.mockResolvedValue({ data: undefined, error: problem(409, 'conflict', 'If-Match revision is stale') })
    const wrapper = mount(QueuesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="queue-edit-general"]').trigger('click')
    await flushPromises()
    expect((testId('queue-node-group') as HTMLInputElement).disabled).toBe(true)
    setInput('queue-cpu', '2')
    ;(testId('queue-save') as HTMLButtonElement).click()
    await flushPromises()
    expect(sdk.putAdminQueueQuota).toHaveBeenCalledWith(expect.objectContaining({ path: { nodeGroup: 'general' }, headers: { 'If-Match': '"3"' } }))
    expect(document.body.textContent).toContain('配额已被其他管理员修改')
    expect((testId('queue-cpu') as HTMLInputElement).value).toBe('2')
    wrapper.unmount()
  })

  it('cancels a queued task only after confirmation', async () => {
    sdk.listAdminQueues.mockResolvedValue({ data: overview([]), error: undefined })
    sdk.stopResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'running', result: null }, error: undefined })
    const wrapper = mount(QueuesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get(`[data-testid="queue-cancel-${TASK}"]`).trigger('click')
    await flushPromises()
    expect(sdk.stopResource).not.toHaveBeenCalled()
    ;[...document.body.querySelectorAll('button')].find((button) => button.textContent?.trim() === '取消任务')?.click()
    await flushPromises()
    expect(sdk.stopResource).toHaveBeenCalledWith({ path: { id: TASK }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.getResourceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    wrapper.unmount()
  })
})

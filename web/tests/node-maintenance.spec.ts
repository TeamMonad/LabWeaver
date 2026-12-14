import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DOMWrapper, enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { AdminNode, Announcement, NodeImpact, NodeOperation, OpNodeResult } from '@labweaver/client-sdk'
import NodesAdminView from '@/views/supervisor/NodesAdminView.vue'

const sdk = vi.hoisted(() => ({
  listAdminNodes: vi.fn(), updateAdminNode: vi.fn(), getNodeImpact: vi.fn(), getNodeOperation: vi.fn(),
  requestNodeOperation: vi.fn(), listAnnouncements: vi.fn(), getNodeDiagnostics: vi.fn(),
}))
vi.mock('@labweaver/client-sdk', async (original) => ({ ...await original<typeof Sdk>(), ...sdk }))
vi.mock('@/composables/useAuth', () => ({ useAuth: () => ({ user: { value: { profile: { actor_id: 'operator' } } } }) }))
enableAutoUnmount(afterEach)

const node: AdminNode = {
  name: 'worker-a', adminStage: 'management', ready: true, resourceVersion: '9', maintenanceAllowed: true,
  cpu: { allocatable: '4', requested: '500m' }, memory: { allocatable: '16Gi', requested: '4Gi' },
  rawfile: { remainingBytes: 1024 }, egressDirect: false, gpu: [],
}
const impact: NodeImpact = {
  node: node.name, nodeUid: '0198f3a4-0000-7000-8000-0000000000a1', cordoned: false, requiresAnnounce: false,
  vms: [{ id: 'vm', projectId: 'a', name: 'build', namespace: 'research' }],
  sandboxes: [{ id: 'sandbox', projectId: 'b', name: 'interactive-study', interactive: true }],
  gpuHolders: [{ resourceId: 'gpu-holder', projectId: 'c', gpuClass: 'gpu:exclusive:T' }],
  remainingPods: ['project/notebook', 'project/build'], blockers: [],
}
const now = '2031-04-12T12:00:00Z'
const previewId = '0198f3a4-0000-7000-8000-0000000000a2'
const announcement: Announcement = {
  id: '0198f3a4-0000-7000-8000-0000000000a3', title: '维护测试', createdBy: 'operator',
  createdAt: '2031-04-11T12:00:00Z', startsAt: now, endsAt: '2031-04-12T12:03:00Z',
  body: '维护\n[node:worker-a:drain]\n', disruptive: true,
}
const result = (operation: NodeOperation = 'drain', update: Partial<OpNodeResult> = {}) => ({ data: {
  operation, impact, accepted: false, previewId, version: 1, status: 'preview', ...update,
} satisfies OpNodeResult })
const testId = (id: string) => `[data-testid="${id}"]`
const toggle = testId('node-maintenance-worker-a')
async function openPanel() {
  const view = mount(NodesAdminView, { attachTo: document.body })
  await flushPromises()
  await view.get(toggle).trigger('click')
  await vi.dynamicImportSettled()
  await flushPromises()
  return view
}
async function decide(execute: boolean) {
  await flushPromises()
  const dialog = new DOMWrapper(document.querySelector<HTMLElement>('[role="alertdialog"]')!)
  await dialog.get(execute ? '.filled-button' : '.text-button').trigger('click')
  await flushPromises()
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date(now))
  sdk.listAdminNodes.mockResolvedValue({ data: { items: [node], nodeAdmin: true } })
  sdk.getNodeImpact.mockResolvedValue({ data: impact })
})
afterEach(() => {
  vi.useRealTimers()
  vi.resetAllMocks()
  sessionStorage.clear()
})

describe('authoritative maintenance permissions', () => {
  it.each([[false, true], [undefined, true], [true, false], [true, undefined]])('fails closed for stage %s and worker %s even when CPU requests are visible', async (stage, worker) => {
    sdk.listAdminNodes.mockResolvedValue({ data: { items: [{ ...node, maintenanceAllowed: worker }], nodeAdmin: stage } })
    const view = mount(NodesAdminView)
    await flushPromises()
    expect(view.get(testId('node-worker-a')).find('button').exists()).toBe(false)
    expect(view.text()).toContain('只')
    expect(sdk.getNodeImpact).not.toHaveBeenCalled()
    expect(sdk.requestNodeOperation).not.toHaveBeenCalled()
  })

  it('reads impact only on demand and does not infer privileges from CPU or node names', async () => {
    sdk.listAdminNodes.mockResolvedValue({ data: { items: [
      { ...node, cpu: { allocatable: '4', requested: null } },
      { ...node, name: 'worker-b', maintenanceAllowed: false },
    ], nodeAdmin: true } })
    const view = await openPanel()
    expect(view.get(testId('node-worker-b')).find('button').exists()).toBe(false)
    expect(view.text()).toContain('有交互记录')
    expect(view.text()).toContain('gpu:exclusive:T')
    expect(view.text()).toContain('project/notebook')
    expect(view.text()).toContain('research')
    expect(sdk.getNodeImpact).toHaveBeenCalledWith({ path: { nodeName: node.name } })
    expect(sdk.requestNodeOperation).not.toHaveBeenCalled()
    expect(view.find(testId('maintenance-execute')).exists()).toBe(false)
  })

  it('queries the authoritative receipt rather than treating an execution attempt as success', async () => {
    sdk.getNodeDiagnostics.mockResolvedValue({ data: {
      eventCounts: { FailedScheduling: 3 },
      operations: [{ at: now, operation: 'drain', previewId, version: 1, status: 'in_progress' }],
    } })
    sdk.getNodeOperation.mockResolvedValue(result('drain', { version: 2, status: 'cancelled' }))
    const view = await openPanel()
    await view.get(testId('node-diagnostics')).trigger('click')
    await flushPromises()
    expect(view.text()).toContain('FailedScheduling：3')
    await view.get(testId('diagnostic-receipt')).trigger('click')
    await flushPromises()
    expect(view.get(testId('diagnostic-status')).text()).toContain('已取消')
    expect(view.find(testId('maintenance-execute')).exists()).toBe(false)
    expect(sdk.requestNodeOperation).not.toHaveBeenCalled()
  })

  it('revokes all controls on a stage refusal and shows the server explanation', async () => {
    sdk.getNodeImpact.mockResolvedValue({ error: { status: 403, diagnosticCode: 'node_admin_stage_required', detail: 'stage revoked' } })
    const view = await openPanel()
    expect(view.get('[role="alert"]').text()).toContain('stage revoked')
    expect(view.find(toggle).exists()).toBe(false)
    expect(view.get(testId('node-worker-a')).find('button').exists()).toBe(false)
  })
})

describe('one confirmed step per node receipt', () => {
  it('does not confuse preview or acceptance with success and advances only by explicit confirmation', async () => {
    sdk.requestNodeOperation.mockResolvedValueOnce(result())
      .mockResolvedValueOnce(result('drain', { version: 2, status: 'in_progress', accepted: true, impact: { ...impact, cordoned: true } }))
      .mockResolvedValueOnce(result('drain', { version: 3, status: 'blocked', accepted: true, detail: 'PDB violation', impact: { ...impact, cordoned: true, blockers: ['notebook needs one replica'] } }))
      .mockResolvedValueOnce(result('drain', { version: 4, status: 'cancelled', impact: { ...impact, cordoned: true } }))
    const view = await openPanel()
    await view.get(testId('preview-drain')).trigger('click')
    await flushPromises()
    expect(sdk.requestNodeOperation.mock.calls[0][0].body).toEqual({ operation: 'drain', confirm: false })
    expect(view.get(testId('maintenance-status')).text()).toContain('仅预览')
    await view.get(testId('maintenance-execute')).trigger('click')
    await flushPromises()
    expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain('worker-a')
    expect(document.activeElement?.textContent).toBe('返回，不执行')
    await decide(false)
    expect(sdk.requestNodeOperation).toHaveBeenCalledTimes(1)
    await view.get(testId('maintenance-execute')).trigger('click')
    await decide(true)
    expect(sdk.requestNodeOperation.mock.calls[1][0].body).toEqual({ operation: 'drain', version: 1, previewId, confirm: true })
    expect(view.get(testId('maintenance-status')).text()).toContain('不代表维护成功')
    expect(view.get(testId('maintenance-execute')).text()).toContain('继续疏散一步')
    await view.get(testId('maintenance-execute')).trigger('click')
    await decide(true)
    expect(sdk.requestNodeOperation.mock.calls[2][0].body).toEqual({ operation: 'drain', version: 2, previewId, confirm: true })
    expect(view.get(testId('maintenance-blockers')).text()).toContain('notebook needs one replica')
    expect(view.text()).toContain('PDB violation')
    await view.get(testId('maintenance-cancel')).trigger('click')
    await decide(true)
    expect(sdk.requestNodeOperation.mock.calls[3][0].body).toEqual({ operation: 'drain', version: 3, previewId, confirm: false, cancel: true })
    expect(new Set(sdk.requestNodeOperation.mock.calls.map(([request]) => request.headers['Idempotency-Key'])).size).toBe(4)
    expect(view.get(testId('maintenance-status')).text()).toContain('已取消')
    expect(view.text()).toContain('已暂停调度')
    expect(view.find(testId('maintenance-execute')).exists()).toBe(false)
    expect(view.get(testId('preview-uncordon')).text()).toContain('恢复调度')
  })

  it('lists only applicable 24-hour notices and rechecks expiry before submission', async () => {
    sdk.requestNodeOperation.mockResolvedValueOnce(result('drain', { impact: { ...impact, requiresAnnounce: true } }))
    const rejected = [
      { disruptive: false }, { withdrawnAt: now }, { endsAt: now }, { startsAt: '2031-04-12T12:00:01Z' },
      { body: 'prefix [node:worker-a:drain]' }, { body: '[node:worker-a:cordon]' }, { body: '[node:worker-b:drain]' },
      { createdAt: '2031-04-11T12:00:01Z', emergencyReason: 'urgent' },
    ].map((fields, index) => ({ ...announcement, id: String(index), title: '不适用', ...fields }))
    sdk.listAnnouncements.mockResolvedValueOnce({ data: { items: rejected, nextCursor: 'more' } })
      .mockResolvedValueOnce({ data: { items: [announcement], nextCursor: null } })
    const view = await openPanel()
    await view.get(testId('preview-drain')).trigger('click')
    await flushPromises()
    expect(view.text()).toContain('[node:worker-a:drain]')
    const picker = view.get(testId('node-notice'))
    expect(picker.text()).toContain(announcement.title)
    expect(picker.text()).not.toContain('不适用')
    expect(view.get<HTMLButtonElement>(testId('maintenance-execute')).element.disabled).toBe(true)
    await picker.setValue(announcement.id)
    await view.get(testId('maintenance-execute')).trigger('click')
    vi.setSystemTime(new Date(announcement.endsAt))
    await decide(true)
    expect(view.text()).toContain('公告窗口已结束')
    expect(sdk.requestNodeOperation).toHaveBeenCalledTimes(1)
  })

  it('passes the selected notice, refuses to replay a stale confirmation and requires a new preview', async () => {
    const cordonNotice = { ...announcement, body: '[node:worker-a:cordon]' }
    sdk.listAnnouncements.mockResolvedValue({ data: { items: [cordonNotice], nextCursor: null } })
    sdk.requestNodeOperation.mockResolvedValueOnce(result('cordon', { impact: { ...impact, requiresAnnounce: true } }))
      .mockResolvedValueOnce({ error: { status: 409, diagnosticCode: 'conflict', detail: 'New workload detected' } })
    const view = await openPanel()
    await view.get(testId('preview-cordon')).trigger('click')
    await flushPromises()
    await view.get(testId('node-notice')).setValue(announcement.id)
    await view.get(testId('maintenance-execute')).trigger('click')
    await decide(true)
    expect(sdk.requestNodeOperation.mock.calls[1][0].body).toEqual({ operation: 'cordon', version: 1, previewId, confirm: true, announcementId: announcement.id })
    expect(view.text()).toContain('New workload detected')
    expect(view.find(testId('maintenance-execute')).exists()).toBe(false)
    await view.get(testId('impact-refresh')).trigger('click')
    await flushPromises()
    expect(view.get(testId('preview-cordon')).text()).toContain('暂停调度')
    expect(sdk.requestNodeOperation).toHaveBeenCalledTimes(2)
  })

  it('requires an authoritative receipt after an ambiguous response instead of resending', async () => {
    sdk.requestNodeOperation.mockResolvedValueOnce(result('uncordon')).mockRejectedValueOnce(new Error('offline'))
    sdk.getNodeOperation.mockResolvedValue(result('uncordon', { status: 'succeeded', version: 2, accepted: true }))
    const view = await openPanel()
    await view.get(testId('preview-uncordon')).trigger('click')
    await flushPromises()
    await view.get(testId('maintenance-execute')).trigger('click')
    await decide(true)
    expect(view.text()).toContain('操作状态待核实')
    expect(view.find(testId('maintenance-execute')).exists()).toBe(false)
    await view.get(testId('receipt-refresh')).trigger('click')
    await flushPromises()
    expect(sdk.getNodeOperation).toHaveBeenCalledWith({ path: { id: previewId, nodeName: node.name } })
    expect(view.get(testId('maintenance-status')).text()).toContain('已成功')
    expect(sdk.requestNodeOperation).toHaveBeenCalledTimes(2)
    expect(sdk.listAnnouncements).not.toHaveBeenCalled()
  })

  it('does not renew the ten-minute window on reopening and still permits explicit cancellation', async () => {
    sdk.requestNodeOperation.mockResolvedValueOnce(result()).mockResolvedValueOnce(result('drain', { status: 'cancelled', version: 2 }))
    sdk.getNodeOperation.mockResolvedValue(result())
    const view = await openPanel()
    await view.get(testId('preview-drain')).trigger('click')
    await flushPromises()
    await view.get(toggle).trigger('click')
    vi.setSystemTime(Date.parse(now) + 600_000)
    await view.get(toggle).trigger('click')
    await vi.dynamicImportSettled()
    await flushPromises()
    expect(view.text()).toContain('旧版本不能继续执行')
    expect(view.find(testId('maintenance-execute')).exists()).toBe(false)
    await view.get(testId('maintenance-cancel')).trigger('click')
    await decide(true)
    expect(sdk.requestNodeOperation.mock.calls[1][0].body).toEqual({ operation: 'drain', version: 1, previewId, cancel: true, confirm: false })
  })
})

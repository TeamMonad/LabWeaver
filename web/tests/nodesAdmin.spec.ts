import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { AdminNode } from '@labweaver/client-sdk'
import NodesAdminView from '@/views/supervisor/NodesAdminView.vue'
import { gpuHolders, nodeAdminHere, nodeGroupError } from '@/utils/nodes'
import { parseQuantity } from '@/utils/quantity'

const listAdminNodes = vi.hoisted(() => vi.fn())
const updateAdminNode = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, listAdminNodes, updateAdminNode }
})

function p40(holders: AdminNode['gpu'][number]['holders'], requested: string | null = '1500m'): AdminNode {
  return {
    name: 'dase-158',
    nodeGroup: 'gpu-p40',
    ready: true,
    egressDirect: false,
    cpu: { allocatable: '56', requested },
    memory: { allocatable: '263557064Ki', requested: requested === null ? null : '4294967296' },
    rawfile: { remainingBytes: null },
    adminStage: 'dev',
    resourceVersion: '4711',
    gpu: [{
      model: 'Tesla-P40',
      mode: 'time_slice',
      config: 'time-slice-4',
      resourceName: 'nvidia.com/gpu.shared',
      allocatable: 4,
      allocated: holders == null ? null : holders.length,
      holders,
    }],
  }
}

const holder = { stage: 'dev', namespace: 'lw-dev-p-0198', pod: 'r-abc-0', resourceId: '0198f3a4-0000-7000-8000-0000000000d1' }

function bodyButton(text: string) {
  return [...document.body.querySelectorAll('button')].find((button) => button.textContent?.trim() === text)
}

function testId(id: string) {
  return document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`)
}

afterEach(() => {
  listAdminNodes.mockReset()
  updateAdminNode.mockReset()
  document.body.innerHTML = ''
})

describe('node helpers', () => {
  it('parses Kubernetes quantities and the node-group label rule', () => {
    expect(parseQuantity('1500m')).toBe(1.5)
    expect(parseQuantity('263557064Ki')).toBe(263557064 * 1024)
    expect(parseQuantity('bogus')).toBeNull()
    expect(nodeGroupError('gpu-p40')).toBeNull()
    expect(nodeGroupError('-bad')).not.toBeNull()
    expect(nodeGroupError('GPU')).not.toBeNull()
  })

  it('treats null holders as unknown and [] as none', () => {
    expect(gpuHolders(p40(null, null))).toBeNull()
    expect(gpuHolders(p40([]))).toEqual([])
    expect(nodeAdminHere([p40(null, null)])).toBe(false)
    expect(nodeAdminHere([p40([])])).toBe(true)
  })
})

describe('NodesAdminView', () => {
  it('disables the GPU switch and lists the holders while a Pod uses the GPU', async () => {
    listAdminNodes.mockResolvedValue({ data: { items: [p40([holder])] }, error: undefined })
    const wrapper = mount(NodesAdminView, { attachTo: document.body })
    await flushPromises()

    expect(wrapper.text()).toContain('Rawfile 剩余')
    expect(wrapper.text()).toContain('不可用')
    expect(wrapper.text()).toContain('r-abc-0')
    await wrapper.findAll('button').find((button) => button.text() === '切换 GPU 模式')?.trigger('click')
    await flushPromises()

    ;(testId('gpu-mode-exclusive') as HTMLInputElement).click()
    await flushPromises()
    const confirm = testId('gpu-switch-confirm') as HTMLButtonElement
    expect(confirm.disabled).toBe(true)
    expect(testId('gpu-holders')?.textContent).toContain('lw-dev-p-0198/r-abc-0')
    confirm.click()
    expect(updateAdminNode).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('explains time-slice memory sharing and sends If-Match with the chosen config', async () => {
    listAdminNodes.mockResolvedValue({ data: { items: [p40([])] }, error: undefined })
    updateAdminNode.mockResolvedValue({ data: { ...p40([]), gpu: [{ ...p40([]).gpu[0], config: 'time-slice-8' }] }, error: undefined })
    const wrapper = mount(NodesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '切换 GPU 模式')?.trigger('click')
    await flushPromises()

    expect(testId('gpu-impact')?.textContent).toContain('时间片没有显存隔离')
    expect((testId('gpu-switch-confirm') as HTMLButtonElement).disabled).toBe(true)
    ;(testId('gpu-replicas-8') as HTMLInputElement).click()
    await flushPromises()
    ;(testId('gpu-switch-confirm') as HTMLButtonElement).click()
    await flushPromises()

    expect(updateAdminNode).toHaveBeenCalledWith({ path: { nodeName: 'dase-158' }, headers: { 'If-Match': '4711' }, body: { gpuConfig: 'time-slice-8' } })
    wrapper.unmount()
  })

  it('shows a 409 gpu_in_use answer with the Pods the server named', async () => {
    listAdminNodes.mockResolvedValue({ data: { items: [p40([])] }, error: undefined })
    updateAdminNode.mockResolvedValue({
      data: undefined,
      error: {
        type: 'urn:labweaver:problem:gpu_in_use', title: 'gpu_in_use', status: 409, instance: 'urn:x', requestId: 'req-1', retryable: false,
        diagnosticCode: 'gpu_in_use', detail: 'Pods using this node\'s GPUs must be removed before switching mode',
        violations: [{ field: 'pod', code: 'gpu_in_use', message: 'lw-test-p-1/r-x-0' }],
      },
    })
    const wrapper = mount(NodesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '切换 GPU 模式')?.trigger('click')
    await flushPromises()
    ;(testId('gpu-mode-exclusive') as HTMLInputElement).click()
    await flushPromises()
    ;(testId('gpu-switch-confirm') as HTMLButtonElement).click()
    await flushPromises()

    expect(document.body.textContent).toContain('该节点仍有 Pod 在使用 GPU')
    expect(testId('gpu-failure-references')?.textContent).toContain('lw-test-p-1/r-x-0')
    wrapper.unmount()
  })

  it('validates the node group before sending', async () => {
    listAdminNodes.mockResolvedValue({ data: { items: [p40([])] }, error: undefined })
    const wrapper = mount(NodesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '改分组')?.trigger('click')
    await flushPromises()
    const input = testId('node-group-input') as HTMLInputElement
    input.value = 'Bad_Group'
    input.dispatchEvent(new Event('input'))
    bodyButton('保存')?.click()
    await flushPromises()

    expect(document.body.textContent).toContain('分组名为 1–32 个小写字母')
    expect(updateAdminNode).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('is read-only on a stage without node administration and names the holder stage', async () => {
    listAdminNodes.mockResolvedValue({ data: { items: [p40(null, null)] }, error: undefined })
    const wrapper = mount(NodesAdminView, { attachTo: document.body })
    await flushPromises()

    expect(wrapper.get('[data-testid="nodes-readonly"]').text()).toContain('dev')
    expect(wrapper.findAll('button').some((button) => ['改分组', '切换 GPU 模式'].includes(button.text()))).toBe(false)
    expect(wrapper.text()).toContain('占用者：不可用')
    wrapper.unmount()
  })
})

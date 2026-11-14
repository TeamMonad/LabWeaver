import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { ProjectLimits } from '@labweaver/client-sdk'
import ProjectLimitsPanel from '@/components/supervisor/ProjectLimitsPanel.vue'
import { validateLimitsForm } from '@/utils/projectLimits'

const getAdminProjectLimits = vi.hoisted(() => vi.fn())
const putAdminProjectLimits = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, getAdminProjectLimits, putAdminProjectLimits }
})

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const defaults: ProjectLimits = { projectId: PROJECT, cpu: '4', memory: '8Gi', storageGiB: 50, gpu: 0, vmCount: 1, privilegedContainers: false, isDefault: true, revision: 0 }

afterEach(() => {
  getAdminProjectLimits.mockReset()
  putAdminProjectLimits.mockReset()
  document.body.innerHTML = ''
})

describe('validateLimitsForm', () => {
  it('applies the server bounds and keeps privilegedContainers unchanged', () => {
    expect(validateLimitsForm({ cpu: '500m', memory: '8Gi', storageGiB: '50', gpu: '0', vmCount: '1' }, false))
      .toEqual({ body: { cpu: '500m', memory: '8Gi', storageGiB: 50, gpu: 0, vmCount: 1, privilegedContainers: false } })
    const result = validateLimitsForm({ cpu: '1.5', memory: '8GB', storageGiB: '-1', gpu: '65', vmCount: 'x' }, false)
    expect(Object.keys('errors' in result ? result.errors : {}).sort()).toEqual(['cpu', 'gpu', 'memory', 'storageGiB', 'vmCount'])
  })
})

describe('ProjectLimitsPanel', () => {
  it('shows privileged containers as unavailable and disabled', async () => {
    getAdminProjectLimits.mockResolvedValue({ data: defaults, error: undefined })
    const wrapper = mount(ProjectLimitsPanel, { props: { projectId: PROJECT }, attachTo: document.body })
    await flushPromises()
    expect(getAdminProjectLimits).toHaveBeenCalledWith({ path: { projectId: PROJECT } })
    expect(wrapper.get('[data-testid="limits-source"]').text()).toContain('部署默认配额')
    expect(wrapper.text()).toContain('特权容器（当前平台不可用）')
    expect((wrapper.get('[data-testid="limits-privileged"]').element as HTMLInputElement).disabled).toBe(true)
  })

  it('shows validation errors without saving', async () => {
    getAdminProjectLimits.mockResolvedValue({ data: defaults, error: undefined })
    const wrapper = mount(ProjectLimitsPanel, { props: { projectId: PROJECT }, attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="limits-cpu"]').setValue('two')
    await wrapper.get('[data-testid="limits-gpu"]').setValue('100')
    await wrapper.get('[data-testid="limits-save"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('CPU 为正整数核或毫核')
    expect(wrapper.text()).toContain('GPU 为 0–64 的整数')
    expect(putAdminProjectLimits).not.toHaveBeenCalled()
  })

  it('saves defaults with If-Match 0 and shows a stale 409', async () => {
    getAdminProjectLimits.mockResolvedValue({ data: defaults, error: undefined })
    putAdminProjectLimits.mockResolvedValueOnce({
      data: undefined,
      error: { type: 'urn:labweaver:problem:conflict', title: 'conflict', status: 409, instance: 'urn:x', requestId: 'req-4', retryable: false, diagnosticCode: 'conflict', detail: 'If-Match revision is stale' },
    })
    const wrapper = mount(ProjectLimitsPanel, { props: { projectId: PROJECT }, attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="limits-cpu"]').setValue('8')
    await wrapper.get('[data-testid="limits-save"]').trigger('click')
    await flushPromises()

    expect(putAdminProjectLimits).toHaveBeenCalledWith({
      path: { projectId: PROJECT },
      headers: { 'If-Match': '"0"' },
      body: { cpu: '8', memory: '8Gi', storageGiB: 50, gpu: 0, vmCount: 1, privilegedContainers: false },
    })
    expect(wrapper.text()).toContain('If-Match revision is stale')
    expect(wrapper.text()).toContain('数据已被其他操作更新')
    expect((wrapper.get('[data-testid="limits-cpu"]').element as HTMLInputElement).value).toBe('8')

    putAdminProjectLimits.mockResolvedValueOnce({ data: { ...defaults, cpu: '8', isDefault: false, revision: 1 }, error: undefined })
    await wrapper.get('[data-testid="limits-save"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="limits-source"]').text()).toContain('版本 1')
  })
})

import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import UsageAdminView from '@/views/supervisor/UsageAdminView.vue'
import { formatDuration, usageWindow } from '@/utils/usage'

const getAdminSandboxUsage = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, getAdminSandboxUsage }
})

const report = {
  from: '2026-11-13T16:00:00.000Z',
  to: '2026-11-14T16:00:00.000Z',
  groupBy: 'consumer',
  items: [{ key: '0198f3a4-0000-7000-8000-0000000000c1', sessions: 3, executions: 7, sessionSeconds: 3725 }],
}

afterEach(() => {
  getAdminSandboxUsage.mockReset()
  vi.restoreAllMocks()
  document.body.innerHTML = ''
})

describe('usage helpers', () => {
  it('builds an exclusive window of whole local days and rejects bad ranges', () => {
    const range = usageWindow('2026-11-14', '2026-11-14')
    expect('from' in range && new Date(range.to).getTime() - new Date(range.from).getTime()).toBe(24 * 60 * 60 * 1000)
    expect(usageWindow('2026-11-14', '2026-11-13')).toEqual({ error: '结束日期不能早于开始日期。' })
    expect(usageWindow('2025-01-01', '2026-11-14')).toMatchObject({ error: expect.stringContaining('366') })
    expect(usageWindow('', '2026-11-14')).toMatchObject({ error: expect.any(String) })
    expect(formatDuration(3725)).toBe('1 小时 2 分')
  })
})

describe('UsageAdminView', () => {
  it('queries by group and shows sessions, executions and duration', async () => {
    getAdminSandboxUsage.mockResolvedValue({ data: report, error: undefined })
    const wrapper = mount(UsageAdminView, { attachTo: document.body })
    await flushPromises()

    expect(getAdminSandboxUsage).toHaveBeenCalledWith({ query: { from: expect.any(String), to: expect.any(String), groupBy: 'consumer' } })
    expect(wrapper.text()).toContain('0198f3a4-0000-7000-8000-0000000000c1')
    expect(wrapper.text()).toContain('1 小时 2 分')
    wrapper.unmount()
  })

  it('validates the range before querying', async () => {
    getAdminSandboxUsage.mockResolvedValue({ data: report, error: undefined })
    const wrapper = mount(UsageAdminView, { attachTo: document.body })
    await flushPromises()
    getAdminSandboxUsage.mockClear()
    await wrapper.get('[data-testid="usage-from"]').setValue('2026-11-14')
    await wrapper.get('[data-testid="usage-to"]').setValue('2026-11-01')
    await wrapper.get('[data-testid="usage-query"]').trigger('click')
    await flushPromises()

    expect(wrapper.get('[data-testid="usage-form-error"]').text()).toContain('结束日期不能早于开始日期')
    expect(getAdminSandboxUsage).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('downloads the server-rendered CSV', async () => {
    getAdminSandboxUsage.mockResolvedValueOnce({ data: report, error: undefined })
    getAdminSandboxUsage.mockResolvedValueOnce({ data: 'key,sessions,executions,sessionSeconds\r\nc1,3,7,3725\r\n', error: undefined })
    const createObjectURL = vi.fn(() => 'blob:usage')
    Object.assign(URL, { createObjectURL, revokeObjectURL: vi.fn() })
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    const wrapper = mount(UsageAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="usage-csv"]').trigger('click')
    await flushPromises()

    expect(getAdminSandboxUsage).toHaveBeenLastCalledWith({ query: expect.objectContaining({ groupBy: 'consumer', format: 'csv' }), responseType: 'text' })
    expect(createObjectURL).toHaveBeenCalledTimes(1)
    expect(click).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('shows a server error', async () => {
    getAdminSandboxUsage.mockResolvedValue({
      data: undefined,
      error: { type: 'urn:x', title: 'invalid_argument', status: 400, instance: 'urn:x', requestId: 'req-u', retryable: false, diagnosticCode: 'invalid_argument', detail: 'window exceeds 366 days' },
    })
    const wrapper = mount(UsageAdminView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.text()).toContain('window exceeds 366 days')
    wrapper.unmount()
  })
})

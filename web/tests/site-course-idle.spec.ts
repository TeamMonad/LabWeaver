import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import SiteSettingsView from '@/views/supervisor/SiteSettingsView.vue'

const sdk = vi.hoisted(() => ({ getSiteSettings: vi.fn(), updateSiteSettings: vi.fn() }))
vi.mock('@labweaver/client-sdk', async original => ({ ...await original<typeof Sdk>(), ...sdk }))
vi.mock('@/composables/useAccount', () => ({ useSite: () => ({ load: vi.fn() }) }))
const site = { siteName: '测试站点', teacherClaimValues: ['teaching staff'], footerContact: '', courseIdleSeconds: 1800, revision: 4 }
beforeEach(() => {
  sdk.getSiteSettings.mockResolvedValue({ data: site })
  sdk.updateSiteSettings.mockImplementation(async ({ body }) => ({ data: { ...site, ...body, revision: 5 } }))
})
afterEach(() => {
  vi.resetAllMocks()
  document.body.innerHTML = ''
})

describe('站点设置 · 课程空闲时间', () => {
  it('preserves the server setting when changing only the contact and supports disabling it explicitly', async () => {
    const wrapper = mount(SiteSettingsView, { attachTo: document.body })
    await flushPromises()
    const input = wrapper.get('[data-testid="site-course-idle"]')
    expect((input.element as HTMLInputElement).value).toBe('1800')
    await wrapper.get('[data-testid="site-contact"]').setValue('工作日联系')
    await wrapper.get('[data-testid="site-save"]').trigger('click')
    await flushPromises()
    expect(sdk.updateSiteSettings.mock.calls[0][0].body).not.toHaveProperty('courseIdleSeconds')
    expect(sdk.updateSiteSettings.mock.calls[0][0].body.teacherClaimValues).toEqual(['teaching staff'])
    expect(sdk.updateSiteSettings.mock.calls[0][0].headers['If-Match']).toBe('"4"')
    await input.setValue('0')
    await wrapper.get('[data-testid="site-save"]').trigger('click')
    await flushPromises()
    expect(sdk.updateSiteSettings.mock.calls[1][0].body.courseIdleSeconds).toBe(0)
    expect(sdk.updateSiteSettings.mock.calls[1][0].headers['If-Match']).toBe('"5"')
    expect(sdk.updateSiteSettings.mock.calls[1][0].headers['Idempotency-Key']).not.toBe(sdk.updateSiteSettings.mock.calls[0][0].headers['Idempotency-Key'])
    expect((input.element as HTMLInputElement).value).toBe('0')
    wrapper.unmount()
  })

  it.each([409, 412])('keeps the draft after HTTP %i until a deliberate reload succeeds', async (status) => {
    const latest = { ...site, revision: 11, footerContact: '其他管理员', teacherClaimValues: ['faculty'], courseIdleSeconds: 0 }
    sdk.getSiteSettings
      .mockResolvedValueOnce({ data: { ...site, logoUrl: '/logo' } })
      .mockResolvedValueOnce({ error: { status: 503, detail: '暂时无法连接', retryable: true } })
      .mockResolvedValueOnce({ data: latest })
    sdk.updateSiteSettings.mockResolvedValueOnce({ error: { status, diagnosticCode: 'conflict', detail: '更新冲突', requestId: 'req-1', retryable: true } })
    const wrapper = mount(SiteSettingsView, { attachTo: document.body })
    await flushPromises()
    const idle = wrapper.get<HTMLInputElement>('[data-testid="site-course-idle"]')
    const teachers = wrapper.get<HTMLInputElement>('[data-testid="site-teacher-values"]')
    const contact = wrapper.get<HTMLTextAreaElement>('[data-testid="site-contact"]')
    const removeLogo = wrapper.get<HTMLInputElement>('[name="removeLogo"]')
    await idle.setValue('600')
    await teachers.setValue('staff, 研究助理')
    await contact.setValue('保留本地修改')
    await removeLogo.setValue(true)
    await wrapper.get('form').trigger('submit')
    await flushPromises()

    expect(wrapper.get('[role="alert"]').text()).toContain('版本冲突')
    expect(wrapper.get('[role="alert"]').text()).toContain('req-1')
    expect(wrapper.find('.diagnostic-retry').exists()).toBe(false)
    expect(sdk.getSiteSettings).toHaveBeenCalledTimes(1)
    expect(wrapper.get<HTMLButtonElement>('[data-testid="site-save"]').element.disabled).toBe(true)
    await idle.setValue('900')
    await wrapper.get('form').trigger('submit')
    expect(sdk.updateSiteSettings).toHaveBeenCalledTimes(1)
    const reload = wrapper.get('[data-testid="site-discard-reload"]')
    await reload.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('重新加载失败')
    expect(idle.element.value).toBe('900')
    expect(teachers.element.value).toBe('staff, 研究助理')
    expect(contact.element.value).toBe('保留本地修改')
    expect(removeLogo.element.checked).toBe(true)
    expect(wrapper.get<HTMLButtonElement>('[data-testid="site-save"]').element.disabled).toBe(true)

    await reload.trigger('click')
    await flushPromises()
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
    expect(idle.element.value).toBe('0')
    expect(teachers.element.value).toBe('faculty')
    expect(contact.element.value).toBe('其他管理员')
    expect(wrapper.find('[name="removeLogo"]').exists()).toBe(false)
    await idle.setValue('600')
    await wrapper.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.updateSiteSettings).toHaveBeenCalledTimes(2)
    expect(sdk.updateSiteSettings).toHaveBeenLastCalledWith({
      headers: { 'If-Match': '"11"', 'Idempotency-Key': expect.any(String) },
      body: { siteName: site.siteName, footerContact: '其他管理员', teacherClaimValues: ['faculty'], courseIdleSeconds: 600 },
    })
    wrapper.unmount()
  })

  it('prevents unversioned writes when the settings response lacks a revision', async () => {
    sdk.getSiteSettings.mockResolvedValueOnce({ data: { ...site, revision: undefined } })
    const wrapper = mount(SiteSettingsView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[role="alert"]').text()).toContain('无法安全保存')
    expect(wrapper.find('form').exists()).toBe(false)
    await wrapper.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="site-course-idle"]').setValue('0')
    await wrapper.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.updateSiteSettings.mock.calls[0][0].headers['If-Match']).toBe('"4"')
    wrapper.unmount()
  })

  it('reuses the original write key after an uncertain response only for the same submission', async () => {
    sdk.updateSiteSettings.mockResolvedValue({ error: { status: 503, detail: '请稍后重试' } })
    const wrapper = mount(SiteSettingsView, { attachTo: document.body })
    await flushPromises()
    const form = wrapper.get('form')
    await form.trigger('submit')
    await flushPromises()
    await form.trigger('submit')
    await flushPromises()
    await wrapper.get('[data-testid="site-contact"]').setValue('联系管理员')
    await form.trigger('submit')
    await flushPromises()
    const [first, retry, changed] = sdk.updateSiteSettings.mock.calls.map(([request]) => request.headers)
    expect(retry).toEqual(first)
    expect(changed['Idempotency-Key']).not.toBe(first['Idempotency-Key'])
    expect(changed['If-Match']).toBe('"4"')
    wrapper.unmount()
  })

  it('keeps invalid edits local, focuses the field and lets the administrator correct the value', async () => {
    const wrapper = mount(SiteSettingsView, { attachTo: document.body })
    await flushPromises()
    const input = wrapper.get('[data-testid="site-course-idle"]')
    for (const invalid of ['', '599', '604801', '700.5', '1e3', '-1']) {
      await input.setValue(invalid)
      await wrapper.get('[data-testid="site-save"]').trigger('click')
      expect(input.attributes('aria-invalid')).toBe('true')
      expect(document.activeElement).toBe(input.element)
    }
    expect(sdk.updateSiteSettings).not.toHaveBeenCalled()
    for (const valid of [600, 604800]) {
      await input.setValue(String(valid))
      await wrapper.get('[data-testid="site-save"]').trigger('click')
      await flushPromises()
      expect(sdk.updateSiteSettings).toHaveBeenLastCalledWith(expect.objectContaining({ body: expect.objectContaining({ courseIdleSeconds: valid }) }))
    }
    wrapper.unmount()
  })
})

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import SiteSettingsView from '@/views/supervisor/SiteSettingsView.vue'

const sdk = vi.hoisted(() => ({ getSiteSettings: vi.fn(), updateSiteSettings: vi.fn() }))
vi.mock('@labweaver/client-sdk', async original => ({ ...await original<typeof Sdk>(), ...sdk }))
vi.mock('@/composables/useAccount', () => ({ useSite: () => ({ load: vi.fn() }) }))
const site = { siteName: '测试站点', teacherClaimValues: ['staff'], footerContact: '', courseIdleSeconds: 1800 }
beforeEach(() => {
  sdk.getSiteSettings.mockResolvedValue({ data: site })
  sdk.updateSiteSettings.mockImplementation(async ({ body }) => ({ data: { ...site, ...body } }))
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
    await input.setValue('0')
    await wrapper.get('[data-testid="site-save"]').trigger('click')
    await flushPromises()
    expect(sdk.updateSiteSettings.mock.calls[1][0].body.courseIdleSeconds).toBe(0)
    expect((input.element as HTMLInputElement).value).toBe('0')
    wrapper.unmount()
  })

  it('keeps invalid edits local, focuses the field and lets the administrator correct the value', async () => {
    const wrapper = mount(SiteSettingsView, { attachTo: document.body })
    await flushPromises()
    const input = wrapper.get('[data-testid="site-course-idle"]')
    for (const invalid of ['599', '604801', '700.5', '1e3', '-1']) {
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

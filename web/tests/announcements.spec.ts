import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import AnnouncementBanner from '@/components/layout/AnnouncementBanner.vue'
import AnnouncementsView from '@/views/supervisor/AnnouncementsView.vue'

const sdk = vi.hoisted(() => ({
  listCurrentAnnouncements: vi.fn(),
  listAnnouncements: vi.fn(),
  withdrawAnnouncement: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))

const ok = <T>(data: T) => ({ data, error: undefined })
const announcement = {
  id: '0198f3a4-0000-7000-8000-0000000000a1',
  title: '机房维护',
  body: '周六停机',
  startsAt: '2026-11-24T00:00:00Z',
  endsAt: '2099-11-25T00:00:00Z',
  disruptive: true,
  emergencyReason: '电源故障',
  createdAt: '2026-11-23T00:00:00Z',
  createdBy: 'admin',
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  document.body.innerHTML = ''
})

describe('announcement banner', () => {
  it('disappears after the administrator withdraws the announcement, without a reload', async () => {
    sdk.listCurrentAnnouncements.mockResolvedValueOnce(ok([announcement])).mockResolvedValue(ok([]))
    sdk.listAnnouncements.mockResolvedValueOnce(ok({ items: [announcement], nextCursor: null }))
      .mockResolvedValue(ok({ items: [{ ...announcement, withdrawnAt: '2026-11-24T01:00:00Z' }], nextCursor: null }))
    sdk.withdrawAnnouncement.mockResolvedValue(ok({ ...announcement, withdrawnAt: '2026-11-24T01:00:00Z' }))
    const banner = mount(AnnouncementBanner, { attachTo: document.body })
    const page = mount(AnnouncementsView, { attachTo: document.body })
    await flushPromises()
    expect(banner.text()).toContain('机房维护')

    await page.get('button.text-button.error').trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find((button) => button.textContent?.trim() === '撤回')?.click()
    await flushPromises()

    expect(sdk.withdrawAnnouncement).toHaveBeenCalledWith(expect.objectContaining({ path: { id: announcement.id } }))
    expect(banner.find('[data-testid="announcement-banners"]').exists()).toBe(false)
    expect(page.text()).toContain('已撤回')
    banner.unmount()
    page.unmount()
  })

  it('marks maintenance announced before it starts as not started, and not one already running', async () => {
    const upcoming = { ...announcement, id: '0198f3a4-0000-7000-8000-0000000000a2', startsAt: '2099-11-24T00:00:00Z' }
    sdk.listCurrentAnnouncements.mockResolvedValue(ok([upcoming, announcement]))
    const banner = mount(AnnouncementBanner, { attachTo: document.body })
    await flushPromises()

    expect(banner.get(`[data-testid="announcement-pending-${upcoming.id}"]`).text()).toMatch(/^未开始，将于 .+ 开始$/)
    expect(banner.find(`[data-testid="announcement-pending-${announcement.id}"]`).exists()).toBe(false)
    banner.unmount()
  })
})

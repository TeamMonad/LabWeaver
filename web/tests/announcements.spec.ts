import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { defineComponent, h } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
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
  vi.useRealTimers()
  setVisibility('visible')
  sessionStorage.clear()
  document.body.innerHTML = ''
})

function setVisibility(state: DocumentVisibilityState) {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
  document.dispatchEvent(new Event('visibilitychange'))
}

/** Mounts the banner the way the shell does: inside the router, on `/sandboxes`. */
async function mountBanner() {
  const Page = defineComponent({ render: () => h('div') })
  const router = createRouter({ history: createMemoryHistory(), routes: [{ path: '/sandboxes', component: Page }, { path: '/tasks', component: Page }] })
  await router.push('/sandboxes')
  await router.isReady()
  const banner = mount(AnnouncementBanner, { attachTo: document.body, global: { plugins: [router] } })
  await flushPromises()
  return { banner, router }
}

describe('announcement banner', () => {
  it('disappears after the administrator withdraws the announcement, without a reload', async () => {
    sdk.listCurrentAnnouncements.mockResolvedValueOnce(ok([announcement])).mockResolvedValue(ok([]))
    sdk.listAnnouncements.mockResolvedValueOnce(ok({ items: [announcement], nextCursor: null }))
      .mockResolvedValue(ok({ items: [{ ...announcement, withdrawnAt: '2026-11-24T01:00:00Z' }], nextCursor: null }))
    sdk.withdrawAnnouncement.mockResolvedValue(ok({ ...announcement, withdrawnAt: '2026-11-24T01:00:00Z' }))
    const { banner } = await mountBanner()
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
    const { banner } = await mountBanner()
    await flushPromises()

    expect(banner.get(`[data-testid="announcement-pending-${upcoming.id}"]`).text()).toMatch(/^未开始，将于 .+ 开始$/)
    expect(banner.find(`[data-testid="announcement-pending-${announcement.id}"]`).exists()).toBe(false)
    banner.unmount()
  })

  it('drops an announcement withdrawn in another session within 60 seconds while the tab is visible', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    sdk.listCurrentAnnouncements.mockResolvedValueOnce(ok([announcement])).mockResolvedValue(ok([]))
    const { banner } = await mountBanner()
    expect(banner.text()).toContain('机房维护')

    await vi.advanceTimersByTimeAsync(59_000)
    expect(sdk.listCurrentAnnouncements).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1_000)
    await flushPromises()
    expect(sdk.listCurrentAnnouncements).toHaveBeenCalledTimes(2)
    expect(banner.find('[data-testid="announcement-banners"]').exists()).toBe(false)
    banner.unmount()
  })

  it('pauses polling while the tab is hidden and reads once when it is shown again', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    sdk.listCurrentAnnouncements.mockResolvedValueOnce(ok([announcement])).mockResolvedValue(ok([]))
    const { banner } = await mountBanner()

    setVisibility('hidden')
    await vi.advanceTimersByTimeAsync(180_000)
    expect(sdk.listCurrentAnnouncements).toHaveBeenCalledTimes(1)
    expect(banner.text()).toContain('机房维护')

    setVisibility('visible')
    await flushPromises()
    expect(sdk.listCurrentAnnouncements).toHaveBeenCalledTimes(2)
    expect(banner.find('[data-testid="announcement-banners"]').exists()).toBe(false)
    banner.unmount()
  })

  it('re-reads the announcements on in-app navigation', async () => {
    sdk.listCurrentAnnouncements.mockResolvedValueOnce(ok([announcement])).mockResolvedValue(ok([]))
    const { banner, router } = await mountBanner()
    expect(banner.text()).toContain('机房维护')

    await router.push('/tasks')
    await flushPromises()
    expect(sdk.listCurrentAnnouncements).toHaveBeenCalledTimes(2)
    expect(banner.find('[data-testid="announcement-banners"]').exists()).toBe(false)
    banner.unmount()
  })

  it('drops the not-started label when the announced start passes, without a reload', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'], now: Date.parse('2026-12-01T08:00:00Z') })
    const upcoming = { ...announcement, startsAt: '2026-12-01T08:00:30Z' }
    sdk.listCurrentAnnouncements.mockResolvedValue(ok([upcoming]))
    const { banner } = await mountBanner()
    const pending = `[data-testid="announcement-pending-${upcoming.id}"]`
    expect(banner.find(pending).exists()).toBe(true)

    await vi.advanceTimersByTimeAsync(29_000)
    expect(banner.find(pending).exists()).toBe(true)
    await vi.advanceTimersByTimeAsync(1_000)
    expect(banner.find(pending).exists()).toBe(false)
    expect(banner.text()).toContain('机房维护')
    expect(sdk.listCurrentAnnouncements).toHaveBeenCalledTimes(1)
    banner.unmount()
  })
})

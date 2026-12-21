import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, RouterLinkStub } from '@vue/test-utils'
import DownloadsView from '@/views/DownloadsView.vue'
import { loadDownloadManifest } from '@/utils/downloads'

vi.mock('@/utils/downloads', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/utils/downloads')>()
  return { ...actual, loadDownloadManifest: vi.fn() }
})
const load = vi.mocked(loadDownloadManifest)

const manifest = { file: 'labweaver-cli-0.2.0.tgz', sha256: 'a'.repeat(64), version: '0.2.0' }

describe('DownloadsView', () => {
  afterEach(() => { load.mockReset() })
  it('shows the install command for the packaged version', async () => {
    load.mockResolvedValue(manifest)
    const wrapper = mount(DownloadsView, { global: { stubs: { RouterLink: RouterLinkStub } } })
    expect(wrapper.find('[data-testid="downloads-loading"]').exists()).toBe(true)
    await flushPromises()
    expect(wrapper.find('[data-testid="downloads-install-command"]').text()).toContain('/downloads/labweaver-cli-0.2.0.tgz')
    expect(wrapper.find('[data-testid="downloads-sha256"]').text()).toBe('a'.repeat(64))
    expect(wrapper.text()).toContain('当前版本 0.2.0')
  })
  it('explains a missing manifest and retries', async () => {
    load.mockRejectedValueOnce(new Error('下载清单返回 HTTP 404')).mockResolvedValueOnce(manifest)
    const wrapper = mount(DownloadsView, { global: { stubs: { RouterLink: RouterLinkStub } } })
    await flushPromises()
    const error = wrapper.find('[data-testid="downloads-error"]')
    expect(error.text()).toContain('HTTP 404')
    await error.find('button').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="downloads-ready"]').exists()).toBe(true)
  })
})

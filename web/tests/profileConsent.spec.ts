import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import ProfileView from '@/views/account/ProfileView.vue'

const sdk = vi.hoisted(() => ({ getMe: vi.fn() }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))

const me = (consent: { accepted: boolean; terms: number | null; privacy: number | null }) => ({
  data: { issuer: 'i', subject: 's', username: '2024001', displayName: '张三', roles: [], organizations: [], consent: { accountStatus: 'active', ...consent } },
  error: undefined,
})

afterEach(() => {
  sdk.getMe.mockReset()
})

describe('profile consent', () => {
  it('says nothing is published instead of claiming agreement', async () => {
    sdk.getMe.mockResolvedValue(me({ accepted: true, terms: null, privacy: null }))
    const wrapper = mount(ProfileView)
    await flushPromises()

    const consent = wrapper.get('[data-testid="profile-consent"]')
    expect(consent.text()).toContain('尚未发布使用规范')
    expect(consent.text()).not.toContain('已同意当前版本')
    wrapper.unmount()
  })

  it('names the accepted versions once something is published', async () => {
    sdk.getMe.mockResolvedValue(me({ accepted: true, terms: 3, privacy: null }))
    const wrapper = mount(ProfileView)
    await flushPromises()

    const consent = wrapper.get('[data-testid="profile-consent"]')
    expect(consent.text()).toContain('已同意当前版本。')
    expect(consent.text()).toContain('使用规范第 3 版')
    wrapper.unmount()
  })
})

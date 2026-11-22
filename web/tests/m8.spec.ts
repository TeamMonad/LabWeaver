import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { ref } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import type * as Sdk from '@labweaver/client-sdk'
import { chapters } from 'virtual:labweaver-manual'
import { consentRequired, isConsentRefusal, reportConsentRequired } from '@/api/consent'
import { DIAGNOSTIC_HELP } from '@/types/async'
import ConsentDialog from '@/components/layout/ConsentDialog.vue'
import NotificationBell from '@/components/layout/NotificationBell.vue'
import AccountsAdminView from '@/views/supervisor/AccountsAdminView.vue'
import ProjectAdminView from '@/views/supervisor/ProjectAdminView.vue'
import SshKeysView from '@/views/account/SshKeysView.vue'
import TokensView from '@/views/account/TokensView.vue'
import HelpView from '@/views/HelpView.vue'
import { resetProjectCatalog } from './projectCatalog'

const sdk = vi.hoisted(() => ({
  getMe: vi.fn(),
  getCurrentPolicies: vi.fn(),
  acceptPolicies: vi.fn(),
  listNotifications: vi.fn(),
  listAccounts: vi.fn(),
  importAccounts: vi.fn(),
  listSshKeys: vi.fn(),
  addSshKey: vi.fn(),
  deleteSshKey: vi.fn(),
  listPersonalTokens: vi.fn(),
  revealPersonalToken: vi.fn(),
  listPlatformProjects: vi.fn(),
  listPlatformMembers: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))
vi.mock('@/composables/useAuth', () => ({
  useAuth: () => ({ isAuthenticated: ref(true), logout: vi.fn() }),
  getOidcAccessToken: vi.fn(),
}))

const ok = <T>(data: T) => ({ data, error: undefined })
const ID = '0198f3a4-0000-7000-8000-0000000000e1'

function memoryRouter(path: string, component: object) {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/help/:chapter', component },
      { path: '/account/tokens', component },
      { path: '/:pathMatch(.*)*', component: { template: '<div />' } },
    ],
  })
  void router.push(path)
  return router
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  consentRequired.value = false
  vi.useRealTimers()
  document.body.innerHTML = ''
})

describe('consent', () => {
  it('recognises a 403 consent_required refusal only', () => {
    expect(isConsentRefusal(403, { diagnosticCode: 'consent_required' })).toBe(true)
    expect(isConsentRefusal(403, { diagnosticCode: 'forbidden' })).toBe(false)
    expect(isConsentRefusal(401, { diagnosticCode: 'consent_required' })).toBe(false)
  })

  it('opens on a consent refusal, shows the documents and closes after acceptance', async () => {
    sdk.getMe.mockResolvedValue(ok({ issuer: 'i', subject: 's', roles: [], organizations: [], consent: { accepted: true } }))
    sdk.getCurrentPolicies.mockResolvedValue(ok({
      consent: { accepted: false },
      terms: { kind: 'terms', version: 3, body: '使用规范全文', publishedAt: '2026-11-01T00:00:00Z', publishedBy: 'admin' },
      privacy: null,
    }))
    sdk.acceptPolicies.mockResolvedValue(ok({ accepted: true, terms: 3 }))
    const wrapper = mount(ConsentDialog, { attachTo: document.body })
    await flushPromises()
    expect(document.querySelector('[data-testid="consent-dialog"]')).toBeNull()

    reportConsentRequired()
    await flushPromises()
    expect(document.body.textContent).toContain('使用规范全文')
    ;(document.querySelector('[data-testid="consent-accept"]') as HTMLButtonElement).click()
    await flushPromises()

    expect(sdk.acceptPolicies).toHaveBeenCalledWith(expect.objectContaining({ body: { terms: 3, privacy: null } }))
    expect(consentRequired.value).toBe(false)
    wrapper.unmount()
  })
})

describe('notification bell', () => {
  it('reads the unread count at once and every 60 seconds', async () => {
    vi.useFakeTimers()
    sdk.listNotifications.mockResolvedValueOnce(ok({ items: [], unreadCount: 2 })).mockResolvedValue(ok({ items: [], unreadCount: 5 }))
    const wrapper = mount(NotificationBell, { global: { stubs: { RouterLink: { template: '<a><slot /></a>' } } } })
    await flushPromises()
    expect(sdk.listNotifications).toHaveBeenCalledTimes(1)
    expect(sdk.listNotifications).toHaveBeenCalledWith({ query: { unread: true, limit: 1 } })
    expect(wrapper.get('[data-testid="notification-bell-count"]').text()).toBe('2')

    await vi.advanceTimersByTimeAsync(59_000)
    expect(sdk.listNotifications).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1_000)
    await flushPromises()
    expect(sdk.listNotifications).toHaveBeenCalledTimes(2)
    expect(wrapper.get('[data-testid="notification-bell-count"]').text()).toBe('5')
    wrapper.unmount()
  })
})

describe('account CSV import', () => {
  it('shows the per-row results of an import', async () => {
    sdk.listAccounts.mockResolvedValue(ok({ items: [], nextCursor: null }))
    sdk.importAccounts.mockResolvedValue(ok({
      rows: [
        { row: 1, username: '2024001', status: 'accepted', accountId: ID },
        { row: 2, username: '2024002', status: 'accepted', accountId: ID.replace('e1', 'e2') },
        { row: 3, username: 'dup', status: 'rejected', diagnosticCode: 'conflict', detail: 'Username already exists' },
      ],
      operationId: null,
      statusUrl: null,
    }))
    const wrapper = mount(AccountsAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="account-csv"]').setValue('2024001,张三,,student\n2024002,李四,,student\ndup,王五,,student')
    await wrapper.get('[data-testid="account-csv-submit"]').trigger('click')
    await flushPromises()

    expect(sdk.importAccounts).toHaveBeenCalledWith(expect.objectContaining({ body: { csv: expect.stringContaining('2024002') } }))
    const results = wrapper.get('[data-testid="csv-results"]')
    expect(results.get('[data-testid="csv-results-summary"]').text()).toContain('受理 2 行，拒绝 1 行')
    expect(results.findAll('tbody tr')).toHaveLength(3)
    expect(results.text()).toContain('与已有账号冲突：Username already exists')
    wrapper.unmount()
  })
})

describe('SSH keys', () => {
  it('rejects an unsupported key in the page, shows the server reason and deletes a key', async () => {
    const key = { id: ID, algorithm: 'ssh-ed25519', comment: 'laptop', createdAt: '2026-11-01T00:00:00Z', fingerprint: 'SHA256:abc', publicKey: 'ssh-ed25519 AAAA laptop' }
    sdk.listSshKeys.mockResolvedValue(ok([key]))
    const wrapper = mount(SshKeysView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="ssh-key-input"]').setValue('ssh-dss AAAAB3NzaC1kc3M= old')
    await wrapper.get('form').trigger('submit')
    expect(wrapper.get('[data-testid="ssh-key-error"]').text()).toContain('不支持的公钥类型')
    expect(sdk.addSshKey).not.toHaveBeenCalled()

    sdk.addSshKey.mockResolvedValue({ data: undefined, error: { status: 422, retryable: false, diagnosticCode: 'ssh_key_invalid', detail: 'RSA keys need at least 3072 bits' } })
    await wrapper.get('[data-testid="ssh-key-input"]').setValue('ssh-rsa AAAAB3NzaC1yc2E= small')
    await wrapper.get('form').trigger('submit')
    await flushPromises()
    const failure = wrapper.get('[data-testid="ssh-key-failure"]')
    expect(failure.text()).toContain('SSH 公钥无效或类型不受支持。（RSA keys need at least 3072 bits）')
    expect(failure.get('.diagnostic-help').attributes('href')).toBe('/help/student#ssh_key_invalid')

    sdk.deleteSshKey.mockResolvedValue(ok({ deleted: true, id: ID }))
    await wrapper.get(`[data-testid="ssh-key-delete-${ID}"]`).trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除').at(-1)?.click()
    await flushPromises()
    expect(sdk.deleteSshKey).toHaveBeenCalledWith(expect.objectContaining({ path: { id: ID } }))
    wrapper.unmount()
  })
})

describe('access tokens', () => {
  it('reveals a new token once after the grant and leaves the address', async () => {
    sdk.listPersonalTokens.mockResolvedValue(ok({ items: [] }))
    sdk.revealPersonalToken.mockResolvedValue(ok({ id: ID, token: 'lwpat_secret' }))
    const router = memoryRouter(`/account/tokens?created=${ID}`, TokensView)
    await router.isReady()
    const wrapper = mount({ template: '<RouterView />' }, { global: { plugins: [router] }, attachTo: document.body })
    await flushPromises()

    expect(sdk.revealPersonalToken).toHaveBeenCalledTimes(1)
    expect(sdk.revealPersonalToken).toHaveBeenCalledWith(expect.objectContaining({ path: { tokenId: ID } }))
    expect(wrapper.get('[data-testid="token-secret-value"]').text()).toBe('lwpat_secret')
    expect(router.currentRoute.value.query).toEqual({})
    wrapper.unmount()
  })
})

describe('project page for an organization administrator', () => {
  beforeEach(() => {
    resetProjectCatalog()
  })

  it('marks the project and hides member and delete actions', async () => {
    sdk.getMe.mockResolvedValue(ok({ issuer: 'i', subject: 's', roles: [], organizations: [], consent: { accepted: true } }))
    sdk.listPlatformProjects.mockResolvedValue(ok({
      items: [{ id: ID, name: '学院项目', billingProjectId: ID, effectiveRole: 'org_admin', access: { role: 'org_admin', viaOrganizationAdmin: true }, revision: 1, createdAt: '', updatedAt: '', dnsLabel: 'x', hidden: false }],
      nextCursor: null,
    }))
    sdk.listPlatformMembers.mockResolvedValue(ok({ items: [{ issuer: 'i', subjectId: 'owner-1', role: 'owner' }], nextCursor: null }))
    const wrapper = mount(ProjectAdminView, { attachTo: document.body, global: { stubs: { ProjectLimitsPanel: true, RouterLink: true } } })
    await flushPromises()
    expect(wrapper.get('[data-testid="project-via-org-admin"]').text()).toBe('经组织管理员授权')
    await wrapper.get('.project-item').trigger('click')
    await flushPromises()

    expect(wrapper.find('[data-testid="project-delete"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="member-search"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="member-remove-owner-1"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-tab-audit"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('owner（所有者）')
    wrapper.unmount()
  })
})

describe('manual', () => {
  it('renders a chapter at /help/:chapter with stable anchors', async () => {
    const router = memoryRouter('/help/student#consent_required', HelpView)
    await router.isReady()
    const wrapper = mount({ template: '<RouterView />' }, { global: { plugins: [router] }, attachTo: document.body })
    await flushPromises()

    const anchor = wrapper.get('[data-testid="help-article"]').find('#consent_required')
    expect(anchor.exists()).toBe(true)
    expect(anchor.text()).toBe('使用规范与个人信息说明')
    wrapper.unmount()
  })

  it('has a section for every diagnostic help link', () => {
    for (const link of Object.values(DIAGNOSTIC_HELP)) {
      const [, chapter, anchor] = /^\/help\/([a-z]+)#(.+)$/.exec(link) ?? []
      expect(chapters.find((item) => item.id === chapter)?.headings.map((heading) => heading.id)).toContain(anchor)
    }
  })
})

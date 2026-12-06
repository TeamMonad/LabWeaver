import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import AccountsAdminView from '@/views/supervisor/AccountsAdminView.vue'

const sdk = vi.hoisted(() => ({
  listAccounts: vi.fn(),
  createAccount: vi.fn(),
  updateAccount: vi.fn(),
  enableAccount: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))

const ok = <T>(data: T) => ({ data, error: undefined })
const ID = '0198f3a4-0000-7000-8000-0000000000e1'
const account = {
  id: ID,
  username: '2024001',
  displayName: '张三',
  email: null,
  status: 'active',
  teacher: false,
  revision: 3,
  issuer: 'https://id.example.edu/realms/labweaver',
  subject: 'kc-2024001',
  createdAt: '2026-11-01T00:00:00Z',
  createdBy: 'admin',
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  document.body.innerHTML = ''
})

describe('accounts page outcome', () => {
  it('clears an earlier error when the next action succeeds', async () => {
    sdk.listAccounts.mockResolvedValue(ok({ items: [account], nextCursor: null }))
    sdk.createAccount.mockResolvedValue({ data: undefined, error: { status: 409, retryable: false, diagnosticCode: 'conflict', detail: 'The username already has an account' } })
    sdk.updateAccount.mockResolvedValue(ok({ ...account, teacher: true, revision: 4 }))
    const wrapper = mount(AccountsAdminView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="account-username"]').setValue('2024001')
    await wrapper.get('[data-testid="account-display-name"]').setValue('张三')
    await wrapper.get('form:has([data-testid="account-create"])').trigger('submit')
    await flushPromises()
    expect(wrapper.get('[data-testid="account-create-failure"]').text()).toContain('The username already has an account')

    await wrapper.get('[data-testid="account-teacher-2024001"]').trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find((button) => button.textContent?.trim() === '设为教师')?.click()
    await flushPromises()

    expect(wrapper.get('[data-testid="account-action-notice"]').text()).toContain('已设为教师')
    expect(wrapper.find('[data-testid="account-create-failure"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('explains an enable refused while the disable is still ending sessions, and retries it on request', async () => {
    sdk.listAccounts.mockResolvedValue(ok({ items: [{ ...account, status: 'disabled', disabledAt: '2026-12-01T00:00:00Z' }], nextCursor: null }))
    sdk.enableAccount
      .mockResolvedValueOnce({ data: undefined, error: { status: 409, retryable: false, diagnosticCode: 'account_disabling', requestId: 'req-enable', detail: 'The account is still being disabled and its sessions have not been ended yet; retry in a moment' } })
      .mockResolvedValue(ok({ operationId: 'op-1', statusUrl: '/api/v1/admin/operations/op-1' }))
    const wrapper = mount(AccountsAdminView, { attachTo: document.body, global: { stubs: { OperationTracker: true } } })
    await flushPromises()

    await wrapper.findAll('button').find((button) => button.text() === '启用')!.trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find((button) => button.textContent?.trim() === '启用')?.click()
    await flushPromises()

    const failure = wrapper.get('[data-testid="account-action-failure"]')
    expect(failure.get('.diagnostic-message').text()).toBe('账号仍在停用中，会话尚未全部结束，请稍后重试。')
    expect(failure.get('.diagnostic-next-step').text()).toContain('点击“重试”即可启用')
    expect(failure.get('.diagnostic-help').attributes('href')).toBe('/help/admin#account_disabling')
    expect(failure.get('.diagnostic-code').text()).toBe('account_disabling')
    expect(failure.get('.diagnostic-request-id').text()).toBe('req-enable')

    await failure.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(sdk.enableAccount).toHaveBeenCalledTimes(2)
    expect(sdk.enableAccount).toHaveBeenLastCalledWith(expect.objectContaining({ path: { id: ID } }))
    expect(wrapper.find('[data-testid="account-action-failure"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('keeps the generic conflict for any other refused enable, even with the same wording', async () => {
    sdk.listAccounts.mockResolvedValue(ok({ items: [{ ...account, status: 'disabled', disabledAt: '2026-12-01T00:00:00Z' }], nextCursor: null }))
    sdk.enableAccount.mockResolvedValue({ data: undefined, error: { status: 409, retryable: false, diagnosticCode: 'conflict', detail: 'The account is still being disabled and its sessions have not been ended yet; retry in a moment' } })
    const wrapper = mount(AccountsAdminView, { attachTo: document.body })
    await flushPromises()

    await wrapper.findAll('button').find((button) => button.text() === '启用')!.trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find((button) => button.textContent?.trim() === '启用')?.click()
    await flushPromises()

    const failure = wrapper.get('[data-testid="account-action-failure"]')
    expect(failure.text()).toContain('对象已被其他操作修改或仍被使用。')
    expect(failure.text()).not.toContain('账号仍在停用中')
    expect(failure.find('.diagnostic-retry').exists()).toBe(false)
    wrapper.unmount()
  })
})

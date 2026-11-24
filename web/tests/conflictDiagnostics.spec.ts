import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import AccountsAdminView from '@/views/supervisor/AccountsAdminView.vue'
import OrganizationsAdminView from '@/views/supervisor/OrganizationsAdminView.vue'
import SshKeysView from '@/views/account/SshKeysView.vue'

const sdk = vi.hoisted(() => ({
  listAccounts: vi.fn(),
  createAccount: vi.fn(),
  importAccounts: vi.fn(),
  listSshKeys: vi.fn(),
  addSshKey: vi.fn(),
  listOrganizations: vi.fn(),
  listAssignmentRules: vi.fn(),
  createAssignmentRule: vi.fn(),
  deleteOrganization: vi.fn(),
  listOrganizationMembers: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))

const ok = <T>(data: T) => ({ data, error: undefined })
const conflict = (diagnosticCode: string, detail: string, violations: { field: string; message: string }[]) => ({
  data: undefined,
  error: { status: 409, retryable: false, diagnosticCode, detail, violations },
})
const COLLEGE = '0198f3a4-0000-7000-8000-0000000000c1'
const GROUP = '0198f3a4-0000-7000-8000-0000000000c2'
const OTHER = '0198f3a4-0000-7000-8000-0000000000c3'
const PROJECT = '0198f3a4-0000-7000-8000-0000000000d1'
const organization = (id: string, name: string, parentId: string | null) => ({ id, name, kind: parentId ? 'group' : 'college', parentId, revision: 1, createdAt: '', updatedAt: '' })

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  document.body.innerHTML = ''
})

describe('username_taken', () => {
  it('explains a taken username next to the username field with the manual link', async () => {
    sdk.listAccounts.mockResolvedValue(ok({ items: [], nextCursor: null }))
    sdk.createAccount.mockResolvedValue(conflict('username_taken', 'The username already has an account', [{ field: 'username', message: '2024001' }]))
    const wrapper = mount(AccountsAdminView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="account-username"]').setValue('2024001')
    await wrapper.get('[data-testid="account-display-name"]').setValue('张三')
    await wrapper.get('form:has([data-testid="account-create"])').trigger('submit')
    await flushPromises()

    const failure = wrapper.get('[data-testid="account-username-taken"]')
    expect(failure.text()).toContain('该学号或工号已有账号。')
    expect(failure.text()).toContain('点击“启用”恢复')
    expect(failure.text()).not.toContain('数据已被其他操作更新')
    expect(failure.get('.diagnostic-help').attributes('href')).toBe('/help/admin#username_taken')
    expect(wrapper.get('[data-testid="account-username"]').attributes('aria-invalid')).toBe('true')
    expect(wrapper.find('[data-testid="account-create-failure"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('names the reason on the rejected CSV row and links the manual', async () => {
    sdk.listAccounts.mockResolvedValue(ok({ items: [], nextCursor: null }))
    sdk.importAccounts.mockResolvedValue(ok({
      rows: [
        { row: 1, username: '2024001', status: 'accepted', accountId: PROJECT },
        { row: 2, username: '2024001', status: 'rejected', diagnosticCode: 'username_taken', detail: 'Duplicate username; row 1 already uses it' },
      ],
      operationId: null,
      statusUrl: null,
    }))
    const wrapper = mount(AccountsAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="account-csv"]').setValue('2024001,张三,,student\n2024001,李四,,student')
    await wrapper.get('[data-testid="account-csv-submit"]').trigger('click')
    await flushPromises()

    const row = wrapper.findAll('[data-testid="csv-results"] tbody tr')[1]
    expect(row.text()).toContain('学号或工号已有账号：Duplicate username; row 1 already uses it')
    expect(row.get('[data-testid="csv-help-2"]').attributes('href')).toBe('/help/admin#username_taken')
    wrapper.unmount()
  })
})

describe('ssh_key_duplicate', () => {
  it('explains a key that is already registered under the input', async () => {
    sdk.listSshKeys.mockResolvedValue(ok([]))
    sdk.addSshKey.mockResolvedValue(conflict('ssh_key_duplicate', 'This SSH key is already registered', [{ field: 'publicKey', message: 'SHA256:abc' }]))
    const wrapper = mount(SshKeysView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="ssh-key-input"]').setValue('ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOv laptop')
    await wrapper.get('form').trigger('submit')
    await flushPromises()

    const failure = wrapper.get('[data-testid="ssh-key-failure"]')
    expect(failure.text()).toContain('你已经登记过这把 SSH 公钥。')
    expect(failure.text()).toContain('无需再次添加')
    expect(failure.get('.diagnostic-help').attributes('href')).toBe('/help/student#ssh_key_duplicate')
    expect(wrapper.get('[data-testid="ssh-key-input"]').attributes('aria-invalid')).toBe('true')
    wrapper.unmount()
  })
})

describe('organization conflicts', () => {
  async function mountOrganizations() {
    sdk.listOrganizations.mockResolvedValue(ok({
      items: [organization(COLLEGE, '计算机学院', null), organization(GROUP, '网络课题组', COLLEGE), organization(OTHER, '数学学院', null)],
      nextCursor: null,
    }))
    sdk.listOrganizationMembers.mockResolvedValue(ok({ items: [], nextCursor: null }))
    sdk.listAssignmentRules.mockResolvedValue(ok([]))
    const wrapper = mount(OrganizationsAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('.org-item').find((item) => item.text().includes('计算机学院'))?.trigger('click')
    await flushPromises()
    return wrapper
  }

  it('shows a duplicate department rule under the rule input with the owning organization', async () => {
    sdk.createAssignmentRule.mockResolvedValue(conflict('org_rule_duplicate', 'This department value is already assigned to an organization', [{ field: 'value', message: OTHER }]))
    const wrapper = await mountOrganizations()
    await wrapper.findAll('[role="tab"]').find((tab) => tab.text() === '自动加入规则')?.trigger('click')
    await flushPromises()

    await wrapper.get('[data-testid="org-rule-value"]').setValue('math')
    await wrapper.get('form:has([data-testid="org-rule-value"])').trigger('submit')
    await flushPromises()

    const failure = wrapper.get('[data-testid="org-rule-failure"]')
    expect(failure.text()).toContain('这个 department 值已经是「数学学院」的自动加入规则。')
    expect(failure.text()).toContain('请先在已有该规则的组织中删除它')
    expect(failure.get('.diagnostic-help').attributes('href')).toBe('/help/admin#org_rule_duplicate')
    expect(wrapper.get('[data-testid="org-rule-value"]').attributes('aria-invalid')).toBe('true')
    expect(wrapper.find('[data-testid="org-outcome"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('lists the groups and projects that keep an organization from being deleted', async () => {
    sdk.deleteOrganization.mockResolvedValue(conflict('organization_not_empty', 'Organization still has groups or projects', [
      { field: 'projectReference', message: `supervisor organization ${GROUP}` },
      { field: 'projectReference', message: `supervisor project ${PROJECT}` },
    ]))
    const wrapper = await mountOrganizations()
    await wrapper.findAll('button').find((button) => button.text() === '删除组织')?.trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find((button) => button.textContent?.trim() === '删除')?.click()
    await flushPromises()

    const outcome = wrapper.get('[data-testid="org-outcome"]')
    expect(outcome.text()).toContain('组织仍有下级组织或项目，没有删除。')
    expect(outcome.get('.diagnostic-help').attributes('href')).toBe('/help/admin#organization_not_empty')
    expect(wrapper.get('[data-testid="org-reference-organization"]').text()).toContain('下级组织「网络课题组」')
    expect(wrapper.get('[data-testid="org-reference-project"]').text()).toContain('项目')
    wrapper.unmount()
  })
})

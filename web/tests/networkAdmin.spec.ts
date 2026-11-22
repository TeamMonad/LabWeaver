import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { EgressPolicy } from '@labweaver/client-sdk'
import NetworkAdminView from '@/views/supervisor/NetworkAdminView.vue'
import { cidrError, parsePorts, policyPatch, validFqdn } from '@/utils/egress'

const listEgressPolicies = vi.hoisted(() => vi.fn())
const createEgressPolicy = vi.hoisted(() => vi.fn())
const updateEgressPolicy = vi.hoisted(() => vi.fn())
const deleteEgressPolicy = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, listEgressPolicies, createEgressPolicy, updateEgressPolicy, deleteEgressPolicy }
})

const allowlist: EgressPolicy = {
  name: 'pypi-only',
  description: 'PyPI',
  mode: 'allowlist',
  tcpPorts: [],
  rules: [{ fqdn: 'pypi.org', ports: [443] }],
  revision: 3,
  affectedResources: 5,
  updatedAt: '2026-11-13T08:00:00.000Z',
}

function bodyButton(text: string) {
  return [...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === text).at(-1)
}

function problem(status: number, diagnosticCode: string, detail: string, violations: { field: string; code: string; message: string }[] = []) {
  return { type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-3', retryable: false, diagnosticCode, detail, violations }
}

afterEach(() => {
  for (const mock of [listEgressPolicies, createEgressPolicy, updateEgressPolicy, deleteEgressPolicy]) mock.mockReset()
  document.body.innerHTML = ''
})

describe('egress helpers', () => {
  it('checks FQDN, CIDR and port inputs like the server', () => {
    expect(validFqdn('pypi.org')).toBe(true)
    expect(validFqdn('*.github.com')).toBe(true)
    expect(validFqdn('PyPI.org')).toBe(false)
    expect(validFqdn('localhost')).toBe(false)
    expect(cidrError('151.101.0.0/16')).toBeNull()
    expect(cidrError('151.101.0.1/16')).toContain('网络号')
    expect(cidrError('10.1.0.0/16')).toContain('公网')
    expect(cidrError('1.2.3/8')).toContain('IPv4 CIDR')
    expect(parsePorts('443, 80 443')).toEqual([80, 443])
    expect(parsePorts('0')).toContain('1–65535')
    expect(parsePorts('')).toContain('至少')
  })

  it('patches only changed fields', () => {
    expect(policyPatch(allowlist, { description: 'PyPI', mode: 'allowlist', tcpPorts: [], rules: [{ fqdn: 'pypi.org', ports: [443] }] })).toEqual({})
    expect(policyPatch(allowlist, { description: 'PyPI', mode: 'allowlist', tcpPorts: [], rules: [{ fqdn: 'pypi.org', ports: [443] }, { fqdn: 'github.com', ports: [443] }] }))
      .toEqual({ rules: [{ fqdn: 'pypi.org', ports: [443] }, { fqdn: 'github.com', ports: [443] }] })
  })
})

describe('NetworkAdminView', () => {
  it('shows inline errors per rule row and sends nothing', async () => {
    listEgressPolicies.mockResolvedValue({ data: { items: [] }, error: undefined })
    const wrapper = mount(NetworkAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="policy-name"]').setValue('Bad Name')
    await wrapper.get('[data-testid="policy-mode-allowlist"]').setValue(true)
    await wrapper.get('[data-testid="rule-0-value"]').setValue('Example')
    await wrapper.get('[data-testid="rule-0-ports"]').setValue('70000')
    await wrapper.get('[data-testid="policy-submit"]').trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('名称为 1–63 个小写字母')
    expect(wrapper.get('[data-testid="rule-0-value-error"]').text()).toContain('域名须为小写')
    expect(wrapper.get('[data-testid="rule-0-ports-error"]').text()).toContain('70000')
    expect(createEgressPolicy).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('shows affected resources before a PATCH with If-Match and maps cidr_excluded to its row', async () => {
    listEgressPolicies.mockResolvedValue({ data: { items: [allowlist] }, error: undefined })
    updateEgressPolicy.mockResolvedValue({ data: undefined, error: problem(422, 'cidr_excluded', '203.0.113.0/24 overlaps a platform-excluded range') })
    const wrapper = mount(NetworkAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '修改')?.trigger('click')
    await wrapper.findAll('button').find((button) => button.text() === '添加规则')?.trigger('click')
    await flushPromises()
    // Select the CIDR kind for the second row through its form model: the custom select renders in a portal.
    const view = wrapper.vm as unknown as { form: { rules: { kind: string }[] } }
    view.form.rules[1].kind = 'cidr'
    await flushPromises()
    await wrapper.get('[data-testid="rule-1-value"]').setValue('203.0.113.0/24')
    await wrapper.get('[data-testid="rule-1-ports"]').setValue('22')
    await wrapper.get('[data-testid="policy-submit"]').trigger('click')
    await flushPromises()

    expect(document.body.textContent).toContain('当前有 5 个资源使用该策略')
    expect(updateEgressPolicy).not.toHaveBeenCalled()
    bodyButton('保存')?.click()
    await flushPromises()

    expect(updateEgressPolicy).toHaveBeenCalledWith({
      path: { name: 'pypi-only' },
      headers: { 'If-Match': '"3"' },
      body: { rules: [{ fqdn: 'pypi.org', ports: [443] }, { cidr: '203.0.113.0/24', ports: [22] }] },
    })
    expect(wrapper.get('[data-testid="rule-1-value-error"]').text()).toContain('平台保留网段')
    expect(wrapper.find('[data-testid="rule-0-value-error"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('lists the resources and profiles a 409 policy_in_use delete names', async () => {
    listEgressPolicies.mockResolvedValue({ data: { items: [allowlist] }, error: undefined })
    deleteEgressPolicy.mockResolvedValue({
      data: undefined,
      error: problem(409, 'policy_in_use', 'Egress policy is in use', [
        { field: 'resourceId', code: 'policy_in_use', message: '0198f3a4-0000-7000-8000-0000000000f2' },
        { field: 'sandboxProfile', code: 'policy_in_use', message: 'ubuntu-24.04' },
      ]),
    })
    const wrapper = mount(NetworkAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '删除')?.trigger('click')
    await flushPromises()
    bodyButton('删除')?.click()
    await flushPromises()

    expect(deleteEgressPolicy).toHaveBeenCalledWith({ path: { name: 'pypi-only' } })
    const failure = wrapper.get('[data-testid="policy-delete-failure"]')
    expect(failure.get('.diagnostic-code').text()).toBe('policy_in_use')
    expect(failure.find('.diagnostic-next-step').exists()).toBe(true)
    expect(failure.text()).toContain('0198f3a4-0000-7000-8000-0000000000f2')
    expect(failure.text()).toContain('ubuntu-24.04')
    wrapper.unmount()
  })
})

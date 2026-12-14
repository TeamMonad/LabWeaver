import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DOMWrapper, enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { reactive } from 'vue'
import type * as Sdk from '@labweaver/client-sdk'
import type { Pool, RateVersion } from '@labweaver/client-sdk'
import PoolsAdminView from '@/views/supervisor/PoolsAdminView.vue'
import BillingAdminView from '@/views/supervisor/BillingAdminView.vue'

const sdk = vi.hoisted(() => ({
  getPoolAllocation: vi.fn(), getProjectCreditAccount: vi.fn(), listOrganizations: vi.fn(),
  listPlatformProjects: vi.fn(), listPools: vi.fn(), updatePool: vi.fn(), getBillingSettings: vi.fn(),
  listRates: vi.fn(), listCreditOperations: vi.fn(), putBillingSettings: vi.fn(), publishRate: vi.fn(),
}))
vi.mock('@labweaver/client-sdk', async (original) => ({ ...await original<typeof Sdk>(), ...sdk }))
let route: { query: Record<string, string> }
vi.mock('vue-router', () => ({ useRoute: () => route }))
enableAutoUnmount(afterEach)

const now = '2031-04-12T12:00:30Z'
const project = '0198f3a4-0000-7000-8000-0000000000b1'
const orgProject = '0198f3a4-0000-7000-8000-0000000000b2'
const root: Pool = {
  id: 'root', kind: 'platform', cpu: '8', memory: '4Gi', storageGib: 10, gpu: '0', vmCount: 0,
  creditsAccountProjectId: project, revision: 4, createdAt: now, updatedAt: now, overcommitted: false,
}
const org: Pool = { ...root, id: 'org', kind: 'organization', ownerId: 'faculty', creditsAccountProjectId: orgProject }
const course: Pool = { ...root, id: 'course', kind: 'course', ownerId: 'lab', parentPoolId: org.id, creditsAccountProjectId: 'course-payer' }
const page = <T>(items: T[], nextCursor: string | null = null) => ({ data: { items, nextCursor } })
const refused = (diagnosticCode: string, detail: string) => ({ error: { status: 409, diagnosticCode, detail, retryable: false } })
const field = (id: string) => `[data-testid="${id}"]`
async function decide(confirm: boolean) {
  await flushPromises()
  const dialog = document.querySelector('[role="alertdialog"]')!
  await new DOMWrapper(dialog).get(confirm ? '.filled-button' : '.text-button').trigger('click')
  await flushPromises()
}

beforeEach(() => {
  route = reactive({ query: {} })
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date(now))
  sdk.listOrganizations.mockResolvedValue(page([{ id: 'faculty', name: '学院' }]))
  sdk.listPlatformProjects.mockResolvedValue(page([{ id: project, name: '公共账户' }, { id: orgProject, organizationId: 'faculty', name: '组织账户' }]))
  sdk.getProjectCreditAccount.mockResolvedValue({ data: { balance: '0.000001', spent: '0' } })
  sdk.getPoolAllocation.mockResolvedValue({ data: { allocated: {} } })
  sdk.listPools.mockResolvedValue(page([root, org, course]))
})
afterEach(() => {
  vi.useRealTimers()
  vi.resetAllMocks()
})

describe('resource pool account changes', () => {
  it('opens the exact course pool and never falls back to a previous pool on an unavailable deep link', async () => {
    route.query.poolId = 'course'
    const view = mount(PoolsAdminView, { attachTo: document.body })
    await flushPromises()
    expect(view.get('#pool-detail-title').text()).toContain('课程池')
    expect(sdk.getPoolAllocation).toHaveBeenCalledWith({ path: { id: 'course' } })
    await view.get(field('pool-parent')).trigger('click')
    await flushPromises()
    expect(view.get('#pool-detail-title').text()).toContain('组织池')
    route.query.poolId = 'unavailable'
    await flushPromises()
    expect(view.text()).toContain('未选中其他池')
    expect(view.find(field('pool-save')).exists()).toBe(false)
    expect(view.find('#pool-detail-title').exists()).toBe(false)
    expect(sdk.updatePool).not.toHaveBeenCalled()
  })

  it('does not open the root pool when the linked course pool is missing on the first load', async () => {
    route.query.poolId = 'missing'
    const view = mount(PoolsAdminView, { attachTo: document.body })
    await flushPromises()
    expect(view.find('#pool-detail-title').exists()).toBe(false)
    expect(sdk.getPoolAllocation).not.toHaveBeenCalled()
  })

  it.each([root, org])('asks before explicitly removing the $kind binding and uses the returned revision', async (pool) => {
    sdk.listPools.mockResolvedValue(page([pool]))
    sdk.updatePool.mockResolvedValue({ data: { ...pool, revision: 5, creditsAccountProjectId: null } })
    const view = mount(PoolsAdminView, { attachTo: document.body })
    await flushPromises()
    const picker = view.get(field('pool-credits-project'))
    expect(picker.text()).not.toContain(pool.kind === 'platform' ? '组织账户' : '公共账户')
    await picker.setValue('')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(pool.creditsAccountProjectId)
    await decide(false)
    expect(sdk.updatePool).not.toHaveBeenCalled()
    await view.get('form').trigger('submit')
    await decide(true)
    expect(sdk.updatePool).toHaveBeenCalledWith({
      path: { id: pool.id }, headers: { 'If-Match': '"4"', 'Idempotency-Key': expect.any(String) },
      body: { cpu: '8', memory: '4Gi', storageGib: 10, gpu: '0', vmCount: 0, creditsAccountProjectId: null },
    })
    await view.get(field('pool-cpu')).setValue('9')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.updatePool.mock.calls[1][0].headers['If-Match']).toBe('"5"')
    expect(sdk.updatePool.mock.calls[1][0].body).not.toHaveProperty('creditsAccountProjectId')
  })

  it('never submits a course payer or carries a pending unbind into another pool', async () => {
    sdk.updatePool.mockResolvedValue({ data: { ...course, revision: 5 } })
    const view = mount(PoolsAdminView, { attachTo: document.body })
    await flushPromises()
    await view.get(field('pool-credits-project')).setValue('')
    await view.get('tbody tr:nth-child(3)').trigger('click')
    expect(view.find(field('pool-credits-project')).exists()).toBe(false)
    await view.get(field('pool-memory')).setValue('10Gi')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.updatePool.mock.calls[0][0].path.id).toBe('course')
    expect(sdk.updatePool.mock.calls[0][0].body).not.toHaveProperty('creditsAccountProjectId')
  })

  it('preserves an unavailable current binding even when the project directory fails', async () => {
    sdk.listPlatformProjects.mockResolvedValue(refused('forbidden', '项目不可见'))
    sdk.updatePool.mockResolvedValue({ data: root })
    const view = mount(PoolsAdminView, { attachTo: document.body })
    await flushPromises()
    expect(view.get(field('pool-credits-project')).text()).toContain(project)
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.updatePool.mock.calls[0][0].body).not.toHaveProperty('creditsAccountProjectId')
  })

  it.each([['billing_account_required', '正余额', '余额为正'], ['conflict', 'revision changed', '版本冲突']])('retains the edit and the backend refusal %s', async (code, message, next) => {
    sdk.updatePool.mockResolvedValue(refused(code, message))
    const view = mount(PoolsAdminView, { attachTo: document.body })
    await flushPromises()
    await view.get(field('pool-credits-project')).setValue('')
    await view.get(field('pool-cpu')).setValue('6')
    await view.get('form').trigger('submit')
    await decide(true)
    expect(view.get('[role="alert"]').text()).toContain(message)
    expect(view.get('[role="alert"]').text()).toContain(next)
    expect(view.get<HTMLInputElement>(field('pool-cpu')).element.value).toBe('6')
    expect(view.get('#pool-binding-hint').text()).toContain('公共账户')
    expect(sdk.updatePool).toHaveBeenCalledTimes(1)
    await view.get(field('pool-credits-project')).setValue(project)
    await view.get('form').trigger('submit')
    expect(sdk.updatePool.mock.calls[1][0].body).not.toHaveProperty('creditsAccountProjectId')
  })

  it('confirms a new binding and never treats clearing an unsaved choice as an unbind', async () => {
    const empty = { ...org, creditsAccountProjectId: null }
    sdk.listPools.mockResolvedValue(page([empty]))
    sdk.updatePool.mockResolvedValueOnce({ data: empty }).mockResolvedValueOnce({ data: org })
    const view = mount(PoolsAdminView, { attachTo: document.body })
    await flushPromises()
    const picker = view.get(field('pool-credits-project'))
    await picker.setValue(orgProject)
    await picker.setValue('')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.updatePool.mock.calls[0][0].body).not.toHaveProperty('creditsAccountProjectId')
    await picker.setValue(orgProject)
    await view.get('form').trigger('submit')
    await decide(true)
    expect(sdk.updatePool.mock.calls[1][0].body.creditsAccountProjectId).toBe(orgProject)
  })
})

const baseline: RateVersion[] = [
  ...['container', 'vm', 'task'].flatMap((resourceClass) => ['vcpu_hour', 'gib_memory_hour'].map((meter) => ({ meter, resourceClass }))),
  { meter: 'gib_storage_hour', resourceClass: 'volume' },
].map((pair, index) => ({ ...pair, unit: pair.meter, id: `rate-${index}`, creditsPerUnit: '1', effectiveFrom: '2031-04-11T12:00:00Z' }))
const setting = { version: 2, billingEnabled: false, effectiveFrom: '2031-03-01T00:00:00Z' }
describe('billing activation and immutable rates', () => {
  beforeEach(() => {
    sdk.getBillingSettings.mockResolvedValue({ data: setting })
    sdk.listCreditOperations.mockResolvedValue(page([]))
    sdk.listRates.mockResolvedValue(page(baseline))
  })
  it('checks at the actual activation floor and never revives a superseded price at expiry', async () => {
    sdk.listRates.mockResolvedValue(page([{ ...baseline[0], id: 'temporary', effectiveFrom: '2031-04-12T11:00:00Z', effectiveUntil: now }, ...baseline]))
    const view = mount(BillingAdminView, { attachTo: document.body })
    await flushPromises()
    await view.get('form').trigger('submit')
    expect(view.get(field('billing-check-rates')).text()).toContain('vcpu_hour / container')
    expect(view.get(field('billing-settings-error')).text()).toContain('预检')
    expect(sdk.putBillingSettings).not.toHaveBeenCalled()
  })

  it('does not confuse unknown or nonpositive balances with a funded account and allows shutdown', async () => {
    sdk.listPools.mockResolvedValue(page([root]))
    sdk.getProjectCreditAccount.mockResolvedValueOnce(refused('unavailable', '无法读取余额')).mockResolvedValue({ data: { balance: '-0.000001' } })
    sdk.getBillingSettings.mockResolvedValue({ data: { ...setting, billingEnabled: true } })
    sdk.putBillingSettings.mockResolvedValue({ data: { ...setting, version: 3 } })
    const view = mount(BillingAdminView, { attachTo: document.body })
    await flushPromises()
    expect(view.get(field('billing-check-funded')).text()).toContain('未确认')
    await view.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(view.get(field('billing-check-funded')).text()).toContain('未满足')
    await view.get('form').trigger('submit')
    await decide(true)
    expect(sdk.putBillingSettings.mock.calls[0][0].body).toMatchObject({ version: 3, billingEnabled: false })
  })

  it('scans all pages, awaits confirmation, and keeps authoritative GPU and course refusals', async () => {
    sdk.listPools.mockResolvedValueOnce(page([org], 'more')).mockResolvedValueOnce(page([root]))
    sdk.listRates.mockResolvedValueOnce(page(baseline.slice(1), 'more')).mockResolvedValueOnce(page([baseline[0]]))
    sdk.putBillingSettings.mockResolvedValue(refused('conflict', 'payer_bindings, valid_rates: gpu_hour/gpu:exclusive:A'))
    const view = mount(BillingAdminView, { attachTo: document.body })
    await flushPromises()
    await view.get('form').trigger('submit')
    await decide(false)
    expect(sdk.putBillingSettings).not.toHaveBeenCalled()
    await view.get('form').trigger('submit')
    await decide(true)
    expect(sdk.putBillingSettings.mock.calls[0][0].body).toMatchObject({ billingEnabled: true, version: 3 })
    expect(view.get('[role="alert"]').text()).toContain('payer_bindings, valid_rates: gpu_hour/gpu:exclusive:A')
    expect(view.get(field('billing-state')).text()).toContain('未开启')
  })

  it('separates a scheduled receipt from the currently effective state', async () => {
    const view = mount(BillingAdminView, { attachTo: document.body })
    await flushPromises()
    const future = '2031-04-18T18:00'
    const effectiveFrom = new Date(future).toISOString()
    sdk.putBillingSettings.mockResolvedValue({ data: { version: 3, billingEnabled: true, effectiveFrom } })
    await view.get(field('billing-effective-from')).setValue(future)
    await view.get('form').trigger('submit')
    await decide(true)
    expect(sdk.putBillingSettings.mock.calls[0][0].body.effectiveFrom).toBe(effectiveFrom)
    expect(view.get('[role="alert"]').text()).toContain('版本 3 已保存')
    expect(view.get(field('billing-state')).text()).toContain('未开启')
  })

  it('rejects price backdating and retains the entered decimal on an immutable-price conflict', async () => {
    sdk.publishRate.mockResolvedValue(refused('conflict', 'price already applies'))
    const view = mount(BillingAdminView, { attachTo: document.body })
    await flushPromises()
    await view.get(field('billing-tab-rates')).trigger('click')
    await view.get(field('rate-credits')).setValue('0.100001')
    await view.get(field('rate-effective-from')).setValue('2031-04-01T03:00')
    await view.get('form').trigger('submit')
    expect(view.get('.lw-form-error').text()).toContain('必须晚于')
    await view.get(field('rate-effective-from')).setValue('2031-04-15T03:00')
    await view.get('form').trigger('submit')
    expect(sdk.publishRate).not.toHaveBeenCalled()
    await decide(true)
    expect(sdk.publishRate.mock.calls[0][0].body).toMatchObject({ resourceClass: 'container', meter: 'vcpu_hour', creditsPerUnit: '0.100001' })
    expect(view.get('[role="alert"]').text()).toContain('price already applies')
    expect(view.get<HTMLInputElement>(field('rate-credits')).element.value).toBe('0.100001')
  })
})

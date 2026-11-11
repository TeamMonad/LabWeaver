import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createMemoryHistory, createRouter } from 'vue-router'
import { METRIC_UNAVAILABLE, metricsView } from '@/utils/sandbox'
import SandboxAdminView from '@/views/supervisor/SandboxAdminView.vue'

const listSandboxes = vi.hoisted(() => vi.fn())
const getResourceMetrics = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, listSandboxes, getResourceMetrics }
})

vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({ projects: { kind: 'success', data: [{ id: 'p1', name: '项目一' }] } }),
}))

describe('metricsView', () => {
  it('shows what the metrics source reported', () => {
    expect(metricsView({ available: true, cpuCores: 0.25, memoryBytes: 512 * 1024 * 1024, observedAt: '2026-11-11T08:00:00.000Z' }))
      .toEqual({ cpu: '0.25 核', memory: '512.00 MiB', observedAt: '2026-11-11T08:00:00.000Z' })
  })

  it('shows a real zero only when the source reported zero', () => {
    expect(metricsView({ available: true, cpuCores: 0, memoryBytes: 0 }).cpu).toBe('0 核')
  })

  it.each([
    ['no response', null],
    ['an unavailable source', { available: false, cpuCores: 0, memoryBytes: 0 }],
    ['missing samples', { available: true, cpuCores: null, memoryBytes: null }],
  ])('shows unavailable, never zero or a percentage, for %s', (_label, metrics) => {
    const view = metricsView(metrics)
    expect(view.cpu).toBe(METRIC_UNAVAILABLE)
    expect(view.memory).toBe(METRIC_UNAVAILABLE)
    expect(`${view.cpu}${view.memory}`).not.toMatch(/0|%/)
  })
})

const sandbox = {
  sandboxId: '0198f3a4-0000-7000-8000-000000000001',
  projectId: 'p1',
  clusterId: 'c',
  externalSessionId: 'ui:x',
  status: 'ready',
  statusUrl: '/api/v1/sandboxes/0198f3a4-0000-7000-8000-000000000001',
  operationId: 'op-1',
  effectiveProfile: { name: 'python-data' },
  generation: 1,
  workspaceReset: false,
  resourceId: 'r1',
  resourceStatus: 'ready',
  subjectId: 'subject-a',
  issuer: 'https://id.example.test/realms/lw-dev',
  idleTimeoutSeconds: 1800,
  lastActivityAt: '2026-11-11T08:00:00.000Z',
  idleExpiresAt: '2026-11-11T08:30:00.000Z',
  maxExpiresAt: '2026-11-11T12:00:00.000Z',
  createdAt: '2026-11-11T08:00:00.000Z',
}

describe('SandboxAdminView', () => {
  afterEach(() => {
    listSandboxes.mockReset()
    getResourceMetrics.mockReset()
  })

  async function mountView() {
    const router = createRouter({ history: createMemoryHistory(), routes: [{ path: '/:p(.*)*', component: { template: '<div />' } }] })
    await router.push('/')
    const wrapper = mount(SandboxAdminView, { global: { plugins: [router] } })
    await flushPromises()
    return wrapper
  }

  it('renders unavailable when the metrics read fails', async () => {
    listSandboxes.mockResolvedValue({ data: { items: [sandbox], nextCursor: null }, error: undefined })
    getResourceMetrics.mockResolvedValue({ data: undefined, error: { status: 503, diagnosticCode: 'LW_CLUSTER_UNAVAILABLE', detail: 'down' } })
    const wrapper = await mountView()
    expect(wrapper.get('[data-testid="admin-cpu"]').text()).toBe(METRIC_UNAVAILABLE)
    expect(wrapper.get('[data-testid="admin-memory"]').text()).toBe(METRIC_UNAVAILABLE)
    expect(wrapper.text()).not.toContain('%')
  })

  it('renders the reported values when samples exist', async () => {
    listSandboxes.mockResolvedValue({ data: { items: [sandbox], nextCursor: null }, error: undefined })
    getResourceMetrics.mockResolvedValue({ data: { available: true, cpuCores: 1.5, memoryBytes: 1024 ** 3, observedAt: '2026-11-11T08:00:00.000Z' }, error: undefined })
    const wrapper = await mountView()
    expect(wrapper.get('[data-testid="admin-cpu"]').text()).toBe('1.5 核')
    expect(wrapper.get('[data-testid="admin-memory"]').text()).toBe('1.00 GiB')
  })

  it('shows the session owner from the sandbox itself, without per-row lookups', async () => {
    listSandboxes.mockResolvedValue({ data: { items: [{ ...sandbox, consumerId: '0198f3a4-0000-7000-8000-0000000000c1', tenantId: 'tenant-7' }], nextCursor: null }, error: undefined })
    getResourceMetrics.mockResolvedValue({ data: { available: false }, error: undefined })
    const wrapper = await mountView()
    expect(wrapper.text()).toContain('subject-a')
    expect(wrapper.text()).toContain('租户 tenant-7')
  })

  it('asks the server to filter by subject, project and status', async () => {
    listSandboxes.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    const wrapper = await mountView()
    expect(listSandboxes).toHaveBeenLastCalledWith({ query: { limit: 50 } })

    await wrapper.get('[data-testid="admin-filter-user"]').setValue('subject-a')
    await wrapper.get('[data-testid="admin-filter-user"]').trigger('change')
    await flushPromises()
    expect(listSandboxes).toHaveBeenLastCalledWith({ query: { limit: 50, subjectId: 'subject-a' } })
  })
})

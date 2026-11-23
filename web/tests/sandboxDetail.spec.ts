import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import type { Sandbox } from '@labweaver/client-sdk'
import SandboxDetailView from '@/views/sandbox/SandboxDetailView.vue'
import { METRIC_UNAVAILABLE } from '@/utils/sandbox'
import SandboxArtifactsPanel from '@/components/sandbox/SandboxArtifactsPanel.vue'
import SandboxFilesPanel from '@/components/sandbox/SandboxFilesPanel.vue'
import SandboxTerminalPanel from '@/components/sandbox/SandboxTerminalPanel.vue'
import SandboxExecutionsPanel from '@/components/sandbox/SandboxExecutionsPanel.vue'

const getSandbox = vi.hoisted(() => vi.fn())
const getSandboxFiles = vi.hoisted(() => vi.fn())
const getResourceMetrics = vi.hoisted(() => vi.fn())
const projectState = vi.hoisted(() => ({ role: 'editor' as string }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, getSandbox, getSandboxFiles, getResourceMetrics }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, useRoute: () => ({ params: { sandboxId: SANDBOX }, query: { projectId: PROJECT } }), RouterLink: { template: '<a><slot /></a>' } }
})
vi.mock('@/composables/useAuth', () => ({ useAuth: () => ({ user: { value: { profile: { sub: 'actor-1' } } } }) }))
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({ selectedProjectId: PROJECT, selectedProject: { id: PROJECT, effectiveRole: projectState.role } }),
}))

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const SANDBOX = '0198f3a4-0000-7000-8000-0000000000d1'
const RESOURCE = '0198f3a4-0000-7000-8000-0000000000d2'

const sandbox: Sandbox = {
  sandboxId: SANDBOX,
  projectId: PROJECT,
  clusterId: '0198f3a4-0000-7000-8000-0000000000c9',
  createdAt: '2026-11-14T08:00:00.000Z',
  effectiveProfile: {
    name: 'ubuntu-24.04', revision: 1, imageId: 'img', cpu: '1', memory: '2Gi', diskGiB: 5, egressPolicy: 'public-web',
    maxTimeoutSeconds: 3600, idleDefaultSeconds: 1800, idleMaxSeconds: 7200, lifetimeDefaultSeconds: 14400, lifetimeMaxSeconds: 86400, maxActivePerSubject: 2, enabled: true,
  },
  env: {},
  externalSessionId: 'ui:1',
  generation: 1,
  idleExpiresAt: '2026-11-14T09:00:00.000Z',
  idleTimeoutSeconds: 1800,
  issuer: 'https://id.example',
  lastActivityAt: '2026-11-14T08:30:00.000Z',
  maxExpiresAt: '2026-11-14T12:00:00.000Z',
  operationId: 'op-1',
  resourceStatus: 'ready',
  secretEnvNames: [],
  status: 'ready',
  statusUrl: '/api/v1/sandboxes/operations/op-1',
  subjectId: 'actor-1',
  workspaceReset: false,
}

const stubs = { SandboxExecutionsPanel: true, SandboxFilesPanel: true, SandboxTerminalPanel: true, SandboxArtifactsPanel: true }

afterEach(() => {
  vi.useRealTimers()
  getSandbox.mockReset()
  getSandboxFiles.mockReset()
  getResourceMetrics.mockReset()
  projectState.role = 'editor'
  document.body.innerHTML = ''
})

describe('SandboxDetailView', () => {
  it('keeps the session panels when a refresh after a write fails', async () => {
    getSandbox.mockResolvedValueOnce({ data: sandbox, error: undefined })
    getSandbox.mockResolvedValueOnce({ data: undefined, error: { status: 502, retryable: true, diagnosticCode: 'cluster_unavailable', detail: 'upstream', requestId: 'req-1' } })
    const wrapper = mount(SandboxDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    wrapper.findComponent(SandboxFilesPanel).vm.$emit('activity')
    await flushPromises()

    expect(getSandbox).toHaveBeenCalledTimes(2)
    expect(wrapper.find('[data-testid="sandbox-refresh-failure"]').exists()).toBe(true)
    expect(wrapper.findComponent(SandboxFilesPanel).exists()).toBe(true)
    expect(wrapper.findComponent(SandboxTerminalPanel).exists()).toBe(true)
    wrapper.unmount()
  })

  it('lets writers delete artifacts of a session that is no longer ready but not publish', async () => {
    getSandbox.mockResolvedValue({ data: { ...sandbox, status: 'failed' }, error: undefined })
    const wrapper = mount(SandboxDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    const artifacts = wrapper.findComponent(SandboxArtifactsPanel)
    expect(artifacts.props('canDelete')).toBe(true)
    expect(artifacts.props('canPublish')).toBe(false)
    wrapper.unmount()
  })

  it('shows the container CPU and memory of a running session and reads them again every 30 seconds', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    getSandbox.mockResolvedValue({ data: { ...sandbox, resourceId: RESOURCE }, error: undefined })
    getResourceMetrics.mockResolvedValueOnce({ data: { available: true, cpuCores: 0.25, memoryBytes: 512 * 1024 * 1024, observedAt: '2026-11-14T08:31:00.000Z' }, error: undefined })
    getResourceMetrics.mockResolvedValueOnce({ data: { available: true, cpuCores: 1.5, memoryBytes: 1024 ** 3, observedAt: '2026-11-14T08:31:30.000Z' }, error: undefined })
    const wrapper = mount(SandboxDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    expect(getResourceMetrics).toHaveBeenCalledWith({ path: { id: RESOURCE } })
    expect(wrapper.get('[data-testid="sandbox-cpu"]').text()).toBe('0.25 核')
    expect(wrapper.get('[data-testid="sandbox-memory"]').text()).toBe('512.00 MiB')
    expect(wrapper.find('[data-testid="sandbox-metrics-read-at"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="sandbox-metrics-unavailable"]').exists()).toBe(false)

    await vi.advanceTimersByTimeAsync(29_000)
    expect(getResourceMetrics).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1_000)
    await flushPromises()
    expect(getResourceMetrics).toHaveBeenCalledTimes(2)
    expect(wrapper.get('[data-testid="sandbox-cpu"]').text()).toBe('1.5 核')
    expect(wrapper.get('[data-testid="sandbox-memory"]').text()).toBe('1.00 GiB')
    wrapper.unmount()
  })

  it('shows unavailable, never zero, when the metrics source has no data', async () => {
    getSandbox.mockResolvedValue({ data: { ...sandbox, resourceId: RESOURCE }, error: undefined })
    getResourceMetrics.mockResolvedValue({ data: { available: false, cpuCores: null, memoryBytes: null }, error: undefined })
    const wrapper = mount(SandboxDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    expect(wrapper.get('[data-testid="sandbox-cpu"]').text()).toBe(METRIC_UNAVAILABLE)
    expect(wrapper.find('[data-testid="sandbox-metrics-unavailable"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="sandbox-metrics-read-at"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="sandbox-memory"]').text()).toBe(METRIC_UNAVAILABLE)
    wrapper.unmount()
  })

  it('reads no metrics for a session that is not running', async () => {
    getSandbox.mockResolvedValue({ data: { ...sandbox, resourceId: RESOURCE, status: 'failed' }, error: undefined })
    const wrapper = mount(SandboxDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    expect(getResourceMetrics).not.toHaveBeenCalled()
    expect(wrapper.find('[data-testid="sandbox-cpu"]').exists()).toBe(false)
    wrapper.unmount()
  })

  // Sandbox access levels: commands, files and the terminal are Operate (org_admin too);
  // deleting and renewing the session and publishing or deleting artifacts are Mutate.
  it.each([
    { role: 'viewer', operate: false, mutate: false },
    { role: 'org_admin', operate: true, mutate: false },
    { role: 'editor', operate: true, mutate: true },
    { role: 'owner', operate: true, mutate: true },
    { role: 'platform_admin', operate: true, mutate: true },
  ])('offers $role exactly the session controls of its access level', async ({ role, operate, mutate }) => {
    projectState.role = role
    getSandbox.mockResolvedValue({ data: sandbox, error: undefined })
    const wrapper = mount(SandboxDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    expect(wrapper.findComponent(SandboxExecutionsPanel).props('writable')).toBe(operate)
    expect(wrapper.findComponent(SandboxFilesPanel).props('writable')).toBe(operate)
    expect(wrapper.findComponent(SandboxTerminalPanel).props('canOpen')).toBe(operate)
    expect(wrapper.findComponent(SandboxFilesPanel).props('canPublish')).toBe(mutate)
    expect(wrapper.findComponent(SandboxArtifactsPanel).props('canPublish')).toBe(mutate)
    expect(wrapper.findComponent(SandboxArtifactsPanel).props('canDelete')).toBe(mutate)
    expect(wrapper.find('[data-testid="sandbox-delete"]').exists()).toBe(mutate)
    expect(wrapper.find('[data-testid="sandbox-renew"]').exists()).toBe(mutate)
    wrapper.unmount()
  })
})

describe('SandboxFilesPanel', () => {
  it('lets an operator edit files without offering to publish them', async () => {
    getSandboxFiles.mockResolvedValue({ data: { entries: [{ path: 'a.txt', name: 'a.txt', type: 'file', size: 3, modifiedAt: '2026-11-14T08:00:00.000Z' }], nextCursor: null }, error: undefined })
    const wrapper = mount(SandboxFilesPanel, { attachTo: document.body, props: { sandboxId: SANDBOX, writable: true, canPublish: false } })
    await flushPromises()

    expect(wrapper.text()).toContain('编辑')
    expect(wrapper.text()).not.toContain('发布为产物')
    await wrapper.setProps({ canPublish: true })
    expect(wrapper.text()).toContain('发布为产物')
    wrapper.unmount()
  })
})

import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import type { Sandbox, SandboxExecution } from '@labweaver/client-sdk'
import SandboxDetailView from '@/views/sandbox/SandboxDetailView.vue'
import SandboxListView from '@/views/sandbox/SandboxListView.vue'
import { METRIC_UNAVAILABLE } from '@/utils/sandbox'
import SandboxArtifactsPanel from '@/components/sandbox/SandboxArtifactsPanel.vue'
import SandboxFilesPanel from '@/components/sandbox/SandboxFilesPanel.vue'
import SandboxTerminalPanel from '@/components/sandbox/SandboxTerminalPanel.vue'
import SandboxExecutionsPanel from '@/components/sandbox/SandboxExecutionsPanel.vue'

const getSandbox = vi.hoisted(() => vi.fn())
const getSandboxFiles = vi.hoisted(() => vi.fn())
const getResourceMetrics = vi.hoisted(() => vi.fn())
const commands = vi.hoisted(() => ({
  listSandboxProfiles: vi.fn(),
  listSandboxes: vi.fn(),
  listSandboxExecutions: vi.fn(),
  executeSandbox: vi.fn(),
  getSandboxExecution: vi.fn(),
  sandboxExecutionEvents: vi.fn(),
}))
const projectState = vi.hoisted(() => ({ role: 'editor' as string }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, getSandbox, getSandboxFiles, getResourceMetrics, ...commands }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, useRouter: () => ({ push: vi.fn() }), useRoute: () => ({ params: { sandboxId: SANDBOX }, query: { projectId: PROJECT } }), RouterLink: { template: '<a><slot /></a>' } }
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
  for (const mock of Object.values(commands)) mock.mockReset()
  projectState.role = 'editor'
  document.body.replaceChildren()
})

describe('SandboxListView', () => {
  it.each([true, false])('prefers enabled Ubuntu without hiding other enabled profiles (Ubuntu enabled: %s)', async (enabled) => {
    const experiment = { ...sandbox.effectiveProfile, name: 'experimental', cpu: '4' }
    commands.listSandboxProfiles.mockResolvedValueOnce({ data: { items: [experiment], nextCursor: 'next' } })
    commands.listSandboxProfiles.mockResolvedValueOnce({ data: { items: [{ ...sandbox.effectiveProfile, enabled }], nextCursor: null } })
    commands.listSandboxes.mockResolvedValue({ data: { items: [], nextCursor: null } })
    const wrapper = mount(SandboxListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[role="combobox"]').text()).toBe(enabled ? 'ubuntu-24.04' : 'experimental')
    expect(wrapper.get('[data-testid="sandbox-profile-facts"] dd').text()).toBe(enabled ? '1' : '4')
    expect(wrapper.findAll('[data-testid="sandbox-profile"] option').map((item) => item.text())).toEqual(
      enabled ? ['experimental', 'ubuntu-24.04'] : ['experimental'],
    )
    wrapper.unmount()
  })
})

const running: SandboxExecution = {
  executionId: '0198f3a4-0000-7000-8000-0000000000e1', state: 'running', outputAvailable: true,
  createdAt: sandbox.createdAt, cancelRequested: false, cwd: '/workspace', argv: ['python3', 'report.py'], timeoutSeconds: 120,
  stdout: { nextOffset: 0, text: '', truncated: false }, stderr: { nextOffset: 0, text: '', truncated: false },
}
const complete = { ...running, state: 'succeeded', exitCode: 0 }
const files = (...paths: string[]) => ({ data: { entries: paths.map((path) => ({
  path, name: path.split('/').pop(), size: 10, modifiedAt: sandbox.createdAt, type: 'file',
})) } })
function mountSession() {
  getSandbox.mockResolvedValue({ data: sandbox })
  return mount(SandboxDetailView, {
    attachTo: document.body, global: { stubs: { SandboxTerminalPanel: true, SandboxArtifactsPanel: true } },
  })
}

describe('sandbox command outputs', () => {
  it('refreshes once on SSE completion without reloading a focused, unsaved editor or replaying history', async () => {
    const gate = Promise.withResolvers<void>()
    commands.listSandboxExecutions.mockResolvedValueOnce({ data: { items: [], nextCursor: null } })
    commands.listSandboxExecutions.mockResolvedValue({ data: { items: [running], nextCursor: null } })
    commands.executeSandbox.mockResolvedValue({ data: running })
    commands.getSandboxExecution.mockResolvedValue({ data: complete })
    commands.sandboxExecutionEvents.mockImplementation(() => ({
      stream: (async function* () {
        yield { id: '1', type: 'state', state: 'running' }
        await gate.promise
        yield { id: '2', type: 'result', state: 'succeeded', exitCode: 0 }
      })(),
    }))
    getSandboxFiles.mockResolvedValueOnce(files('report.py', 'usage.csv'))
      .mockResolvedValueOnce({ data: { path: 'report.py', text: 'print(1)', sha256: 'a'.repeat(64) } })
      .mockResolvedValue(files('costs.csv', 'report.py', 'usage.csv'))
    const wrapper = mountSession()
    await flushPromises()
    await wrapper.get('[data-testid="sandbox-argv"]').setValue('python3\nreport.py')
    await wrapper.get('.run-form').trigger('submit')
    await flushPromises()
    await wrapper.get('.files-panel .row-actions button:nth-child(2)').trigger('click')
    await flushPromises()
    const editor = wrapper.get<HTMLTextAreaElement>('[data-testid="sandbox-editor-text"]')
    editor.element.focus()
    await editor.setValue('print(2)')
    expect(wrapper.get('.files-panel').text()).not.toContain('costs.csv')
    gate.resolve()
    await flushPromises()
    expect(wrapper.get('.files-panel').text()).toContain('costs.csv')
    expect(wrapper.get('[data-testid="sandbox-exit-code"]').text()).toBe('0')
    expect(document.activeElement).toBe(editor.element)
    expect(editor.element.value).toBe('print(2)')
    expect(wrapper.text()).toContain('有未保存的修改')
    await wrapper.get('.execution-detail .detail-actions button').trigger('click')
    await wrapper.get('.executions-panel tbody tr').trigger('click')
    await flushPromises()
    expect(getSandboxFiles.mock.calls.map(([request]) => request.query.view)).toEqual(['list', 'text', 'list'])
    expect(commands.getSandboxExecution).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('refreshes once if a command already finished at submission and needs no output stream', async () => {
    const failed = { ...running, state: 'failed', exitCode: 1, outputAvailable: false }
    commands.listSandboxExecutions.mockResolvedValueOnce({ data: { items: [{ ...complete, executionId: 'older-run' }], nextCursor: null } })
      .mockResolvedValue({ data: { items: [failed], nextCursor: null } })
    commands.executeSandbox.mockResolvedValue({ data: failed })
    getSandboxFiles.mockResolvedValueOnce(files()).mockResolvedValue(files('failure.log'))
    const wrapper = mountSession()
    await flushPromises()
    expect(wrapper.get('.files-panel').text()).toContain('目录为空')
    await wrapper.get('[data-testid="sandbox-argv"]').setValue('python3\nreport.py')
    await wrapper.get('.run-form').trigger('submit')
    await flushPromises()
    expect(wrapper.get('.files-panel').text()).toContain('failure.log')
    expect(getSandboxFiles).toHaveBeenCalledTimes(2)
    expect(commands.sandboxExecutionEvents).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('handles the queued-to-terminal race before output replay without double-reading files', async () => {
    const queued = { ...running, state: 'queued' }
    commands.listSandboxExecutions.mockResolvedValueOnce({ data: { items: [], nextCursor: null } })
      .mockResolvedValue({ data: { items: [complete], nextCursor: null } })
    commands.executeSandbox.mockResolvedValue({ data: queued })
    commands.getSandboxExecution.mockResolvedValue({ data: complete })
    commands.sandboxExecutionEvents.mockResolvedValue({ stream: [{ id: '1', type: 'result', state: 'succeeded', exitCode: 0 }] })
    getSandboxFiles.mockResolvedValueOnce(files('report.py')).mockResolvedValue(files('report.py', 'costs.csv'))
    const wrapper = mountSession()
    await flushPromises()
    await wrapper.get('[data-testid="sandbox-argv"]').setValue('python3\nreport.py')
    await wrapper.get('.run-form').trigger('submit')
    await flushPromises()
    expect(wrapper.get('.files-panel').text()).toContain('costs.csv')
    expect(wrapper.get('[data-testid="sandbox-stream-status"]').text()).toContain('输出已完整接收')
    expect(getSandboxFiles).toHaveBeenCalledTimes(2)
    expect(commands.getSandboxExecution).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('follows an unselected execution in the current directory and retains row focus when a new file sorts first', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    commands.listSandboxExecutions.mockResolvedValue({ data: { items: [running], nextCursor: null } })
    commands.getSandboxExecution.mockResolvedValue({ data: { ...running, state: 'timed_out' } })
    getSandboxFiles.mockResolvedValueOnce({ data: { entries: [{ type: 'directory', path: 'reports', name: 'reports', modifiedAt: sandbox.createdAt }] } })
      .mockResolvedValueOnce(files('reports/usage.csv')).mockResolvedValue(files('reports/costs.csv', 'reports/usage.csv'))
    const wrapper = mountSession()
    await flushPromises()
    await wrapper.get('.files-panel tbody button').trigger('click')
    await flushPromises()
    const download = wrapper.get<HTMLButtonElement>('.files-panel .row-actions button').element
    download.focus()
    await vi.advanceTimersByTimeAsync(30_000)
    await flushPromises()
    expect(commands.getSandboxExecution).toHaveBeenCalledTimes(1)
    expect(getSandboxFiles.mock.calls.map(([request]) => request.query.path)).toEqual(['.', 'reports', 'reports'])
    expect(wrapper.get('.files-panel').text()).toContain('costs.csv')
    expect(document.activeElement).toBe(download)
    expect(download.closest('tr')?.textContent).toContain('usage.csv')
    wrapper.unmount()
  })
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
  it('retains the last listing if background refresh fails, and retries the directory read', async () => {
    getSandboxFiles.mockResolvedValueOnce(files('usage.csv'))
      .mockResolvedValueOnce({ error: { status: 503, diagnosticCode: 'cluster_unavailable', retryable: true } })
      .mockResolvedValueOnce(files('usage.csv', 'costs.csv'))
    const wrapper = mount(SandboxFilesPanel, { attachTo: document.body, props: { sandboxId: SANDBOX, writable: true, canPublish: true } })
    await flushPromises()
    await wrapper.setProps({ revision: 1 })
    await flushPromises()
    expect(wrapper.text()).toContain('usage.csv')
    expect(wrapper.get('[role="alert"]').text()).toContain('目录刷新失败')
    await wrapper.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('costs.csv')
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
    wrapper.unmount()
  })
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

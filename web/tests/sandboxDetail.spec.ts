import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import type { Sandbox } from '@labweaver/client-sdk'
import SandboxDetailView from '@/views/sandbox/SandboxDetailView.vue'
import SandboxArtifactsPanel from '@/components/sandbox/SandboxArtifactsPanel.vue'
import SandboxFilesPanel from '@/components/sandbox/SandboxFilesPanel.vue'
import SandboxTerminalPanel from '@/components/sandbox/SandboxTerminalPanel.vue'

const getSandbox = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, getSandbox }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, useRoute: () => ({ params: { sandboxId: SANDBOX }, query: { projectId: PROJECT } }), RouterLink: { template: '<a><slot /></a>' } }
})
vi.mock('@/composables/useAuth', () => ({ useAuth: () => ({ user: { value: { profile: { sub: 'actor-1' } } } }) }))
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({ selectedProjectId: PROJECT, selectedProject: { id: PROJECT, effectiveRole: 'editor' } }),
}))

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const SANDBOX = '0198f3a4-0000-7000-8000-0000000000d1'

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
  getSandbox.mockReset()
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
})

import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { SandboxProfile } from '@labweaver/client-sdk'
import SandboxListView from '@/views/sandbox/SandboxListView.vue'
import { prepareSandboxCreate } from '@/utils/sandboxCommands'
import { envNameError, secretFingerprint, validateEnvRows } from '@/utils/sandboxEnv'

const createSandbox = vi.hoisted(() => vi.fn())
const listSandboxes = vi.hoisted(() => vi.fn())
const listSandboxProfiles = vi.hoisted(() => vi.fn())
const push = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, createSandbox, listSandboxes, listSandboxProfiles }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>()
  return { ...actual, useRouter: () => ({ push }), RouterLink: { template: '<a><slot /></a>' } }
})
vi.mock('@/composables/useAuth', () => ({ useAuth: () => ({ user: { value: { profile: { sub: 'actor-1' } } } }) }))
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({ selectedProjectId: 'project-1', selectedProject: { id: 'project-1', effectiveRole: 'editor' } }),
}))

const ACTOR = 'actor-1'
const profile = {
  name: 'ubuntu-24.04', revision: 1, imageId: 'img', cpu: '1', memory: '2Gi', diskGiB: 5, egressPolicy: 'public-web',
  maxTimeoutSeconds: 3600, idleDefaultSeconds: 1800, idleMaxSeconds: 7200, lifetimeDefaultSeconds: 14400, lifetimeMaxSeconds: 86400, maxActivePerSubject: 2, enabled: true,
} satisfies SandboxProfile

afterEach(() => {
  for (const mock of [createSandbox, listSandboxes, listSandboxProfiles, push]) mock.mockReset()
  window.sessionStorage.clear()
  document.body.innerHTML = ''
})

describe('sandbox env helpers', () => {
  it('applies the server name rules and splits env from secretEnv', () => {
    expect(envNameError('API_TOKEN')).toBeNull()
    expect(envNameError('1BAD')).toContain('开头')
    expect(envNameError('LW_X')).toContain('保留')
    expect(envNameError('PATH')).toContain('保留')
    const rows = [
      { key: 1, name: 'A', value: '1', secret: false },
      { key: 2, name: 'TOKEN', value: 's3cr3t', secret: true },
      { key: 3, name: '', value: '', secret: false },
    ]
    expect(validateEnvRows(rows)).toEqual({ env: { A: '1' }, secretEnv: { TOKEN: 's3cr3t' } })
    expect(validateEnvRows([...rows, { key: 4, name: 'A', value: '2', secret: true }])).toMatchObject({ errors: { rows: { 4: expect.stringContaining('重复') } } })
  })

  it('never writes secret values into the pending-command fingerprint', () => {
    const command = prepareSandboxCreate(ACTOR, { projectId: 'project-1', profile: 'p', secretEnv: { TOKEN: 's3cr3t' } })
    expect(command.body.secretEnv).toEqual({ TOKEN: 's3cr3t' })
    const stored = Object.keys(window.sessionStorage).map((key) => window.sessionStorage.getItem(key) ?? '').join('\n')
    expect(stored).not.toContain('s3cr3t')
    expect(secretFingerprint({ TOKEN: 's3cr3t' }).TOKEN).toMatch(/^sha256:[0-9a-f]{64}$/)
    // The same secret retried reuses the same request identity.
    expect(prepareSandboxCreate(ACTOR, { projectId: 'project-1', profile: 'p', secretEnv: { TOKEN: 's3cr3t' } }).idempotencyKey).toBe(command.idempotencyKey)
    expect(prepareSandboxCreate(ACTOR, { projectId: 'project-1', profile: 'p', secretEnv: { TOKEN: 'other' } }).idempotencyKey).not.toBe(command.idempotencyKey)
  })
})

describe('SandboxListView env editor', () => {
  async function mounted() {
    listSandboxProfiles.mockResolvedValue({ data: { items: [profile], nextCursor: null }, error: undefined })
    listSandboxes.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    const wrapper = mount(SandboxListView, { attachTo: document.body })
    await flushPromises()
    return wrapper
  }

  it('masks secret values, sends env and secretEnv, and keeps no secret in storage', async () => {
    createSandbox.mockResolvedValue({ data: { sandboxId: 's1', projectId: 'project-1' }, error: undefined })
    const wrapper = await mounted()
    await wrapper.get('[data-testid="env-add"]').trigger('click')
    await wrapper.get('[data-testid="env-add"]').trigger('click')
    await wrapper.get('[data-testid="env-name-0"]').setValue('A')
    await wrapper.get('[data-testid="env-value-0"]').setValue('1')
    await wrapper.get('[data-testid="env-name-1"]').setValue('TOKEN')
    await wrapper.get('[data-testid="env-secret-1"]').setValue(true)
    expect(wrapper.get('[data-testid="env-value-1"]').attributes('type')).toBe('password')
    expect(wrapper.get('[data-testid="env-value-0"]').attributes('type')).toBe('text')
    await wrapper.get('[data-testid="env-value-1"]').setValue('s3cr3t')
    await wrapper.get('[data-testid="sandbox-create"]').trigger('click')
    await flushPromises()

    expect(createSandbox).toHaveBeenCalledWith(expect.objectContaining({
      body: expect.objectContaining({ profile: 'ubuntu-24.04', env: { A: '1' }, secretEnv: { TOKEN: 's3cr3t' } }),
    }))
    const stored = Object.keys(window.sessionStorage).map((key) => window.sessionStorage.getItem(key) ?? '').join('\n')
    expect(stored).not.toContain('s3cr3t')
    expect(push).toHaveBeenCalled()
    wrapper.unmount()
  })

  it('shows name errors per row and sends nothing', async () => {
    const wrapper = await mounted()
    await wrapper.get('[data-testid="env-add"]').trigger('click')
    await wrapper.get('[data-testid="env-name-0"]').setValue('LD_PRELOAD')
    await wrapper.get('[data-testid="env-value-0"]').setValue('x')
    await wrapper.get('[data-testid="sandbox-create"]').trigger('click')
    await flushPromises()

    expect(wrapper.get('[data-testid="env-error-0"]').text()).toContain('保留')
    expect(createSandbox).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})

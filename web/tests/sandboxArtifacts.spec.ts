import { afterEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import SandboxArtifactsPanel from '@/components/sandbox/SandboxArtifactsPanel.vue'

const sdk = vi.hoisted(() => ({ listSandboxArtifacts: vi.fn(), deleteArtifact: vi.fn(), getArtifact: vi.fn() }))
vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...await importOriginal<typeof Sdk>(), ...sdk }))
const artifact = {
  artifactId: '0198f3a4-0000-7000-8000-0000000000a7', name: 'costs.csv', size: 16, sha256: 'a'.repeat(64),
  mediaType: 'text/csv', expiresAt: '2027-04-12T00:00:00.000Z',
}
const absent = { error: { status: 404, diagnosticCode: 'not_found', retryable: false } }
async function confirmDeletion() {
  sdk.listSandboxArtifacts.mockResolvedValueOnce({ data: { items: [artifact], nextCursor: null } })
    .mockResolvedValue({ data: { items: [], nextCursor: null } })
  const wrapper = mount(SandboxArtifactsPanel, {
    attachTo: document.body, props: { sandboxId: 'deleted-session', canPublish: false, canDelete: true },
  })
  await flushPromises()
  await wrapper.get(`[data-testid="sandbox-artifact-delete-${artifact.artifactId}"]`).trigger('click')
  await flushPromises()
  document.querySelector<HTMLButtonElement>('[role="alertdialog"] .filled-button')!.click()
  await flushPromises()
  return wrapper
}
enableAutoUnmount(afterEach)
afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  document.body.replaceChildren()
})

describe('deleting artifacts retained after session deletion', () => {
  it('accepts an empty HTTP 204 and updates the list without probing the artifact', async () => {
    sdk.deleteArtifact.mockResolvedValue({ status: 204, data: '' })
    const wrapper = await confirmDeletion()
    expect(wrapper.text()).toContain('还没有发布的产物')
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
    expect(sdk.getArtifact).not.toHaveBeenCalled()
  })

  it('reports a lost response and reconciles a missing artifact by ID without offering another delete', async () => {
    sdk.deleteArtifact.mockResolvedValue({ isAxiosError: true, error: {} })
    sdk.getArtifact.mockResolvedValue(absent)
    const wrapper = await confirmDeletion()
    expect(sdk.getArtifact).toHaveBeenCalledWith({ path: { artifactId: artifact.artifactId } })
    expect(wrapper.text()).toContain('还没有发布的产物')
    expect(wrapper.text()).toContain('重新查询时已找不到该产物')
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
    expect(wrapper.find('.diagnostic-retry').exists()).toBe(false)
  })

  it('keeps a server diagnostic even when the object disappeared after commit', async () => {
    sdk.deleteArtifact.mockResolvedValue({ error: { status: 503, diagnosticCode: 'cluster_unavailable', detail: '存储不可用', requestId: 'req-storage', retryable: true } })
    sdk.getArtifact.mockResolvedValue(absent)
    const wrapper = await confirmDeletion()
    expect(wrapper.text()).toContain('还没有发布的产物')
    expect(wrapper.get('[role="alert"]').text()).toContain('存储不可用')
    expect(wrapper.get('[role="alert"]').text()).toContain('req-storage')
    expect(wrapper.find('.diagnostic-retry').exists()).toBe(false)
  })

  it('retries the same confirmed deletion if the artifact is still present', async () => {
    sdk.deleteArtifact.mockResolvedValueOnce({ response: { status: 502 }, error: '' }).mockResolvedValue({ status: 204 })
    sdk.getArtifact.mockResolvedValue({ data: artifact })
    const wrapper = await confirmDeletion()
    expect(wrapper.get('[role="alert"]').text()).toContain('HTTP 502')
    expect(wrapper.get('tbody').text()).toContain('costs.csv')
    await wrapper.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(sdk.deleteArtifact).toHaveBeenCalledTimes(2)
    expect(sdk.deleteArtifact.mock.calls[1][0]).toEqual(sdk.deleteArtifact.mock.calls[0][0])
    expect(wrapper.text()).toContain('还没有发布的产物')
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
  })

  it('does not treat an unconfirmed read as an absent artifact, and permits a list refresh', async () => {
    sdk.deleteArtifact.mockResolvedValue({ error: {} })
    sdk.getArtifact.mockResolvedValue({ error: { status: 403, diagnosticCode: 'forbidden' } })
    const wrapper = await confirmDeletion()
    expect(wrapper.get('[role="alert"]').text()).toContain('暂时无法核实')
    expect(wrapper.get('tbody').text()).toContain('costs.csv')
    await wrapper.get('header button').trigger('click')
    await flushPromises()
    expect(sdk.deleteArtifact).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).toContain('还没有发布的产物')
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
  })

  it('does not mask a permission refusal with a metadata read', async () => {
    sdk.deleteArtifact.mockResolvedValue({ error: { status: 403, diagnosticCode: 'forbidden', detail: '禁止删除', retryable: false } })
    const wrapper = await confirmDeletion()
    expect(wrapper.get('[role="alert"]').text()).toContain('禁止删除')
    expect(wrapper.get('tbody').text()).toContain('costs.csv')
    expect(sdk.getArtifact).not.toHaveBeenCalled()
    expect(wrapper.find('.diagnostic-retry').exists()).toBe(false)
  })
})

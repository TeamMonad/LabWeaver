import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { Artifact } from '@labweaver/client-sdk'
import SandboxArtifactsPanel from '@/components/sandbox/SandboxArtifactsPanel.vue'

const sdk = vi.hoisted(() => ({
  listSandboxArtifacts: vi.fn(),
  deleteArtifact: vi.fn(),
  publishSandboxArtifacts: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const SANDBOX = '0198f3a4-0000-7000-8000-0000000000d1'
const ARTIFACT = '0198f3a4-0000-7000-8000-0000000000a7'

const artifact: Artifact = {
  artifactId: ARTIFACT,
  name: 'summary.csv',
  mediaType: 'text/csv',
  size: 12,
  sha256: 'b'.repeat(64),
  projectId: PROJECT,
  sandboxId: SANDBOX,
  createdAt: '2026-11-14T08:10:00.000Z',
  expiresAt: '2099-01-01T00:00:00.000Z',
  downloadUrl: `/api/v1/artifacts/${ARTIFACT}/download`,
}

const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-a', retryable: false, diagnosticCode, detail, violations: [] })

function confirmButton() {
  return [...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除').at(-1)
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  document.body.innerHTML = ''
})

describe('SandboxArtifactsPanel delete', () => {
  it('deletes after confirmation and reloads the list', async () => {
    sdk.listSandboxArtifacts.mockResolvedValueOnce({ data: { items: [artifact], nextCursor: null }, error: undefined })
    sdk.listSandboxArtifacts.mockResolvedValueOnce({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.deleteArtifact.mockResolvedValue({ data: undefined, error: undefined })
    const wrapper = mount(SandboxArtifactsPanel, { props: { sandboxId: SANDBOX, writable: true }, attachTo: document.body })
    await flushPromises()

    await wrapper.get(`[data-testid="sandbox-artifact-delete-${ARTIFACT}"]`).trigger('click')
    await flushPromises()
    expect(document.body.textContent).toContain('删除后不可恢复；产物不再占用项目，可以删除项目。')
    expect(sdk.deleteArtifact).not.toHaveBeenCalled()
    confirmButton()?.click()
    await flushPromises()

    expect(sdk.deleteArtifact).toHaveBeenCalledWith({ path: { artifactId: ARTIFACT }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.listSandboxArtifacts).toHaveBeenCalledTimes(2)
    expect(wrapper.text()).toContain('还没有发布的产物。')
    // The session page reloads the session so 最近活动 follows the write.
    expect(wrapper.emitted('activity')).toHaveLength(1)
    wrapper.unmount()
  })

  it('treats an artifact that is already gone as removed', async () => {
    sdk.listSandboxArtifacts.mockResolvedValueOnce({ data: { items: [artifact], nextCursor: null }, error: undefined })
    sdk.listSandboxArtifacts.mockResolvedValueOnce({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.deleteArtifact.mockResolvedValue({ data: undefined, error: problem(404, 'not_found', 'Not found') })
    const wrapper = mount(SandboxArtifactsPanel, { props: { sandboxId: SANDBOX, writable: true }, attachTo: document.body })
    await flushPromises()
    await wrapper.get(`[data-testid="sandbox-artifact-delete-${ARTIFACT}"]`).trigger('click')
    await flushPromises()
    confirmButton()?.click()
    await flushPromises()
    expect(sdk.listSandboxArtifacts).toHaveBeenCalledTimes(2)
    expect(wrapper.text()).not.toContain('Not found')
    wrapper.unmount()
  })

  it('explains an artifact that is not published yet and keeps the list', async () => {
    sdk.listSandboxArtifacts.mockResolvedValue({ data: { items: [artifact], nextCursor: null }, error: undefined })
    sdk.deleteArtifact.mockResolvedValue({ data: undefined, error: problem(409, 'conflict', 'Artifact is not published') })
    const wrapper = mount(SandboxArtifactsPanel, { props: { sandboxId: SANDBOX, writable: true }, attachTo: document.body })
    await flushPromises()
    await wrapper.get(`[data-testid="sandbox-artifact-delete-${ARTIFACT}"]`).trigger('click')
    await flushPromises()
    confirmButton()?.click()
    await flushPromises()

    expect(sdk.listSandboxArtifacts).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).toContain('产物还没有发布完成，不能删除。（Artifact is not published）')
    expect(wrapper.text()).toContain('刷新产物列表，等发布完成后再删除。')
    expect(wrapper.text()).toContain('summary.csv')
    expect(wrapper.emitted('activity')).toBeUndefined()
    wrapper.unmount()
  })

  it('reports activity after publishing so the session page reloads', async () => {
    sdk.listSandboxArtifacts.mockResolvedValueOnce({ data: { items: [], nextCursor: null }, error: undefined })
    sdk.listSandboxArtifacts.mockResolvedValueOnce({ data: { items: [artifact], nextCursor: null }, error: undefined })
    sdk.publishSandboxArtifacts.mockResolvedValue({ data: { items: [artifact] }, error: undefined })
    const wrapper = mount(SandboxArtifactsPanel, { props: { sandboxId: SANDBOX, writable: true }, attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="sandbox-publish-paths"]').setValue('summary.csv')
    await wrapper.get('form').trigger('submit')
    await flushPromises()

    expect(sdk.publishSandboxArtifacts).toHaveBeenCalledWith({ path: { id: SANDBOX }, headers: { 'Idempotency-Key': expect.any(String) }, body: { paths: ['summary.csv'] } })
    expect(wrapper.emitted('activity')).toHaveLength(1)
    expect(wrapper.text()).toContain('summary.csv')
    wrapper.unmount()
  })

  it('hides delete from read-only members', async () => {
    sdk.listSandboxArtifacts.mockResolvedValue({ data: { items: [artifact], nextCursor: null }, error: undefined })
    const wrapper = mount(SandboxArtifactsPanel, { props: { sandboxId: SANDBOX, writable: false }, attachTo: document.body })
    await flushPromises()
    expect(wrapper.text()).toContain('summary.csv')
    expect(wrapper.find(`[data-testid="sandbox-artifact-delete-${ARTIFACT}"]`).exists()).toBe(false)
    wrapper.unmount()
  })
})

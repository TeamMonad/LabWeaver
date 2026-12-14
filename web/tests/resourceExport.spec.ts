import { afterEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { Resource } from '@labweaver/client-sdk'
import { recordSessionActor } from '@/api/session'
import ResourceExport from '@/components/resources/ResourceExport.vue'
import { downloadBlob } from '@/utils/sandbox'
import { syncPendingCommandOwner } from '@/utils/pendingCommands'

const sdk = vi.hoisted(() => ({
  exportResource: vi.fn(), getResourceOperation: vi.fn(), getResource: vi.fn(),
  getArtifact: vi.fn(), downloadArtifact: vi.fn(), listResourceArtifacts: vi.fn(), stopResource: vi.fn(),
}))
vi.mock('@labweaver/client-sdk', async (original) => ({ ...await original<typeof Sdk>(), ...sdk }))
vi.mock('@/utils/sandbox', () => ({ downloadBlob: vi.fn() }))
const resource: Resource = {
  resourceId: 'vm-a', projectId: 'project-a', billingProjectId: 'project-a', clusterId: 'cluster-a',
  kind: 'vm', status: 'stopped', revision: 2, createdAt: '2026-12-01T00:00:00.000Z',
  owner: { ownerService: 'project', projectId: 'project-a', ownerId: 'project-a' },
  conditions: [], references: [], spec: { systemDiskGiB: 20 },
}
const operationId = '0198f3a4-0000-7000-8000-0000000000aa'
const accepted = { operationId, status: 'accepted', statusUrl: `/api/v1/resources/operations/${operationId}` }
const operation = { operationId, resourceId: resource.resourceId, projectId: resource.projectId, action: 'export', status: 'succeeded', result: { artifactId: 'disk-1' } }
const artifact = {
  artifactId: 'disk-1', projectId: resource.projectId, resourceId: resource.resourceId, name: 'system.qcow2',
  size: 4, sha256: '1'.repeat(64), createdAt: resource.createdAt, expiresAt: '2099-12-07T00:00:00.000Z',
}
const shared = { ...resource, kind: 'container' as const, spec: { volumes: [{ resourceId: 'shared-a', mountPath: '/workspace' }] } }
const volume = { ...resource, kind: 'volume', resourceId: 'shared-a', owner: { ...resource.owner, ownerService: 'workspace' }, spec: { private: false, shared: true, diskGiB: 5 } }
const dialog = () => document.body.querySelector<HTMLElement>('.form-dialog')!
const confirm = () => document.body.querySelector<HTMLButtonElement>('[data-testid="resource-export-confirm"]')
async function open(data: Resource = resource) {
  recordSessionActor('actor')
  const wrapper = mount(ResourceExport, { attachTo: document.body, props: { resource: data, projectId: resource.projectId } })
  await wrapper.get('button').trigger('click')
  await flushPromises()
  return wrapper
}
async function click(text: string) {
  const button = Array.from(dialog().querySelectorAll('button')).find((button) => button.textContent?.trim() === text)
  expect(button, text).toBeDefined()
  button!.click()
  await flushPromises()
}
afterEach(() => {
  recordSessionActor(null)
  syncPendingCommandOwner(null)
  for (const mock of Object.values(sdk)) mock.mockReset()
  vi.mocked(downloadBlob).mockClear()
  document.body.replaceChildren()
})
enableAutoUnmount(afterEach)

describe('resource export', () => {
  it.each(['vm', 'container'] as const)('requires manual shutdown before exporting a running %s', async (kind) => {
    await open({ ...resource, kind, status: 'ready' })
    expect(dialog().textContent).toContain('不会自动停机')
    expect(confirm()).toBeNull()
    expect(sdk.stopResource).not.toHaveBeenCalled()
    expect(sdk.exportResource).not.toHaveBeenCalled()
  })

  it.each([
    { kind: 'task' }, { kind: 'volume' }, { status: 'failed' }, { projectId: 'another-project' },
    { owner: { ...resource.owner, ownerService: 'sandbox' } },
    { owner: { ...resource.owner, ownerService: 'experiment' } },
    { kind: 'container', spec: { private: true } },
    { kind: 'container', spec: { volumes: [{ mountPath: '/var/lib/labweaver', resourceId: 'agent-disk' }] } },
    { kind: 'container', spec: { volumes: [{ mountPath: '/workspace', subPath: 'shared', resourceId: 'vol' }] } },
    { kind: 'container', spec: { volumes: [{ mountPath: '/workspace', resourceId: 'a' }, { mountPath: '/data', resourceId: 'b' }] } },
  ])('offers no export control for excluded resources: %o', (overrides) => {
    const wrapper = mount(ResourceExport, { props: { projectId: resource.projectId, resource: { ...resource, ...overrides } as Resource } })
    expect(wrapper.find('button').exists()).toBe(false)
  })

  it('requires a second user action, follows the receipt and downloads the matching artifact only', async () => {
    sdk.exportResource.mockResolvedValue({ data: accepted })
    sdk.getResourceOperation.mockResolvedValue({ data: operation })
    sdk.getArtifact.mockResolvedValue({ data: artifact })
    const blob = new Blob(['disk'])
    sdk.downloadArtifact.mockResolvedValue({ data: blob })
    await open()
    expect(dialog().textContent).toContain('20 GiB')
    expect(dialog().textContent).toContain('7 天')
    expect(dialog().textContent).toContain('不含数据盘')
    expect(sdk.exportResource).not.toHaveBeenCalled()
    await click('确认导出')
    expect(sdk.exportResource).toHaveBeenCalledWith({ path: { id: resource.resourceId }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.getResourceOperation).toHaveBeenCalledWith({ path: { id: operationId } })
    expect(dialog().textContent).toContain(operationId)
    expect(sdk.getArtifact).toHaveBeenCalledWith(expect.objectContaining({ path: { artifactId: artifact.artifactId } }))
    expect(dialog().textContent).toContain(artifact.sha256)
    expect(sdk.downloadArtifact).not.toHaveBeenCalled()
    await click('下载')
    expect(sdk.downloadArtifact).toHaveBeenCalledWith(expect.objectContaining({ path: { artifactId: artifact.artifactId } }))
    expect(downloadBlob).toHaveBeenCalledWith(blob, 'system.qcow2')
  })

  it('replays an unacknowledged request across reload, but starts a fresh attempt after a terminal failure', async () => {
    sdk.exportResource.mockResolvedValueOnce({ error: {} }).mockResolvedValue({ data: accepted })
    sdk.getResourceOperation.mockResolvedValue({ data: { ...operation, status: 'failed', result: null, detail: '存储空间不足', diagnosticCode: 'capacity_insufficient' } })
    const wrapper = await open()
    await click('确认导出')
    wrapper.unmount()
    await open()
    expect(sdk.exportResource).toHaveBeenCalledTimes(1)
    await click('重试原请求')
    expect(dialog().textContent).toContain('存储空间不足')
    expect(dialog().textContent).toContain('capacity_insufficient')
    await click('重新导出')
    const keys = sdk.exportResource.mock.calls.map(([request]) => request.headers['Idempotency-Key'])
    expect(keys[1]).toBe(keys[0])
    expect(keys[2]).not.toBe(keys[1])
  })

  it('resumes the accepted operation, then retries a status failure without issuing another export', async () => {
    sdk.exportResource.mockResolvedValue({ data: accepted })
    sdk.getResourceOperation.mockResolvedValueOnce({ data: { ...operation, status: 'running' } })
      .mockResolvedValueOnce({ error: { status: 503, detail: '状态暂时不可用' } })
      .mockResolvedValue({ data: operation })
    sdk.getArtifact.mockResolvedValue({ data: { ...artifact, resourceId: 'vm-b' } })
    const wrapper = await open()
    await click('确认导出')
    expect(dialog().textContent).toContain('处理中')
    expect(confirm()).toBeNull()
    wrapper.unmount()
    await open()
    expect(dialog().textContent).toContain('状态暂时不可用')
    await click('重试')
    expect(sdk.exportResource).toHaveBeenCalledTimes(1)
    expect(dialog().textContent).toContain('已阻止下载')
    expect(sdk.downloadArtifact).not.toHaveBeenCalled()
  })

  it('never follows a different operation or fetches a result belonging to another resource', async () => {
    sdk.exportResource.mockResolvedValueOnce({ data: { ...accepted, statusUrl: `https://invalid.example${accepted.statusUrl}` } })
      .mockResolvedValue({ data: accepted })
    sdk.getResourceOperation.mockResolvedValue({ data: { ...operation, resourceId: 'vm-b' } })
    await open()
    await click('确认导出')
    expect(sdk.getResourceOperation).not.toHaveBeenCalled()
    await click('重试原请求')
    expect(dialog().textContent).toContain('操作与导出请求不符')
    expect(sdk.getArtifact).not.toHaveBeenCalled()
  })

  it('discloses the entire local shared directory and explains a write conflict', async () => {
    sdk.getResource.mockResolvedValue({ data: volume })
    sdk.exportResource.mockResolvedValue({ error: { status: 409, diagnosticCode: 'conflict', detail: '其他机器正在写入', requestId: 'req-export' } })
    await open(shared)
    expect(dialog().textContent).toContain('整个项目共享目录')
    expect(dialog().textContent).toContain('5 GiB')
    await click('确认导出')
    expect(dialog().textContent).toContain('其他机器正在写入')
    expect(dialog().textContent).toContain('请停止同项目所有挂载此共享目录的写入者')
    expect(dialog().textContent).toContain('req-export')
  })

  it.each([{ private: true }, { backing: 'network' }, { shared: false }])('blocks an unsupported shared volume %o', async (overrides) => {
    sdk.getResource.mockResolvedValue({ data: { ...volume, spec: { ...volume.spec, ...overrides } } })
    await open(shared)
    expect(dialog().textContent).toContain('仅支持同项目、同集群的本地共享卷')
    expect(confirm()).toBeNull()
  })

  it('filters expired and unrelated historical artifacts and rejects incomplete downloads', async () => {
    sdk.listResourceArtifacts.mockResolvedValueOnce({ data: { items: [
      { ...artifact, artifactId: 'expired', expiresAt: '2000-01-01T00:00:00.000Z' },
      { ...artifact, artifactId: 'other', projectId: 'project-b' },
      { ...artifact, artifactId: 'unrelated', name: 'report.csv' },
    ], nextCursor: 'page2' } }).mockResolvedValue({ data: { items: [artifact], nextCursor: null } })
    sdk.downloadArtifact.mockResolvedValue({ data: new Blob(['bad']) })
    await open()
    await click('查看历史导出')
    expect(dialog().querySelectorAll('li')).toHaveLength(1)
    await click('下载')
    expect(dialog().textContent).toContain('文件大小与产物记录不一致')
    expect(downloadBlob).not.toHaveBeenCalled()
  })
})

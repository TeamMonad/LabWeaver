import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { Image } from '@labweaver/client-sdk'
import ImagesAdminView from '@/views/supervisor/ImagesAdminView.vue'
import { capabilityBadges, sha256File, validateImageWizard } from '@/utils/images'

const listAdminImages = vi.hoisted(() => vi.fn())
const createImage = vi.hoisted(() => vi.fn())
const completeImageUpload = vi.hoisted(() => vi.fn())
const deleteImage = vi.hoisted(() => vi.fn())
const getLxcCatalog = vi.hoisted(() => vi.fn())
const putFileWithProgress = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, listAdminImages, createImage, completeImageUpload, deleteImage, getLxcCatalog }
})
vi.mock('@/utils/upload', () => ({ putFileWithProgress }))

const IMAGE_ID = '0198f3a4-0000-7000-8000-0000000000e1'
const image: Image = {
  imageId: IMAGE_ID,
  name: 'ubuntu-24.04',
  kind: 'container',
  status: 'ready',
  source: { harbor: { reference: 'harbor.example/labweaver/ubuntu@sha256:' + 'a'.repeat(64) } },
  capabilities: { sudo: 'ok', docker: 'unavailable', shell: 'image', tmux: 'ok', uid: 1000, user: 'ubuntu', home: '/home/ubuntu' },
  references: 2,
  revision: 3,
  createdAt: '2026-11-13T08:00:00.000Z',
  sizeBytes: 104857600,
}

/** jsdom Blobs cannot be read; the view only needs size, name and chunked reads. */
function fakeFile(bytes: number[], name = 'alpine.tar') {
  const data = new Uint8Array(bytes)
  return {
    name,
    size: data.length,
    slice: (start: number, end: number) => ({ arrayBuffer: async () => data.slice(start, end).buffer }),
  } as unknown as File
}

function testId(id: string) {
  return document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`)
}

async function typeInto(id: string, value: string) {
  const input = testId(id) as HTMLInputElement
  input.value = value
  input.dispatchEvent(new Event('input'))
  await flushPromises()
}

afterEach(() => {
  for (const mock of [listAdminImages, createImage, completeImageUpload, deleteImage, getLxcCatalog, putFileWithProgress]) mock.mockReset()
  document.body.innerHTML = ''
})

describe('image helpers', () => {
  it('validates the wizard per source', () => {
    const base = { kind: 'container' as const, name: 'x', harborReference: '', uploadFormat: 'docker_archive' as const, file: null, lxcProduct: null }
    expect(validateImageWizard({ ...base, source: 'harbor', harborReference: 'docker.io/library/alpine:3.21' }).harborReference).toBeTruthy()
    expect(validateImageWizard({ ...base, source: 'harbor', harborReference: `harbor.example/team/app@sha256:${'b'.repeat(64)}` })).toEqual({})
    expect(validateImageWizard({ ...base, source: 'upload' }).file).toBeTruthy()
    expect(validateImageWizard({ ...base, source: 'lxc', name: ' ' })).toMatchObject({ name: expect.any(String), lxcProduct: expect.any(String) })
  })

  it('renders selftest capabilities as badges', () => {
    expect(capabilityBadges(image).map((badge) => [badge.label, badge.ok])).toContainEqual(['Docker 不可用', false])
    expect(capabilityBadges({ ...image, capabilities: null })).toEqual([])
  })

  it('hashes a file in chunks to the standard SHA-256', async () => {
    const progress: number[] = []
    // SHA-256("abc")
    expect(await sha256File(fakeFile([0x61, 0x62, 0x63]), (percent) => progress.push(percent)))
      .toBe('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad')
    expect(progress.at(-1)).toBe(100)
  })
})

describe('ImagesAdminView', () => {
  it('lists status, capability badges and reference counts per tab', async () => {
    listAdminImages.mockResolvedValue({ data: { items: [image] }, error: undefined })
    const wrapper = mount(ImagesAdminView, { attachTo: document.body })
    await flushPromises()
    expect(listAdminImages).toHaveBeenCalledWith({ query: { kind: 'container' } })
    expect(wrapper.text()).toContain('可用')
    expect(wrapper.text()).toContain('sudo 可用')
    expect(wrapper.text()).toContain('引用数')

    listAdminImages.mockResolvedValue({ data: { items: [] }, error: undefined })
    await wrapper.get('[data-testid="images-tab-vm_disk"]').trigger('click')
    await flushPromises()
    expect(listAdminImages).toHaveBeenLastCalledWith({ query: { kind: 'vm_disk' } })
    expect(wrapper.find('[data-testid="source-harbor"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('shows validation errors without calling the API', async () => {
    listAdminImages.mockResolvedValue({ data: { items: [] }, error: undefined })
    const wrapper = mount(ImagesAdminView, { attachTo: document.body })
    await flushPromises()
    await typeInto('image-harbor', 'alpine:latest')
    await wrapper.get('[data-testid="image-submit"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('名称为 1–128 个可打印字符')
    expect(wrapper.text()).toContain('@sha256:<64 位小写十六进制>')
    expect(createImage).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('hashes, creates, PUTs to the returned URL with progress and completes an upload', async () => {
    listAdminImages.mockResolvedValue({ data: { items: [] }, error: undefined })
    createImage.mockResolvedValue({
      data: { image: { ...image, status: 'importing' }, upload: { url: 'https://s3.example/put?sig=1', requiredHeaders: { 'content-length': '3' }, expiresAt: '2026-11-13T09:00:00.000Z' } },
      error: undefined,
    })
    putFileWithProgress.mockImplementation(async (_file: Blob, _url: string, _headers: Record<string, string>, onProgress: (n: number) => void) => {
      onProgress(50)
      return { etag: null }
    })
    completeImageUpload.mockResolvedValue({ data: image, error: undefined })
    const wrapper = mount(ImagesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="source-upload"]').setValue(true)
    const fileInput = wrapper.get('[data-testid="image-file"]')
    Object.defineProperty(fileInput.element, 'files', { value: [fakeFile([0x61, 0x62, 0x63])] })
    await fileInput.trigger('change')
    await wrapper.get('[data-testid="image-submit"]').trigger('click')
    await flushPromises()

    expect(createImage).toHaveBeenCalledWith(expect.objectContaining({
      body: { kind: 'container', name: 'alpine.tar', source: { upload: { format: 'docker_archive', sha256: 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', sizeBytes: 3 } } },
    }))
    expect(putFileWithProgress).toHaveBeenCalledWith(expect.anything(), 'https://s3.example/put?sig=1', { 'content-length': '3' }, expect.any(Function), expect.any(AbortSignal))
    expect(completeImageUpload).toHaveBeenCalledWith({ path: { id: IMAGE_ID } })
    wrapper.unmount()
  })

  it('creates an lxc import pinned to the catalog version', async () => {
    listAdminImages.mockResolvedValue({ data: { items: [] }, error: undefined })
    getLxcCatalog.mockResolvedValue({ data: { items: [{ product: 'ubuntu:noble:amd64:default', os: 'Ubuntu', release: 'noble', variant: 'default', latestVersion: '20261112_07:42', size: 123456, sha256: 'c'.repeat(64) }] }, error: undefined })
    createImage.mockResolvedValue({ data: { image: { ...image, status: 'importing' } }, error: undefined })
    const wrapper = mount(ImagesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="source-lxc"]').setValue(true)
    await flushPromises()
    expect(getLxcCatalog).toHaveBeenCalledWith({ query: { kind: 'container' } })
    await wrapper.get('[data-testid="lxc-ubuntu:noble:amd64:default"]').setValue(true)
    await wrapper.get('[data-testid="image-submit"]').trigger('click')
    await flushPromises()
    expect(createImage).toHaveBeenCalledWith(expect.objectContaining({
      body: { kind: 'container', name: 'Ubuntu noble default', source: { lxc: { product: 'ubuntu:noble:amd64:default', version: '20261112_07:42' } } },
    }))
    expect(wrapper.find('[data-testid="lxc-vm-disk-warning"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('warns that an lxc VM disk cannot be used to create a VM', async () => {
    listAdminImages.mockResolvedValue({ data: { items: [{ ...image, kind: 'vm_disk', source: { lxc: { product: 'ubuntu:noble:amd64:cloud' } } }] }, error: undefined })
    getLxcCatalog.mockResolvedValue({ data: { items: [] }, error: undefined })
    const wrapper = mount(ImagesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="images-tab-vm_disk"]').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="image-lxc-vm-disk"]').exists()).toBe(true)
    await wrapper.get('[data-testid="source-lxc"]').setValue(true)
    await flushPromises()
    expect(wrapper.find('[data-testid="lxc-vm-disk-warning"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('shows the resources a 409 delete names', async () => {
    listAdminImages.mockResolvedValue({ data: { items: [image] }, error: undefined })
    deleteImage.mockResolvedValue({
      data: undefined,
      error: {
        type: 'urn:labweaver:problem:conflict', title: 'conflict', status: 409, instance: 'urn:x', requestId: 'req-2', retryable: false,
        diagnosticCode: 'conflict', detail: 'Live resources use this image',
        violations: [{ field: 'resourceId', code: 'conflict', message: '0198f3a4-0000-7000-8000-0000000000f1' }],
      },
    })
    const wrapper = mount(ImagesAdminView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '删除')?.trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除').at(-1)?.click()
    await flushPromises()

    expect(deleteImage).toHaveBeenCalledWith({ path: { id: IMAGE_ID } })
    const failure = wrapper.get('[data-testid="image-delete-failure"]')
    expect(failure.text()).toContain('Live resources use this image')
    expect(failure.text()).toContain('资源 0198f3a4-0000-7000-8000-0000000000f1')
    wrapper.unmount()
  })
})

import { File } from 'node:buffer'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { DOMWrapper, flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import ImagesAdminView from '@/views/supervisor/ImagesAdminView.vue'

const sdk = vi.hoisted(() => ({ listAdminImages: vi.fn(), createImage: vi.fn(), updateImage: vi.fn() }))
vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...await importOriginal<typeof Sdk>(), ...sdk }))

const disk = {
  imageId: '0198f3a4-0000-7000-8000-0000000000e9', name: 'Cloud disk', kind: 'vm_disk', status: 'ready',
  source: { upload: { format: 'qcow2', sha256: 'a'.repeat(64), sizeBytes: 1024 } },
  revision: 7, references: 0, projectId: '0198f3a4-0000-7000-8000-0000000000b1', createdAt: '2026-11-13T00:00:00Z',
  vmCapabilities: { defaultUser: 'debian', guestAgent: true },
} satisfies Sdk.Image
const conflict = { error: { status: 409, diagnosticCode: 'conflict', detail: 'Image changed', retryable: false } }

async function showDisks() {
  sdk.listAdminImages.mockResolvedValueOnce({ data: { items: [] } }).mockResolvedValue({ data: { items: [
    disk, { ...disk, imageId: 'lxc', name: 'LXC', source: { lxc: { product: 'lxc-product' } }, vmCapabilities: null },
  ] } })
  const wrapper = mount(ImagesAdminView, { attachTo: document.body })
  await flushPromises()
  expect(wrapper.find('input[name="declareUser"]').exists()).toBe(false)
  await wrapper.get('[data-testid="images-tab-vm_disk"]').trigger('click')
  await flushPromises()
  return wrapper
}

afterEach(() => {
  vi.resetAllMocks()
  document.body.innerHTML = ''
})

describe('VM image access declarations', () => {
  it('omits unknown capabilities and only sends a valid declaration for the selected disk file', async () => {
    sdk.createImage.mockResolvedValue(conflict)
    const wrapper = await showDisks()
    const file = wrapper.get('input[type="file"]')
    const files = [new File(['disk'], 'cloud.qcow2')]
    Object.defineProperty(file.element, 'files', { value: files })
    await file.trigger('change')
    const form = wrapper.get('form')
    await form.trigger('submit')
    await flushPromises()
    expect(sdk.createImage.mock.calls[0][0].body).not.toHaveProperty('vmCapabilities')

    await form.get('[name="declareUser"]').setValue(true)
    const user = form.get('[name="defaultUser"]')
    expect(user.attributes('aria-invalid')).toBe('false')
    for (const invalid of ['', 'root', 'user;exit', 'bad name', 'Upper', '2invalid', 'a'.repeat(33)]) {
      await user.setValue(invalid)
      await form.trigger('submit')
      expect(user.attributes('aria-invalid')).toBe('true')
      expect(document.activeElement).toBe(user.element)
    }
    expect(sdk.createImage).toHaveBeenCalledTimes(1)
    await user.setValue('cloud-user_2')
    expect(user.attributes('aria-invalid')).toBe('false')
    await form.get('[name="guestAgent"]').setValue(true)
    await form.trigger('submit')
    await flushPromises()
    expect(sdk.createImage.mock.calls[1][0].body.vmCapabilities).toEqual({ defaultUser: 'cloud-user_2', guestAgent: true })

    files[0] = new File(['replacement'], 'other.qcow2')
    await file.trigger('change')
    await form.trigger('submit')
    await flushPromises()
    expect(sdk.createImage.mock.calls[2][0].body).not.toHaveProperty('vmCapabilities')
    wrapper.unmount()
  })

  it('does not mutate the listed declaration on conflict and can save a NoCloud user or clear the declaration', async () => {
    const wrapper = await showDisks()
    const edit = wrapper.get('button[aria-label="编辑登录设置：Cloud disk"]')
    expect(wrapper.find('button[aria-label="编辑登录设置：LXC"]').exists()).toBe(false)
    await edit.trigger('click')
    await flushPromises()
    const form = new DOMWrapper(document.querySelector<HTMLFormElement>('#vm-access-form')!)
    await form.get('[name="defaultUser"]').setValue('cloud')
    await form.get('[name="guestAgent"]').setValue(false)
    sdk.updateImage.mockResolvedValueOnce(conflict)
    await form.trigger('submit')
    await flushPromises()
    expect(form.find('[role="alert"]').exists()).toBe(true)
    expect(wrapper.get('table').text()).toContain('debian')
    const vmCapabilities = { defaultUser: 'cloud', guestAgent: false }
    sdk.updateImage.mockResolvedValueOnce({ data: { ...disk, revision: 8, vmCapabilities } })
    await form.trigger('submit')
    await flushPromises()
    expect(sdk.updateImage).toHaveBeenLastCalledWith({ path: { id: disk.imageId }, headers: { 'If-Match': '"7"' }, body: { vmCapabilities } })
    expect(wrapper.get('table').text()).toContain('登录用户 cloud')
    expect(wrapper.get('table').text()).toContain('NoCloud')

    await edit.trigger('click')
    await flushPromises()
    const reopened = new DOMWrapper(document.querySelector<HTMLFormElement>('#vm-access-form')!)
    await reopened.get('[name="declareUser"]').setValue(false)
    sdk.updateImage.mockResolvedValueOnce({ data: { ...disk, revision: 9, vmCapabilities: null } })
    await reopened.trigger('submit')
    await flushPromises()
    expect(sdk.updateImage).toHaveBeenLastCalledWith({ path: { id: disk.imageId }, headers: { 'If-Match': '"8"' }, body: { vmCapabilities: null } })
    expect(wrapper.get('table').text()).toContain('登录用户未声明')
    wrapper.unmount()
  })
})

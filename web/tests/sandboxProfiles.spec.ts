import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { Image, NodeGroup, SandboxProfile } from '@labweaver/client-sdk'
import SandboxSettingsView from '@/views/supervisor/SandboxSettingsView.vue'
import { gpuGroups, profileProblemErrors, validateProfileForm, emptyProfileForm, type ProfileForm } from '@/utils/sandboxProfile'

const listSandboxProfiles = vi.hoisted(() => vi.fn())
const createSandboxProfile = vi.hoisted(() => vi.fn())
const updateSandboxProfile = vi.hoisted(() => vi.fn())
const listImages = vi.hoisted(() => vi.fn())
const listNodeGroups = vi.hoisted(() => vi.fn())
const listEgressPolicySummaries = vi.hoisted(() => vi.fn())
const deleteSandboxProfile = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, listSandboxProfiles, createSandboxProfile, updateSandboxProfile, listImages, listNodeGroups, listEgressPolicySummaries, deleteSandboxProfile }
})

const IMAGE_ID = '0198f3a4-0000-7000-8000-0000000000e1'
const ubuntu: Image = {
  imageId: IMAGE_ID,
  name: 'ubuntu-24.04',
  kind: 'container',
  status: 'ready',
  source: { builtin: { name: 'ubuntu-24.04' } },
  capabilities: { sudo: 'ok', docker: 'unavailable', shell: 'image', tmux: 'ok', uid: 1000, user: 'ubuntu', home: '/home/ubuntu' },
  references: 0,
  revision: 1,
  createdAt: '2026-11-13T08:00:00.000Z',
}
const importing: Image = { ...ubuntu, imageId: '0198f3a4-0000-7000-8000-0000000000e2', name: 'importing', status: 'importing' }
const groups: NodeGroup[] = [
  { name: 'general', nodes: ['dase-97'], gpu: [] },
  { name: 'gpu-p40', nodes: ['dase-158'], gpu: [{ model: 'Tesla-P40', mode: 'time_slice', allocatable: 4 }] },
]
const profile: SandboxProfile = {
  name: 'ubuntu-24.04', revision: 2, imageId: IMAGE_ID, cpu: '1', memory: '2Gi', diskGiB: 5, sudo: true, dockerMode: 'none', egressPolicy: 'public-web',
  maxTimeoutSeconds: 3600, idleDefaultSeconds: 1800, idleMaxSeconds: 7200, lifetimeDefaultSeconds: 14400, lifetimeMaxSeconds: 86400, maxActivePerSubject: 2, enabled: true,
}

type ViewState = { form: ProfileForm }

function mockOptions() {
  listSandboxProfiles.mockResolvedValue({ data: { items: [profile], nextCursor: null }, error: undefined })
  listImages.mockResolvedValue({ data: { items: [ubuntu, importing] }, error: undefined })
  listNodeGroups.mockResolvedValue({ data: { items: groups }, error: undefined })
  listEgressPolicySummaries.mockResolvedValue({ data: { items: [{ name: 'public-web', mode: 'public', description: '' }] }, error: undefined })
}

afterEach(() => {
  for (const mock of [listSandboxProfiles, createSandboxProfile, updateSandboxProfile, listImages, listNodeGroups, listEgressPolicySummaries, deleteSandboxProfile]) mock.mockReset()
  document.body.innerHTML = ''
})

describe('profile helpers', () => {
  it('rejects privileged Docker and capabilities the image lacks', () => {
    const base = { ...emptyProfileForm(), name: 'p', imageId: IMAGE_ID, egressPolicy: 'public-web' }
    expect(validateProfileForm({ ...base, dockerMode: 'privileged' }, 1, ubuntu)).toMatchObject({ errors: { dockerMode: expect.stringContaining('不提供特权') } })
    expect(validateProfileForm({ ...base, dockerMode: 'rootless' }, 1, ubuntu)).toMatchObject({ errors: { dockerMode: expect.stringContaining('Docker 可用') } })
    expect(validateProfileForm({ ...base, gpuMode: 'time_slice', gpuCount: '3' }, 1, ubuntu))
      .toMatchObject({ profile: { gpu: { mode: 'time_slice', count: 1 }, nodeGroup: null, dockerMode: 'none' } })
  })

  it('applies the server bounds on cpu, memory, lifetime, idle and concurrency', () => {
    const base = { ...emptyProfileForm(), name: 'p', imageId: IMAGE_ID, egressPolicy: 'public-web' }
    const tooSmall = validateProfileForm({ ...base, cpu: '50m', memory: '128Mi' }, 1, ubuntu)
    expect('errors' in tooSmall && Object.keys(tooSmall.errors).sort()).toEqual(['cpu', 'memory'])
    expect(validateProfileForm({ ...base, cpu: '100m', memory: '256Mi' }, 1, ubuntu)).toHaveProperty('profile')
    expect(validateProfileForm({ ...base, lifetimeMaxSeconds: '90000' }, 1, ubuntu)).toMatchObject({ errors: { lifetimeMaxSeconds: expect.stringContaining('86400') } })
    expect(validateProfileForm({ ...base, idleMaxSeconds: '7200', idleDefaultSeconds: '600', lifetimeDefaultSeconds: '1800', lifetimeMaxSeconds: '3600' }, 1, ubuntu))
      .toMatchObject({ errors: { idleMaxSeconds: expect.any(String) } })
    expect(validateProfileForm({ ...base, maxActivePerSubject: '101' }, 1, ubuntu)).toMatchObject({ errors: { maxActivePerSubject: expect.stringContaining('100') } })
    expect(validateProfileForm({ ...base, diskGiB: '1025' }, 1, ubuntu)).toMatchObject({ errors: { diskGiB: expect.stringContaining('1024') } })
  })

  it('lists node groups by GPU mode and maps relayed problems to fields', () => {
    expect(gpuGroups(groups, 'time_slice', '')).toEqual(['gpu-p40'])
    expect(gpuGroups(groups, 'exclusive', '')).toEqual([])
    expect(gpuGroups(groups, 'time_slice', 'general')).toEqual([])
    const form = { ...emptyProfileForm(), cpu: '1', memory: '128Mi' }
    const fields = (code: string, detail: string) => Object.keys(profileProblemErrors(code, detail, form, 'm') ?? {}).sort()
    expect(fields('image_capability_missing', 'Image selftest did not report sudo=ok')).toEqual(['sudo'])
    expect(fields('capability_unavailable', 'No node in the group provides the requested GPU mode')).toEqual(['gpuMode'])
    expect(fields('egress_unavailable', 'No direct-egress node')).toEqual(['egressPolicy'])
    expect(profileProblemErrors('conflict', 'stale', form, 'm')).toBeNull()
    // The minimum rejection lands on the field that is below the minimum, here memory only.
    expect(fields('invalid_argument', 'cpu must be at least 100m and memory at least 256Mi')).toEqual(['memory'])
    expect(fields('invalid_argument', 'No ready node in the node group can fit the requested cpu and memory')).toEqual(['cpu', 'memory'])
  })
})

describe('SandboxSettingsView (运行规格)', () => {
  it('offers only ready container images and disables privileged Docker and unavailable GPU modes', async () => {
    mockOptions()
    const wrapper = mount(SandboxSettingsView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '新建规格')?.trigger('click')
    await flushPromises()

    expect(listImages).toHaveBeenCalledWith({ query: { kind: 'container' } })
    const imageOptions = [...document.body.querySelectorAll('option')].map((option) => option.textContent?.trim())
    expect(imageOptions).toContain('ubuntu-24.04')
    expect(imageOptions).not.toContain('importing')
    const privileged = [...document.body.querySelectorAll('option')].find((option) => option.textContent?.includes('特权 Docker'))
    expect(privileged?.disabled).toBe(true)
    expect((wrapper.get('[data-testid="profile-gpu-exclusive"]').element as HTMLInputElement).disabled).toBe(true)
    expect((wrapper.get('[data-testid="profile-gpu-time-slice"]').element as HTMLInputElement).disabled).toBe(false)
    expect(wrapper.text()).toContain('gpu-p40')

    ;(wrapper.vm as unknown as ViewState).form.imageId = IMAGE_ID
    await flushPromises()
    expect(wrapper.get('[data-testid="profile-image-capabilities"]').text()).toContain('Docker 不可用')
    wrapper.unmount()
  })

  it('shows client validation errors on their fields', async () => {
    mockOptions()
    const wrapper = mount(SandboxSettingsView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '新建规格')?.trigger('click')
    await wrapper.get('[data-testid="profile-name"]').setValue('Bad Name')
    await wrapper.get('[data-testid="profile-cpu"]').setValue('1.5')
    await wrapper.get('[data-testid="profile-save"]').trigger('click')
    await flushPromises()

    expect(wrapper.get('[data-testid="error-name"]').text()).toContain('小写字母')
    expect(wrapper.get('[data-testid="error-imageId"]').text()).toContain('选择一个可用的容器镜像')
    expect(wrapper.get('[data-testid="error-cpu"]').text()).toContain('使用整数或 m 单位')
    expect(wrapper.get('[data-testid="error-egressPolicy"]').text()).toContain('出网策略')
    expect(createSandboxProfile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('puts a relayed 422 image_capability_missing on the sudo field and a 409 conflict in the banner', async () => {
    mockOptions()
    const problem = (status: number, diagnosticCode: string, detail: string) => ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-p', retryable: false, diagnosticCode, detail })
    updateSandboxProfile
      .mockResolvedValueOnce({ data: undefined, error: problem(422, 'image_capability_missing', 'Image selftest did not report sudo=ok') })
      .mockResolvedValueOnce({ data: undefined, error: problem(409, 'conflict', 'If-Match revision is stale') })
    const wrapper = mount(SandboxSettingsView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text().startsWith('ubuntu-24.04'))?.trigger('click')
    await flushPromises()
    await wrapper.get('[data-testid="profile-save"]').trigger('click')
    await flushPromises()

    expect(updateSandboxProfile).toHaveBeenCalledWith(expect.objectContaining({
      path: { name: 'ubuntu-24.04' },
      headers: expect.objectContaining({ 'If-Match': '"2"' }),
      body: expect.objectContaining({ imageId: IMAGE_ID, sudo: true, dockerMode: 'none', egressPolicy: 'public-web', gpu: null }),
    }))
    expect(wrapper.get('[data-testid="error-sudo"]').text()).toContain('sudo')

    await wrapper.get('[data-testid="profile-save"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('If-Match revision is stale')
    expect(wrapper.text()).toContain('数据已被其他操作更新')
    wrapper.unmount()
  })

  it('puts a 422 node-fit rejection on the cpu and memory fields in Chinese with the server detail', async () => {
    mockOptions()
    const detail = 'No ready node in the node group can fit the requested cpu and memory'
    updateSandboxProfile.mockResolvedValueOnce({
      data: undefined,
      error: { status: 422, retryable: false, diagnosticCode: 'invalid_argument', detail },
    })
    const wrapper = mount(SandboxSettingsView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text().startsWith('ubuntu-24.04'))?.trigger('click')
    await wrapper.get('[data-testid="profile-cpu"]').setValue('200')
    await wrapper.get('[data-testid="profile-save"]').trigger('click')
    await flushPromises()

    expect(updateSandboxProfile).toHaveBeenCalledWith(expect.objectContaining({ body: expect.objectContaining({ cpu: '200' }) }))
    for (const field of ['cpu', 'memory']) {
      const error = wrapper.get(`[data-testid="error-${field}"]`).text()
      expect(error).toMatch(/[\u4e00-\u9fff]/)
      expect(error).toContain(`（${detail}）`)
    }
    wrapper.unmount()
  })

  it('deletes a profile after confirmation and lists the sessions that still use it on 409 profile_in_use', async () => {
    mockOptions()
    const SESSION = '0198f3a4-0000-7000-8000-0000000000f1'
    deleteSandboxProfile
      .mockResolvedValueOnce({
        data: undefined,
        error: { status: 409, retryable: false, diagnosticCode: 'profile_in_use', detail: 'Profile is used by active sessions', violations: [{ field: 'sandboxId', message: SESSION }] },
      })
      .mockResolvedValueOnce({ data: undefined, error: undefined })
    const wrapper = mount(SandboxSettingsView, { attachTo: document.body })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text().startsWith('ubuntu-24.04'))?.trigger('click')
    await wrapper.get('[data-testid="profile-delete"]').trigger('click')
    await flushPromises()
    expect(document.body.querySelector('.confirm-dialog__description')).not.toBeNull()
    ;[...document.body.querySelectorAll('button')].find((button) => button.textContent?.trim() === '删除')?.click()
    await flushPromises()

    expect(deleteSandboxProfile).toHaveBeenCalledWith({ path: { name: 'ubuntu-24.04' }, headers: expect.objectContaining({ 'If-Match': '"2"' }) })
    const failure = wrapper.get('[data-testid="profile-delete-failure"]')
    expect(failure.get('.diagnostic-code').text()).toBe('profile_in_use')
    expect(failure.find('.diagnostic-next-step').exists()).toBe(true)
    expect(failure.text()).toContain(`会话 ${SESSION}`)

    listSandboxProfiles.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    await wrapper.get('[data-testid="profile-delete"]').trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll('button')].find((button) => button.textContent?.trim() === '删除')?.click()
    await flushPromises()
    expect(deleteSandboxProfile).toHaveBeenCalledTimes(2)
    expect(wrapper.get('[data-testid="profile-deleted"]').text()).toContain('规格 ubuntu-24.04 已删除')
    expect(wrapper.find('[data-testid="profile-save"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('还没有规格。')
    wrapper.unmount()
  })
})

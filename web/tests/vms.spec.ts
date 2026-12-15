import { afterEach, describe, expect, it, vi } from 'vitest'
import NoVncConsole from '@/components/console/NoVncConsole.vue'
import XtermConsole from '@/components/console/XtermConsole.vue'
import { flushPromises, mount } from '@vue/test-utils'
import type { NodeGroup, Resource } from '@labweaver/client-sdk'
import VmListView from '@/views/resources/VmListView.vue'
import VmDetailView from '@/views/resources/VmDetailView.vue'
import VmsAdminView from '@/views/supervisor/VmsAdminView.vue'
import { COURSE_VM_DISK_REASON, passthroughGroups, validateVmForm, emptyVmForm, vmCapacitySummary, vmDiskReason, vmProblemField, vmQuotaSummary, vmStateLabel, type VmForm } from '@/utils/vms'

const sdk = vi.hoisted(() => ({
  listResources: vi.fn(),
  createResource: vi.fn(),
  getResource: vi.fn(),
  startResource: vi.fn(),
  stopResource: vi.fn(),
  deleteResource: vi.fn(),
  getResourceOperation: vi.fn(),
  createResourceConsole: vi.fn(),
  connectConsole: vi.fn(),
  listImages: vi.fn(),
  listSshKeys: vi.fn(),
  listNodeGroups: vi.fn(),
  listEgressPolicySummaries: vi.fn(),
  listClusters: vi.fn(),
}))
const projectState = vi.hoisted(() => ({ role: 'editor' as string }))
const routeState = vi.hoisted(() => ({ params: { resourceId: '' } as Record<string, string>, query: {} as Record<string, string> }))
const socketFactory = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>()
  return { ...actual, useRouter: () => ({ push: vi.fn() }), useRoute: () => routeState, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({
    selectedProjectId: PROJECT,
    selectedProject: { id: PROJECT, effectiveRole: projectState.role },
    projects: { kind: 'success', data: [{ id: PROJECT, name: '操作系统课题组' }] },
  }),
}))
vi.mock('@/console/socket', () => ({ createWebSocketConsoleSocket: socketFactory }))

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const CLUSTER = '0198f3a4-0000-7000-8000-0000000000c9'
const IMAGE = '0198f3a4-0000-7000-8000-0000000000e9'
const LXC_IMAGE = '0198f3a4-0000-7000-8000-0000000000ea'
const AGENT_IMAGE = '0198f3a4-0000-7000-8000-0000000000eb'
const COURSE_IMAGE = '0198f3a4-0000-7000-8000-0000000000ec'
const VM_ID = '0198f3a4-0000-7000-8000-0000000000d7'
const OP = '0198f3a4-0000-7000-8000-0000000000aa'

const vm: Resource = {
  resourceId: VM_ID,
  projectId: PROJECT,
  clusterId: CLUSTER,
  billingProjectId: PROJECT,
  kind: 'vm',
  status: 'ready',
  revision: 2,
  createdAt: '2026-11-14T08:00:00.000Z',
  owner: { projectId: PROJECT, ownerService: 'project', ownerId: PROJECT },
  conditions: [],
  references: [],
  spec: { imageId: IMAGE, cpu: 2, memory: '4Gi', systemDiskGiB: 20, egressPolicy: 'public-web', gpu: { mode: 'vm_passthrough', count: 1 } },
  observation: { phase: 'Running', nodeName: 'dase-97', ipAddresses: ['10.0.1.5'] },
}
const QUOTA_MESSAGE = 'pods "virt-launcher-r-x-abcde" is forbidden: exceeded quota: project, requested: requests.memory=4362Mi, used: requests.memory=6Gi, limited: requests.memory=8Gi'
const waitingVm: Resource = { ...vm, status: 'creating', observation: { phase: 'Pending', reason: 'quota_exceeded', message: QUOTA_MESSAGE } }
const groups: NodeGroup[] = [
  { name: 'general', nodes: ['dase-158'], gpu: [] },
  { name: 'gpu-v100', nodes: ['dase-97'], gpu: [{ model: 'Tesla V100', mode: 'vm_passthrough', allocatable: 1 }] },
]
const problem = (status: number, diagnosticCode: string, detail: string, violations: { field: string; code: string; message: string }[] = []) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-v', retryable: false, diagnosticCode, detail, violations })

const stubs = { NoVncConsole: true, XtermConsole: true }

function mockOptions(nodeGroups: NodeGroup[] = groups) {
  sdk.listSshKeys.mockResolvedValue({ data: [] })
  sdk.listImages.mockResolvedValue({ data: { items: [
    { imageId: IMAGE, name: 'Ubuntu 24.04 cloud', kind: 'vm_disk', status: 'ready', source: { upload: { format: 'qcow2', sha256: 'a'.repeat(64), sizeBytes: 3 << 30 } }, references: 0, revision: 1, createdAt: '2026-11-13T00:00:00.000Z', sizeBytes: 3 << 30 },
    { imageId: LXC_IMAGE, name: 'ubuntu noble lxc', kind: 'vm_disk', status: 'ready', source: { lxc: { product: 'ubuntu:noble:amd64:cloud' } }, references: 0, revision: 1, createdAt: '2026-11-13T00:00:00.000Z', sizeBytes: 1 << 30 },
    { imageId: AGENT_IMAGE, name: 'Managed guest', kind: 'vm_disk', status: 'ready', source: { upload: { format: 'qcow2' } }, vmCapabilities: { defaultUser: 'cloud-user', guestAgent: true } },
    { imageId: COURSE_IMAGE, name: 'Routing lab disk', kind: 'vm_disk', status: 'ready', source: { upload: { format: 'qcow2' } }, vmCapabilities: { defaultUser: 'lw-student', guestAgent: false } },
  ] }, error: undefined })
  sdk.listNodeGroups.mockResolvedValue({ data: { items: nodeGroups }, error: undefined })
  sdk.listEgressPolicySummaries.mockResolvedValue({ data: { items: [{ name: 'public-web', mode: 'public', description: '' }] }, error: undefined })
  sdk.listClusters.mockResolvedValue({ data: { items: [{ id: CLUSTER, name: 'primary', status: 'ready' }], nextCursor: null }, error: undefined })
  sdk.listResources.mockImplementation(async ({ query }: { query: { kind: string } }) => ({ data: { items: query.kind === 'vm' ? [vm] : [], nextCursor: null }, error: undefined }))
}

afterEach(() => {
  for (const mock of [...Object.values(sdk), socketFactory]) mock.mockReset()
  projectState.role = 'editor'
  routeState.params = { resourceId: '' }
  routeState.query = {}
  document.body.innerHTML = ''
})

describe('vm helpers', () => {
  const valid: VmForm = { ...emptyVmForm(), imageId: IMAGE, egressPolicy: 'public-web' }

  it('applies the server shape rules', () => {
    const result = validateVmForm({ ...valid, cpu: '0', memory: '4GB', systemDiskGiB: '5000' })
    expect(Object.keys('errors' in result ? result.errors : {}).sort()).toEqual(['cpu', 'memory', 'systemDiskGiB'])
  })

  it('builds a VM spec with the Pod network first and passthrough only when asked', () => {
    expect(validateVmForm({ ...valid, networks: ['n1'], gpuPassthrough: true, nodeGroup: 'gpu-v100' })).toEqual({
      spec: {
        imageId: IMAGE, cpu: 2, memory: '4Gi', systemDiskGiB: 20, egressPolicy: 'public-web', start: true, nodeGroup: 'gpu-v100',
        interfaces: [{ name: 'default' }, { name: 'net1', networkId: 'n1' }],
        gpu: { mode: 'vm_passthrough', count: 1 },
      },
    })
    expect(passthroughGroups(groups, '')).toEqual(['gpu-v100'])
    expect(passthroughGroups(groups, 'general')).toEqual([])
  })

  it('labels a creating VM held by the project quota as waiting for quota', () => {
    expect(vmStateLabel(waitingVm)).toBe('等待配额')
    expect(vmStateLabel({ ...waitingVm, observation: { phase: 'Pending' } })).toBe('创建中')
    expect(vmStateLabel(vm)).toBe('运行中')
  })

  it('labels a VM no node can take yet and names the busy passthrough GPU', () => {
    const message = '0/3 nodes are available: 1 Insufficient nvidia.com/GV100GL_Tesla_V100_SXM2_32GB, 2 node(s) didn\'t match selector.'
    const pending = { ...waitingVm, observation: { phase: 'Scheduling', reason: 'Unschedulable', message } }
    expect(vmStateLabel(pending)).toBe('等待资源')
    expect(vmCapacitySummary(message)).toMatch(/^直通 GPU 都在使用中，资源释放后自动启动/)
    expect(vmCapacitySummary('0/3 nodes are available: 3 Insufficient memory.')).toMatch(/^内存不足/)
  })

  it('names the short project quota without the raw KubeVirt text', () => {
    const summaries = ['requests.cpu=2', 'requests.memory=1Gi', 'requests.storage=20Gi', 'count/virtualmachines.kubevirt.io=3', 'something else']
      .map((part) => vmQuotaSummary(`exceeded quota: project, requested: ${part}`))
    expect(new Set(summaries).size).toBe(summaries.length)
    expect(summaries.at(-1)).toBe(vmQuotaSummary(null))
    for (const summary of summaries) expect(summary).not.toMatch(/requests\.|exceeded|virt-launcher/)
  })

  it('reserves the course routing login exactly and keeps every other disk usable', () => {
    const disk = { kind: 'vm_disk' as const, source: { upload: { format: 'qcow2' as const, sha256: 'a'.repeat(64), sizeBytes: 4096 } } }
    expect(vmDiskReason(disk)).toBeNull()
    expect(vmDiskReason({ ...disk, vmCapabilities: { defaultUser: 'cloud-user', guestAgent: true } })).toBeNull()
    for (const defaultUser of ['lw-student2', 'LW-Student', 'student']) {
      expect(vmDiskReason({ ...disk, vmCapabilities: { defaultUser, guestAgent: false } })).toBeNull()
    }
    // The backend refuses the reserved login for an ordinary VM whether or not a guest agent is declared.
    for (const guestAgent of [false, true]) {
      expect(vmDiskReason({ ...disk, vmCapabilities: { defaultUser: 'lw-student', guestAgent } })).toBe(COURSE_VM_DISK_REASON)
    }
  })

  it('maps the lxc VM disk rejection to the image field in Chinese', () => {
    const target = vmProblemField('capability_unavailable', 'LXC VM images ship no SSH server and need UEFI; import the official Ubuntu cloud image instead')
    expect(target?.field).toBe('imageId')
    expect(target?.message).toMatch(/[\u4e00-\u9fff]/)
  })
})

describe('VmListView', () => {
  it('lists VMs with node, IP and GPU and only offers passthrough when a node group has it', async () => {
    mockOptions()
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.listResources).toHaveBeenCalledWith({ query: { projectId: PROJECT, kind: 'vm', limit: 50 } })
    expect(sdk.listImages).toHaveBeenCalledWith({ query: { kind: 'vm_disk', projectId: PROJECT } })
    expect(wrapper.text()).toContain('dase-97')
    expect(wrapper.text()).toContain('10.0.1.5')
    expect(wrapper.text()).toContain('VM 直通 ×1')
    expect(wrapper.find('[data-testid="vm-gpu-row"]').text()).toContain('gpu-v100')
    wrapper.unmount()

    mockOptions([groups[0]])
    const withoutGpu = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    expect(withoutGpu.find('[data-testid="vm-gpu-row"]').exists()).toBe(false)
    withoutGpu.unmount()
  })

  it('says which quota a VM waits for without the raw text, and the hint only to operating roles', async () => {
    for (const role of ['editor', 'viewer', 'platform_admin']) {
      projectState.role = role
      mockOptions()
      sdk.listResources.mockImplementation(async ({ query }: { query: { kind: string } }) => ({ data: { items: query.kind === 'vm' ? [waitingVm] : [], nextCursor: null }, error: undefined }))
      const wrapper = mount(VmListView, { attachTo: document.body })
      await flushPromises()
      const reason = wrapper.get('[data-testid="vm-quota-reason"]')
      expect(reason.get('[data-testid="vm-quota-summary"]').text()).toContain(vmQuotaSummary(QUOTA_MESSAGE))
      expect(reason.get('[data-testid="vm-quota-summary"]').text().includes('停止或删除其他资源')).toBe(role !== 'viewer')
      expect(reason.find('[data-testid="vm-quota-raw"]').exists()).toBe(role === 'platform_admin')
      if (role !== 'platform_admin') expect(wrapper.text()).not.toContain('exceeded quota')
      wrapper.unmount()
    }
  })

  it('shows lxc VM disks as disabled with the reason', async () => {
    mockOptions()
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    const images = wrapper.get('[data-testid="vm-image"]')
    expect((images.get(`option[value="${LXC_IMAGE}"]`).element as HTMLOptionElement).disabled).toBe(true)
    expect((images.get(`option[value="${IMAGE}"]`).element as HTMLOptionElement).disabled).toBe(false)
    expect(wrapper.find('[data-testid="vm-image-lxc-hint"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('never offers the course routing disk to an ordinary VM yet still creates one from a usable disk', async () => {
    mockOptions()
    sdk.createResource.mockResolvedValue({ error: problem(403, 'forbidden', 'forbidden') })
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    const select = wrapper.get('[data-testid="vm-image"]')
    const option = (id: string) => select.get(`option[value="${id}"]`).element as HTMLOptionElement
    expect(option(COURSE_IMAGE).disabled).toBe(true)
    expect(option(COURSE_IMAGE).textContent).toContain(COURSE_VM_DISK_REASON)
    expect(option(IMAGE).disabled).toBe(false)
    expect(option(AGENT_IMAGE).disabled).toBe(false)
    expect(option(LXC_IMAGE).disabled).toBe(true)
    expect(wrapper.get('[data-testid="vm-image-course-hint"]').text()).toContain(COURSE_VM_DISK_REASON)
    expect(wrapper.find('[data-testid="vm-image-lxc-hint"]').exists()).toBe(true)

    const view = wrapper.vm as unknown as { form: VmForm }
    expect(view.form.imageId).toBe('')
    expect((select.element as HTMLSelectElement).value).toBe('')

    // A stale or programmatic selection of the reserved disk must not reach the API.
    view.form.imageId = COURSE_IMAGE
    view.form.egressPolicy = 'public-web'
    await wrapper.get('[data-testid="vm-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.createResource).not.toHaveBeenCalled()
    expect(wrapper.get('[data-testid="vm-error-imageId"]').text()).toContain(COURSE_VM_DISK_REASON)

    // A usable disk still creates a VM while the reserved one stays listed.
    view.form.imageId = IMAGE
    await wrapper.get('[data-testid="vm-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.createResource).toHaveBeenCalledWith(expect.objectContaining({
      body: expect.objectContaining({ spec: expect.objectContaining({ imageId: IMAGE }) }),
    }))
    wrapper.unmount()
  })

  it('distinguishes no keys from a failed lookup and never infers a user from the disk name', async () => {
    mockOptions()
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="vm-image"]').setValue(IMAGE)
    const settings = wrapper.get('.ssh-settings')
    expect(settings.text()).toContain('登录用户未声明')
    expect(settings.text()).toContain('NoCloud')
    expect(settings.text()).toContain('旧公钥可能仍有效')
    expect(settings.text()).toContain('账号还没有公钥')
    expect(settings.get('a').attributes('data-to')).toContain('/account/ssh-keys')
    sdk.listSshKeys.mockResolvedValueOnce({ error: problem(500, 'internal_error', 'unavailable') })
    await settings.get('button').trigger('click')
    await flushPromises()
    expect(settings.text()).toContain('未能读取账号公钥')
    expect(settings.text()).not.toContain('账号还没有公钥')
    wrapper.unmount()
  })

  it('only adds selected account keys to a NoCloud snapshot and never carries them into a managed guest', async () => {
    mockOptions()
    const keys = ['first', 'second'].map((id) => ({ id, algorithm: 'ssh-ed25519', fingerprint: `fingerprint-${id}`, publicKey: `ssh-ed25519 public-${id}` }))
    sdk.listSshKeys.mockResolvedValue({ data: keys })
    sdk.createResource.mockResolvedValue({ error: problem(409, 'egress_unavailable', 'policy unavailable') })
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    const image = wrapper.get('[data-testid="vm-image"]')
    await image.setValue(IMAGE)
    await wrapper.get('[data-testid="vm-egress"]').setValue('public-web')
    const settings = wrapper.get('.ssh-settings')
    expect(settings.text()).toContain('fingerprint-second')
    expect(settings.text()).not.toContain('public-second')
    await settings.findAll('input[type="checkbox"]')[1].setValue(true)
    await wrapper.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.createResource.mock.calls[0][0].body.spec.sshAuthorizedKeys).toEqual([keys[1].publicKey])

    await image.setValue(AGENT_IMAGE)
    expect(settings.text()).toContain('cloud-user')
    expect(settings.text()).toContain('Guest Agent')
    expect(settings.text()).toContain('不保证实时撤销')
    expect(settings.find('input[type="checkbox"]').exists()).toBe(false)
    await wrapper.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.createResource.mock.calls[1][0].body.spec).not.toHaveProperty('sshAuthorizedKeys')
    await image.setValue(IMAGE)
    expect(settings.findAll('input[type="checkbox"]').every((input) => !(input.element as HTMLInputElement).checked)).toBe(true)
    wrapper.unmount()
  })

  it('offers only ready subnets as extra interfaces, never links', async () => {
    mockOptions()
    const SUBNET = '0198f3a4-0000-7000-8000-0000000000e1'
    const LINK = '0198f3a4-0000-7000-8000-0000000000e2'
    const network = (id: string, spec: Resource['spec']): Resource => ({ ...vm, resourceId: id, kind: 'network', spec, observation: null })
    const subnet = network(SUBNET, { subnet: { cidr: '192.168.100.0/24', dns: [], routes: [] } })
    const link = network(LINK, { link: { endpoints: [{ resourceId: VM_ID, interfaceName: 'link1' }, { resourceId: IMAGE, interfaceName: 'link1' }] } })
    sdk.listResources.mockImplementation(async ({ query }: { query: { kind: string } }) => ({ data: { items: query.kind === 'vm' ? [vm] : [subnet, link], nextCursor: null }, error: undefined }))
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find(`[data-testid="vm-network-${SUBNET}"]`).exists()).toBe(true)
    expect(wrapper.find(`[data-testid="vm-network-${LINK}"]`).exists()).toBe(false)
    expect(wrapper.text()).toContain('192.168.100.0/24')
    wrapper.unmount()
  })

  it('shows validation errors on fields, then maps a 409 egress_unavailable to the policy field', async () => {
    mockOptions()
    sdk.createResource.mockResolvedValue({ data: undefined, error: problem(409, 'egress_unavailable', 'No direct-egress node in the node group for this egress policy') })
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="vm-cpu"]').setValue('100')
    await wrapper.get('[data-testid="vm-submit"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="vm-error-imageId"]').text()).toContain('VM 磁盘镜像')
    expect(wrapper.get('[data-testid="vm-error-cpu"]').text()).toContain('1–64')
    expect(sdk.createResource).not.toHaveBeenCalled()

    const view = wrapper.vm as unknown as { form: VmForm }
    view.form.imageId = IMAGE
    view.form.egressPolicy = 'public-web'
    await wrapper.get('[data-testid="vm-cpu"]').setValue('2')
    await wrapper.get('[data-testid="vm-submit"]').trigger('click')
    await flushPromises()

    expect(sdk.createResource).toHaveBeenCalledWith({
      headers: { 'Idempotency-Key': expect.any(String) },
      body: {
        projectId: PROJECT,
        clusterId: CLUSTER,
        kind: 'vm',
        owner: { projectId: PROJECT, ownerService: 'project', ownerId: PROJECT },
        spec: expect.objectContaining({ imageId: IMAGE, cpu: 2, gpu: null, interfaces: [] }),
      },
    })
    expect(wrapper.get('[data-testid="vm-error-egressPolicy"]').text()).toContain('没有可以直连出网的节点')
    wrapper.unmount()
  })

  it('is read-only for viewers', async () => {
    projectState.role = 'viewer'
    mockOptions()
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="vm-readonly"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="vm-submit"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('tells an organization administrator on the VM list what it may operate', async () => {
    projectState.role = 'org_admin'
    mockOptions()
    const wrapper = mount(VmListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[data-testid="vm-readonly"]').text()).toContain('组织管理员')
    expect(wrapper.get('[data-testid="vm-readonly"]').text()).toContain('停止 VM')
    expect(wrapper.find('[data-testid="vm-submit"]').exists()).toBe(false)
    wrapper.unmount()
  })
})

describe('VmDetailView', () => {
  it('shows the lw vm ssh hint and opens VNC through a console and a Gateway handoff', async () => {
    routeState.params = { resourceId: VM_ID }
    sdk.getResource.mockResolvedValue({ data: vm, error: undefined })
    sdk.createResourceConsole.mockResolvedValue({ data: { consoleId: 'c-1', connectUrl: '/connect/consoles/c-1' }, error: undefined })
    sdk.connectConsole.mockResolvedValue({ data: { connectUrl: '/connect/consoles/c-1' }, error: undefined })
    const wrapper = mount(VmDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    expect(wrapper.get('[data-testid="vm-ssh-hint"]').text()).toContain(`lw vm ssh ${VM_ID}`)
    const login = wrapper.get('[data-testid="vm-ssh-hint"]')
    expect(login.text()).toContain('登录用户未声明')
    expect(login.text()).not.toContain('ubuntu')
    expect(login.find('.command button').exists()).toBe(false)
    await wrapper.get('[data-testid="vm-tab-vnc"]').trigger('click')
    await wrapper.get('[data-testid="console-open-vnc"]').trigger('click')
    await flushPromises()

    expect(sdk.createResourceConsole).toHaveBeenCalledWith({ path: { id: VM_ID }, headers: { 'Idempotency-Key': expect.any(String) }, body: { kind: 'vnc' } })
    expect(sdk.connectConsole).toHaveBeenCalledWith({ path: { consoleId: 'c-1' }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(wrapper.findComponent(NoVncConsole).props('target')).toEqual({ connectUrl: '/connect/consoles/c-1' })
    wrapper.unmount()
  })

  it('uses only the VM snapshot for a copyable SSH command and requires both observed agent conditions', async () => {
    routeState.params = { resourceId: VM_ID }
    const annotations = { 'labweaver.io/ssh-user': 'debian', 'labweaver.io/ssh-key-mode': 'guest-agent' }
    const managed = { ...vm, nativeConfig: { spec: { template: { metadata: { annotations } } } } }
    const connection = { type: 'AgentConnected', status: 'True' }
    const synced = { type: 'AccessCredentialsSynchronized', status: 'True' }
    sdk.getResource
      .mockResolvedValueOnce({ data: { ...managed, conditions: [synced] } })
      .mockResolvedValueOnce({ data: { ...managed, conditions: [connection, { ...synced, status: 'False' }] } })
      .mockResolvedValueOnce({ data: { ...managed, conditions: [connection, synced] } })
    const wrapper = mount(VmDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    const hint = wrapper.get('[data-testid="vm-ssh-hint"]')
    expect(hint.get('.command code').text()).toBe(`lw vm ssh ${VM_ID} -- -l debian`)
    expect(hint.find('.command button').exists()).toBe(true)
    expect(hint.text()).toContain('尚未确认代理连接')
    const refresh = hint.get('.actions button')
    await refresh.trigger('click')
    await flushPromises()
    expect(hint.text()).toContain('尚未确认凭据同步')
    await refresh.trigger('click')
    await flushPromises()
    expect(hint.text()).toContain('VM 报告凭据已同步')
    expect(hint.text()).toContain('不能确认某把公钥已失效')
    wrapper.unmount()
  })

  it('never copies untrusted native annotations into a shell command', async () => {
    routeState.params = { resourceId: VM_ID }
    const annotations = { 'labweaver.io/ssh-user': 'user;exit', 'labweaver.io/ssh-key-mode': 'cloud-init' }
    sdk.getResource.mockResolvedValue({ data: { ...vm, nativeConfig: { spec: { template: { metadata: { annotations } } } } } })
    const wrapper = mount(VmDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    const hint = wrapper.get('[data-testid="vm-ssh-hint"]')
    expect(hint.text()).toContain('NoCloud')
    expect(hint.text()).not.toContain('user;exit')
    expect(hint.find('.command button').exists()).toBe(false)
    wrapper.unmount()
  })

  it('explains a quota wait to a member without the raw text and shows no CPU or memory metrics', async () => {
    routeState.params = { resourceId: VM_ID }
    sdk.getResource.mockResolvedValue({ data: waitingVm, error: undefined })
    const wrapper = mount(VmDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    expect(wrapper.get('[data-testid="vm-state"]').text()).toContain('等待配额')
    expect(wrapper.get('[data-testid="vm-quota-summary"]').text()).toContain(vmQuotaSummary(QUOTA_MESSAGE))
    expect(wrapper.text()).not.toContain('exceeded quota')
    expect(wrapper.text()).not.toContain('virt-launcher')
    expect(wrapper.text()).not.toMatch(/CPU 使用|内存使用|不可用/)
    wrapper.unmount()
  })

  it('opens the serial console without resize frames and rejects a foreign connect URL', async () => {
    routeState.params = { resourceId: VM_ID }
    sdk.getResource.mockResolvedValue({ data: vm, error: undefined })
    sdk.createResourceConsole.mockResolvedValue({ data: { consoleId: 'c-2', connectUrl: '/connect/consoles/c-2' }, error: undefined })
    sdk.connectConsole
      .mockResolvedValueOnce({ data: { connectUrl: '/connect/consoles/c-2' }, error: undefined })
      .mockResolvedValueOnce({ data: { connectUrl: 'https://evil.example/ws' }, error: undefined })
    socketFactory.mockReturnValue({ send: vi.fn(), sendResize: vi.fn(), close: vi.fn() })
    const wrapper = mount(VmDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    await wrapper.get('[data-testid="vm-tab-serial"]').trigger('click')
    await wrapper.get('[data-testid="console-open-serial"]').trigger('click')
    await flushPromises()

    expect(sdk.createResourceConsole).toHaveBeenCalledWith(expect.objectContaining({ body: { kind: 'serial' } }))
    expect(socketFactory).toHaveBeenCalledWith('/connect/consoles/c-2', undefined, expect.any(Object))
    const serial = wrapper.findComponent(XtermConsole)
    expect(serial.exists()).toBe(true)
    expect(serial.props('sendResize')).toBeUndefined()

    await wrapper.get('[data-testid="console-reconnect-serial"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('平台返回的控制台连接地址无效')
    expect(socketFactory).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('starts a stopped VM and blocks consoles until it runs', async () => {
    routeState.params = { resourceId: VM_ID }
    sdk.getResource.mockResolvedValue({ data: { ...vm, status: 'stopped', observation: null }, error: undefined })
    sdk.startResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'running', result: null }, error: undefined })
    const wrapper = mount(VmDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    expect((wrapper.get('[data-testid="vm-stop"]').element as HTMLButtonElement).disabled).toBe(true)
    await wrapper.get('[data-testid="vm-tab-vnc"]').trigger('click')
    expect((wrapper.get('[data-testid="console-open-vnc"]').element as HTMLButtonElement).disabled).toBe(true)
    expect(wrapper.text()).toContain('VM 运行后才能打开控制台')
    await wrapper.get('[data-testid="vm-start"]').trigger('click')
    await flushPromises()
    expect(sdk.startResource).toHaveBeenCalledWith({ path: { id: VM_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.getResourceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    wrapper.unmount()
  })

  // Resource access levels: Operate (stop, consoles, tunnels) reaches org_admin; Mutate (start, delete) does not.
  it.each([
    { role: 'viewer', operate: false, mutate: false },
    { role: 'org_admin', operate: true, mutate: false },
    { role: 'editor', operate: true, mutate: true },
    { role: 'owner', operate: true, mutate: true },
    { role: 'platform_admin', operate: true, mutate: true },
  ])('offers $role exactly the VM controls of its access level', async ({ role, operate, mutate }) => {
    projectState.role = role
    routeState.params = { resourceId: VM_ID }
    sdk.getResource.mockResolvedValue({ data: vm, error: undefined })
    const wrapper = mount(VmDetailView, { attachTo: document.body, global: { stubs } })
    await flushPromises()

    expect(wrapper.find('[data-testid="vm-stop"]').exists()).toBe(operate)
    expect(wrapper.find('[data-testid="vm-start"]').exists()).toBe(mutate)
    expect(wrapper.find('[data-testid="vm-delete"]').exists()).toBe(mutate)
    expect(wrapper.find(`[data-testid="resource-export-${VM_ID}"]`).exists()).toBe(mutate)
    for (const tab of ['vnc', 'serial']) {
      await wrapper.get(`[data-testid="vm-tab-${tab}"]`).trigger('click')
      expect((wrapper.get(`[data-testid="console-open-${tab}"]`).element as HTMLButtonElement).disabled).toBe(!operate)
    }
    expect(wrapper.text().includes('viewer 不能打开控制台')).toBe(!operate)
    wrapper.unmount()
  })
})

describe('VmsAdminView', () => {
  it('lists every VM with state, node, GPU and project and links the console', async () => {
    sdk.listResources.mockResolvedValue({ data: { items: [vm], nextCursor: null }, error: undefined })
    const wrapper = mount(VmsAdminView, { attachTo: document.body })
    await flushPromises()

    expect(sdk.listResources).toHaveBeenCalledWith({ query: { kind: 'vm', limit: 50 } })
    expect(wrapper.text()).toContain('运行中')
    expect(wrapper.text()).toContain('dase-97')
    expect(wrapper.text()).toContain('VM 直通 ×1')
    expect(wrapper.text()).toContain('操作系统课题组')
    expect(JSON.parse(wrapper.get(`[data-testid="vm-console-${VM_ID}"]`).attributes('data-to') ?? '{}'))
      .toEqual({ path: `/resources/vms/${VM_ID}`, query: { projectId: PROJECT, tab: 'vnc' } })
    wrapper.unmount()
  })

  it('stops a VM and shows a refused delete', async () => {
    sdk.listResources.mockResolvedValue({ data: { items: [vm], nextCursor: null }, error: undefined })
    sdk.stopResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'running', result: null }, error: undefined })
    sdk.deleteResource.mockResolvedValue({ data: undefined, error: problem(409, 'conflict', 'Resource is being deleted') })
    const wrapper = mount(VmsAdminView, { attachTo: document.body })
    await flushPromises()

    await wrapper.findAll('button').find((button) => button.text() === '删除')?.trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除').at(-1)?.click()
    await flushPromises()
    expect(sdk.deleteResource).toHaveBeenCalledWith({ path: { id: VM_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(wrapper.text()).toContain('Resource is being deleted')

    await wrapper.findAll('button').find((button) => button.text() === '停止')?.trigger('click')
    await flushPromises()
    expect(sdk.stopResource).toHaveBeenCalledWith({ path: { id: VM_ID }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.getResourceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    wrapper.unmount()
  })

  it('offers no console, stop or delete for a deleted VM', async () => {
    sdk.listResources.mockResolvedValue({ data: { items: [{ ...vm, status: 'deleted' }], nextCursor: null }, error: undefined })
    const wrapper = mount(VmsAdminView, { attachTo: document.body })
    await flushPromises()

    expect(wrapper.find(`[data-testid="vm-console-${VM_ID}"]`).exists()).toBe(false)
    expect(wrapper.findAll('button').filter((button) => ['停止', '删除'].includes(button.text()))).toHaveLength(0)
    wrapper.unmount()
  })
})

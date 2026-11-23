import { afterEach, describe, expect, it, vi } from 'vitest'
import { defineComponent } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { Resource } from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import NetworkView from '@/views/resources/NetworkView.vue'
import {
  buildTopology,
  connectableEndpoints,
  emptySubnetForm,
  interfaceNameError,
  linkDiff,
  networkInUseIds,
  routeRow,
  subnetCidrError,
  validateSubnetForm,
} from '@/utils/networks'
import { DELETE_RETRY_NEXT_STEP } from '@/utils/resourceDelete'

const sdk = vi.hoisted(() => ({
  listResources: vi.fn(),
  createResource: vi.fn(),
  deleteResource: vi.fn(),
  getResourceOperation: vi.fn(),
  listClusters: vi.fn(),
}))
const projectState = vi.hoisted(() => ({ role: 'editor' as string }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({
    selectedProjectId: PROJECT,
    selectedProject: { id: PROJECT, effectiveRole: projectState.role },
    projects: { kind: 'success', data: [{ id: PROJECT, name: '网络实验课题组' }] },
  }),
}))

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const CLUSTER = '0198f3a4-0000-7000-8000-0000000000c9'
const VM_A = '0198f3a4-0000-7000-8000-0000000000d1'
const VM_B = '0198f3a4-0000-7000-8000-0000000000d2'
const SUBNET = '0198f3a4-0000-7000-8000-0000000000e1'
const LINK = '0198f3a4-0000-7000-8000-0000000000e2'
const OP = '0198f3a4-0000-7000-8000-0000000000aa'

function resource(id: string, kind: Resource['kind'], status: Resource['status'], spec: Resource['spec']): Resource {
  return {
    resourceId: id, projectId: PROJECT, clusterId: CLUSTER, billingProjectId: PROJECT, kind, status, revision: 1,
    createdAt: '2026-11-14T08:00:00.000Z', owner: { projectId: PROJECT, ownerService: 'project', ownerId: PROJECT }, conditions: [], references: [], spec,
  }
}

const vmA = resource(VM_A, 'vm', 'ready', { imageId: 'i', cpu: 2, memory: '4Gi', systemDiskGiB: 20, egressPolicy: 'offline', interfaces: [{ name: 'default' }, { name: 'net1', networkId: SUBNET }] })
const vmB = resource(VM_B, 'vm', 'stopped', { imageId: 'i', cpu: 2, memory: '4Gi', systemDiskGiB: 20, egressPolicy: 'offline' })
const subnet = resource(SUBNET, 'network', 'ready', { subnet: { cidr: '192.168.100.0/24', dns: [], routes: [] } })
const link = resource(LINK, 'network', 'ready', { link: { endpoints: [{ resourceId: VM_A, interfaceName: 'link1' }, { resourceId: VM_B, interfaceName: 'link1' }] } })

const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-n', retryable: false, diagnosticCode, detail, violations: [] })

/** jsdom has no ResizeObserver for Vue Flow; the stub lets a test draw a connection or select a network. */
const TopologyStub = defineComponent({
  name: 'NetworkTopology',
  props: { topology: { type: Object, required: true }, editable: Boolean },
  emits: ['connect', 'select'],
  template: '<div data-testid="topology-stub">{{ topology.nodes.length }} nodes / {{ topology.edges.length }} edges</div>',
})
const stubs = { NetworkTopology: TopologyStub }

function mockLists(networks: Resource[] = [subnet], vms: Resource[] = [vmA, vmB]) {
  sdk.listClusters.mockResolvedValue({ data: { items: [{ id: CLUSTER, name: 'primary' }], nextCursor: null }, error: undefined })
  sdk.listResources.mockImplementation(async ({ query }: { query: { kind: string } }) => ({
    data: { items: query.kind === 'network' ? networks : query.kind === 'vm' ? vms : [], nextCursor: null },
    error: undefined,
  }))
}

function testId(id: string) {
  return document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`)
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  projectState.role = 'editor'
  document.body.innerHTML = ''
})

describe('network helpers', () => {
  it('validates subnet CIDRs, gateways, DNS and routes like the Resource compiler', () => {
    expect(subnetCidrError('192.168.100.0/24')).toBeNull()
    expect(subnetCidrError('192.168.100.1/24')).toContain('网络号')
    expect(subnetCidrError('10.200.0.0/24')).toContain('重叠')
    expect(subnetCidrError('192.168.252.0/24')).toContain('重叠')
    expect(subnetCidrError('192.168.1.0/31')).toContain('/30')
    expect(subnetCidrError('not-a-cidr')).toContain('192.168.100.0/24')
    const route = routeRow('0.0.0.0/0', '192.168.100.10')
    const result = validateSubnetForm({ cidr: '192.168.100.0/24', gateway: '192.168.100.255', dns: '8.8.8.x', routes: [route] })
    const errors = 'errors' in result ? result.errors : {}
    expect(Object.keys(errors).sort()).toEqual(['dns', 'gateway', 'routes'])
    expect(errors.routes?.[route.key]).toContain('默认路由')
    expect(validateSubnetForm({ ...emptySubnetForm(), cidr: '192.168.100.0/24', routes: [routeRow('192.168.200.0/24', '192.168.100.10')] }))
      .toEqual({ spec: { subnet: { cidr: '192.168.100.0/24', dns: [], routes: [{ destination: '192.168.200.0/24', gateway: '192.168.100.10' }] } } })
  })

  it('checks interface names and reads the network_in_use resource list', () => {
    expect(interfaceNameError('link1')).toBeNull()
    expect(interfaceNameError('eth0')).toContain('eth0')
    expect(interfaceNameError('Link_1')).not.toBeNull()
    expect(interfaceNameError('a-very-long-name0')).not.toBeNull()
    expect(networkInUseIds(`Stop or delete the attached resources first: ${VM_A}, ${VM_B}`)).toEqual([VM_A, VM_B])
  })

  it('builds the topology and lists both link endpoints as needing a restart', () => {
    const topology = buildTopology([vmA, vmB], [subnet, link], (id) => id.slice(-2))
    expect(topology.nodes.map((node) => node.kind)).toEqual(['vm', 'vm', 'subnet'])
    expect(topology.edges).toEqual([
      expect.objectContaining({ id: LINK, kind: 'link', source: VM_A, target: VM_B, label: 'link1 ↔ link1', networkId: LINK }),
      expect.objectContaining({ kind: 'attachment', source: VM_A, target: SUBNET }),
    ])
    expect(connectableEndpoints(topology, VM_A, VM_B)).toBe(true)
    expect(connectableEndpoints(topology, VM_A, SUBNET)).toBe(false)
    expect(connectableEndpoints(topology, VM_A, VM_A)).toBe(false)
    expect(linkDiff({ endpoints: [{ resourceId: VM_A, interfaceName: 'link2' }, { resourceId: VM_B, interfaceName: 'link2' }] }, [vmA, vmB])).toEqual([
      { resourceId: VM_A, kind: 'vm', interfaceName: 'link2', running: true },
      { resourceId: VM_B, kind: 'vm', interfaceName: 'link2', running: false },
    ])
  })
})

describe('NetworkView', () => {
  it('shows subnet validation errors inline and maps a 409 overlap to the CIDR field', async () => {
    mockLists()
    sdk.createResource.mockResolvedValue({ data: undefined, error: problem(409, 'conflict', 'Subnet overlaps another network of the project') })
    const wrapper = mount(NetworkView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    expect(wrapper.get('[data-testid="subnet-cidr"]').attributes('placeholder')).toBe('192.168.100.0/24')
    await wrapper.get('[data-testid="subnet-cidr"]').setValue('10.0.0.0/24')
    await wrapper.get('[data-testid="subnet-gateway"]').setValue('192.168.1')
    await wrapper.get('[data-testid="subnet-submit"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="subnet-error-cidr"]').text()).toContain('重叠')
    expect(wrapper.get('[data-testid="subnet-error-gateway"]').text()).toContain('IPv4')
    expect(sdk.createResource).not.toHaveBeenCalled()

    await wrapper.get('[data-testid="subnet-cidr"]').setValue('192.168.100.0/24')
    await wrapper.get('[data-testid="subnet-gateway"]').setValue('')
    await wrapper.get('[data-testid="subnet-submit"]').trigger('click')
    await flushPromises()
    expect(sdk.createResource).toHaveBeenCalledWith({
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { projectId: PROJECT, clusterId: CLUSTER, kind: 'network', owner: { projectId: PROJECT, ownerService: 'project', ownerId: PROJECT }, spec: { subnet: { cidr: '192.168.100.0/24', dns: [], routes: [] } } },
    })
    expect(wrapper.get('[data-testid="subnet-error-cidr"]').text()).toContain('与本项目已有网络的网段重叠')
    wrapper.unmount()
  })

  it('opens the link form from a drawn edge, lists both endpoints to restart, then creates the link', async () => {
    mockLists()
    sdk.createResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'running', result: null }, error: undefined })
    const wrapper = mount(NetworkView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    expect(wrapper.get('[data-testid="topology-stub"]').text()).toContain('3 nodes / 1 edges')

    wrapper.findComponent(TopologyStub).vm.$emit('connect', VM_A, SUBNET)
    await flushPromises()
    expect(wrapper.get('[data-testid="topology-connect-hint"]').text()).toContain('只能连接两台容器或 VM')
    expect(testId('link-diff')).toBeNull()

    wrapper.findComponent(TopologyStub).vm.$emit('connect', VM_A, VM_B)
    await flushPromises()
    const diff = testId('link-diff')?.textContent ?? ''
    expect(testId(`link-diff-${VM_A}`)?.textContent).toContain('需要停止后再启动')
    expect(testId(`link-diff-${VM_B}`)?.textContent).toContain('下次启动时出现')
    expect(diff).toContain('需要重启的资源')
    // VM_A already has `default` and `net1`; both get the first free link name.
    expect((testId('link-interface-0') as HTMLInputElement).value).toBe('link1')

    const input = testId('link-interface-1') as HTMLInputElement
    input.value = 'eth0'
    input.dispatchEvent(new Event('input'))
    ;(testId('link-submit') as HTMLButtonElement).click()
    await flushPromises()
    expect(testId('link-error-1')?.textContent).toContain('eth0')
    expect(sdk.createResource).not.toHaveBeenCalled()

    input.value = 'p2p0'
    input.dispatchEvent(new Event('input'))
    ;(testId('link-submit') as HTMLButtonElement).click()
    await flushPromises()
    expect(sdk.createResource).toHaveBeenCalledWith({
      headers: { 'Idempotency-Key': expect.any(String) },
      body: expect.objectContaining({ kind: 'network', clusterId: CLUSTER, spec: { link: { endpoints: [{ resourceId: VM_A, interfaceName: 'link1' }, { resourceId: VM_B, interfaceName: 'p2p0' }] } } }),
    })
    wrapper.unmount()
  })

  it('shows the network_in_use resources readably and says to stop the endpoints first', async () => {
    mockLists([subnet, link])
    sdk.deleteResource.mockResolvedValue({ data: undefined, error: problem(409, 'network_in_use', `Stop or delete the attached resources first: ${VM_A}, ${VM_B}`) })
    const wrapper = mount(NetworkView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    wrapper.findComponent(TopologyStub).vm.$emit('select', LINK)
    await flushPromises()
    expect(wrapper.get('[data-testid="network-selected"]').text()).toContain('link1')
    await wrapper.get('[data-testid="network-selected-delete"]').trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除').at(-1)?.click()
    await flushPromises()

    expect(sdk.deleteResource).toHaveBeenCalledWith({ path: { id: LINK }, headers: { 'Idempotency-Key': expect.any(String) } })
    const panel = wrapper.get('[data-testid="network-in-use"]').text()
    expect(panel).toContain('先停止下列机器')
    expect(panel).toContain(VM_A)
    expect(panel).toContain(VM_B)
    expect(panel).toContain('运行中')
    expect(panel).toContain('已停止')
    wrapper.unmount()
  })

  it('offers no delete for deleted subnets and a delete retry for one left deleting', async () => {
    const deleting = resource('0198f3a4-0000-7000-8000-0000000000e3', 'network', 'deleting', { subnet: { cidr: '192.168.101.0/24', dns: [], routes: [] } })
    const deleted = resource('0198f3a4-0000-7000-8000-0000000000e4', 'network', 'deleted', { subnet: { cidr: '192.168.102.0/24', dns: [], routes: [] } })
    mockLists([subnet, deleting, deleted])
    sdk.deleteResource.mockResolvedValue({ data: { operationId: OP, status: 'accepted', statusUrl: `/api/v1/resources/operations/${OP}` }, error: undefined })
    sdk.getResourceOperation.mockResolvedValue({ data: { status: 'failed', diagnosticCode: 'cluster_unavailable', detail: 'NAD delete failed', result: null }, error: undefined })
    const wrapper = mount(NetworkView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    expect(wrapper.find(`[data-testid="network-delete-${SUBNET}"]`).exists()).toBe(true)
    expect(wrapper.find(`[data-testid="network-delete-${deleting.resourceId}"]`).exists()).toBe(false)
    expect(wrapper.find(`[data-testid="network-delete-${deleted.resourceId}"]`).exists()).toBe(false)
    expect(wrapper.find(`[data-testid="network-delete-retry-${deleted.resourceId}"]`).exists()).toBe(false)

    wrapper.findComponent(TopologyStub).vm.$emit('select', deleting.resourceId)
    await flushPromises()
    expect(wrapper.get('[data-testid="network-selected"]').text()).toContain('192.168.101.0/24')
    expect(wrapper.find('[data-testid="network-selected-delete"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="network-selected-delete-retry"]').exists()).toBe(true)

    await wrapper.get(`[data-testid="network-delete-retry-${deleting.resourceId}"]`).trigger('click')
    await flushPromises()
    expect(sdk.deleteResource).toHaveBeenCalledWith({ path: { id: deleting.resourceId }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(wrapper.text()).toContain(DELETE_RETRY_NEXT_STEP)
    expect(wrapper.find(`[data-testid="network-delete-retry-${deleting.resourceId}"]`).exists()).toBe(true)
    wrapper.unmount()
  })

  it('is read-only for viewers', async () => {
    projectState.role = 'viewer'
    mockLists()
    const wrapper = mount(NetworkView, { attachTo: document.body, global: { stubs } })
    await flushPromises()
    expect(wrapper.find('[data-testid="network-readonly"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="subnet-submit"]').exists()).toBe(false)
    wrapper.findComponent(TopologyStub).vm.$emit('connect', VM_A, VM_B)
    await flushPromises()
    expect(testId('link-diff')).toBeNull()
    wrapper.unmount()
  })
})

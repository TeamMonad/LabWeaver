import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { consumerCredentialOf } from '@/utils/consumerCredential'
import ClientAdminView from '@/views/supervisor/ClientAdminView.vue'

const listConsumers = vi.hoisted(() => vi.fn())
const listSandboxProfiles = vi.hoisted(() => vi.fn())
const rotateConsumer = vi.hoisted(() => vi.fn())
const getPlatformOperation = vi.hoisted(() => vi.fn())
const getConsumer = vi.hoisted(() => vi.fn())
const listClusters = vi.hoisted(() => vi.fn())
const updateConsumer = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, listConsumers, listSandboxProfiles, rotateConsumer, getPlatformOperation, getConsumer, listClusters, updateConsumer }
})

vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({ projects: { kind: 'success', data: [] } }),
}))

const OPERATION = '0198f3a4-0000-7000-8000-0000000000aa'
const consumer = {
  consumerId: '0198f3a4-0000-7000-8000-0000000000c1',
  clientId: 'chat-app',
  enabled: true,
  billingProjectId: 'p1',
  defaultClusterId: 'c1',
  allowedTenants: ['t'],
  allowedProfiles: ['python-data'],
  canDelegateSubject: true,
  maxActiveSandboxes: 20,
  revision: 1,
  createdAt: '2026-11-11T08:00:00.000Z',
}

afterEach(() => {
  for (const mock of [listConsumers, listSandboxProfiles, rotateConsumer, getPlatformOperation, getConsumer, listClusters, updateConsumer]) mock.mockReset()
})

describe('consumerCredentialOf', () => {
  it('reads the one-time secret and the optional credential file', () => {
    expect(consumerCredentialOf({ consumerId: 'c', clientSecret: 's3cret', credentialFile: '/secure/c.json' }))
      .toEqual({ clientSecret: 's3cret', credentialFile: '/secure/c.json' })
    expect(consumerCredentialOf({ consumerId: 'c' })).toEqual({ clientSecret: null, credentialFile: null })
    expect(consumerCredentialOf(null)).toEqual({ clientSecret: null, credentialFile: null })
  })
})

describe('ClientAdminView rotation', () => {
  it('shows the rotated secret once with copy and the no-redisplay note, and keeps nothing after closing', async () => {
    listConsumers.mockResolvedValue({ data: { items: [consumer], nextCursor: null }, error: undefined })
    listSandboxProfiles.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    rotateConsumer.mockResolvedValue({ data: { operationId: OPERATION, status: 'accepted', statusUrl: `/api/v1/projects/operations/${OPERATION}` }, error: undefined })
    getPlatformOperation.mockResolvedValue({ data: { status: 'succeeded', result: { consumerId: consumer.consumerId, clientSecret: 'one-time-secret' } }, error: undefined })
    getConsumer.mockResolvedValue({ data: consumer, error: undefined })

    const wrapper = mount(ClientAdminView, { attachTo: document.body, global: { stubs: { RouterLink: true } } })
    await flushPromises()
    const rotate = wrapper.findAll('button').find((button) => button.text() === '轮换密钥')
    await rotate?.trigger('click')
    await flushPromises()
    const confirm = [...document.body.querySelectorAll('button')].find((button) => button.textContent?.trim() === '轮换')
    confirm?.click()
    await flushPromises()

    expect(rotateConsumer).toHaveBeenCalledTimes(1)
    const card = wrapper.get('[data-testid="client-credential"]')
    expect(card.get('[data-testid="client-secret"]').text()).toBe('one-time-secret')
    expect(card.text()).toContain('密钥不会再次显示')
    expect(card.text()).toContain('复制密钥')

    await card.findAll('button').find((button) => button.text().includes('关闭'))?.trigger('click')
    expect(wrapper.find('[data-testid="client-credential"]').exists()).toBe(false)
    expect(wrapper.html()).not.toContain('one-time-secret')
    wrapper.unmount()
  })
})

describe('ClientAdminView settings', () => {
  const CLUSTER = '0198f3a4-0000-7000-8000-0000000000d1'

  it('picks the default cluster from registered clusters, marks deleted profiles and explains cluster_not_found', async () => {
    listConsumers.mockResolvedValue({ data: { items: [consumer], nextCursor: null }, error: undefined })
    listSandboxProfiles.mockResolvedValue({ data: { items: [{ name: 'ubuntu-24.04' }], nextCursor: null }, error: undefined })
    listClusters.mockResolvedValue({ data: { items: [{ id: CLUSTER, name: 'v1-cp-63', status: 'ready', accessBaseUrl: '', apiServer: '', kubeSystemUid: '', labels: {}, createdAt: '' }], nextCursor: null }, error: undefined })
    updateConsumer.mockResolvedValue({
      data: undefined,
      error: { status: 422, retryable: false, diagnosticCode: 'cluster_not_found', detail: 'defaultClusterId is not a registered cluster' },
    })

    const wrapper = mount(ClientAdminView, { attachTo: document.body, global: { stubs: { RouterLink: true } } })
    await flushPromises()
    expect(listClusters).toHaveBeenCalledWith({ query: { limit: 50 } })
    // The consumer still allows a profile that is no longer in the catalog.
    expect(wrapper.text()).toContain('python-data（已删除）')

    await wrapper.findAll('button').find((button) => button.text() === '修改')?.trigger('click')
    await flushPromises()
    const profileLabels = wrapper.findAll('.checks .checkbox').map((label) => label.text())
    expect(profileLabels).toEqual(['ubuntu-24.04', 'python-data（已删除）'])
    // The stored cluster is not registered: it stays visible, cannot be chosen, and the registered one shows its status.
    const clusterSelect = wrapper.get<HTMLSelectElement>('[data-testid="client-cluster"]')
    expect(wrapper.get(`[data-testid="client-cluster-${CLUSTER}"]`).text()).toContain('就绪')
    expect((wrapper.get('[data-testid="client-cluster-unregistered"]').element as HTMLOptionElement).disabled).toBe(true)

    await clusterSelect.setValue(CLUSTER)
    await flushPromises()
    expect(wrapper.find('[data-testid="client-cluster-unregistered"]').exists()).toBe(false)
    await wrapper.get('[data-testid="client-submit"]').trigger('click')
    await flushPromises()

    expect(updateConsumer).toHaveBeenCalledWith(expect.objectContaining({ body: expect.objectContaining({ defaultClusterId: CLUSTER }) }))
    expect(wrapper.get('.diagnostic-code').text()).toBe('cluster_not_found')
    wrapper.unmount()
  })

  it('treats a failed cluster read as unknown, keeps the failure with a retry, and says when no cluster is registered', async () => {
    listConsumers.mockResolvedValue({ data: { items: [consumer], nextCursor: null }, error: undefined })
    listSandboxProfiles.mockResolvedValue({ data: { items: [{ name: 'ubuntu-24.04' }], nextCursor: null }, error: undefined })
    listClusters.mockResolvedValueOnce({ data: undefined, error: { status: 503, retryable: true, diagnosticCode: 'cluster_unavailable', detail: 'down' } })

    const wrapper = mount(ClientAdminView, { attachTo: document.body, global: { stubs: { RouterLink: true } } })
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === '修改')?.trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="client-cluster-unregistered"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('未登记')
    const failure = wrapper.get('[data-testid="client-options-failure"]')
    expect(failure.get('.diagnostic-code').text()).toBe('cluster_unavailable')

    // Starting another edit keeps the failure; the retry reads the clusters again.
    await wrapper.findAll('button').find((button) => button.text() === '取消')?.trigger('click')
    expect(wrapper.find('[data-testid="client-options-failure"]').exists()).toBe(true)
    listClusters.mockResolvedValueOnce({ data: { items: [], nextCursor: null }, error: undefined })
    await failure.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="client-options-failure"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="client-clusters-empty"]').exists()).toBe(true)
    wrapper.unmount()
  })
})

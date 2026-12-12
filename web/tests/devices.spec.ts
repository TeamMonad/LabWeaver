import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { TailnetDevice } from '@labweaver/client-sdk'
import DevicesView from '@/views/account/DevicesView.vue'
import { loadRuntimeConfig, parseRuntimeConfig } from '@/config/runtime'

const sdk = vi.hoisted(() => ({ listMyDevices: vi.fn(), deleteMyDevice: vi.fn(), listAdminDeviceFlows: vi.fn() }))
const auth = vi.hoisted(() => ({ roles: [] as string[] }))
vi.mock('@/composables/useAuth', () => ({
  useAuth: () => ({ isAuthenticated: { value: true }, user: { value: { profile: { roles: auth.roles } } } }),
}))
async function configureSite(vpnHostname?: string) {
  await loadRuntimeConfig(async () => Response.json({ features: 'sandbox', vpnHostname }))
}

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, ...sdk }
})

const DEVICE_ID = '11111111-2222-3333-4444-555555555555'
const device: TailnetDevice = {
  id: DEVICE_ID,
  hostname: 'wzh-laptop',
  ip: '100.64.0.5',
  issuer: 'https://keycloak.example.edu/realms/lw-dev',
  subject: 'subject-1',
  firstSeen: '2026-12-01T08:00:00.000Z',
  lastSeen: '2026-12-09T10:00:00.000Z',
}
const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-d', retryable: false, diagnosticCode, detail, violations: [] })
const confirmDialogButton = (text: string) =>
  [...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === text).at(-1)

afterEach(() => {
  sdk.listMyDevices.mockReset()
  sdk.deleteMyDevice.mockReset()
  sdk.listAdminDeviceFlows.mockReset()
  auth.roles = []
  document.body.innerHTML = ''
})

describe('configured VPN destinations', () => {
  it.each([
    undefined, null, 123, '', 'localhost', '127.0.0.1', 'vpn..lab', '-vpn.lab', 'vpn-.lab', 'vpn.2',
    'vpn.lab:8443', 'https://vpn.lab', 'user@vpn.lab', 'vpn.lab/path', 'vpn.lab;exit', 'vpn.lab\nexit',
    'vpn.lab && exit', '$(exit).lab', `${'a'.repeat(64)}.lab`, `${'a.'.repeat(126)}lab`,
  ])('rejects invalid hostname %j without disabling the portal', (vpnHostname) => {
    expect(parseRuntimeConfig({ features: 'full', vpnHostname })).toEqual({ kind: 'ready', features: 'full', vpnLoginServer: null })
  })
})

describe('site-wide device flow auditing', () => {
  const flow = {
    at: '2026-11-01T10:40:25Z', srcIp: '100.64.1.2', nodeId: 'node-12', subject: 'subject-12',
    projectId: 'project-22', resourceId: 'resource-13', dstIp: '10.20.1.2', dstPort: 443, proto: 'tcp',
    payload: 'hidden-content', credential: 'hidden-credential',
  }

  it('does not fetch or render site metadata for a non-platform administrator', async () => {
    auth.roles = ['org_admin']
    sdk.listMyDevices.mockResolvedValue({ data: { items: [device] } })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.text()).toContain(device.hostname)
    expect(wrapper.text()).not.toContain('全站审计')
    expect(sdk.listAdminDeviceFlows).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('shows only flow metadata, keeps unassociated records, and follows server cursors without exposing them', async () => {
    auth.roles = ['platform_admin']
    sdk.listMyDevices.mockResolvedValue({ data: { items: [] } })
    sdk.listAdminDeviceFlows
      .mockResolvedValueOnce({ data: { items: [flow], nextCursor: 'hidden-cursor' } })
      .mockResolvedValueOnce({ data: { items: [{ ...flow, nodeId: null, subject: null, resourceId: null, projectId: null, proto: 'udp', dstPort: 53 }], nextCursor: null } })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    const panel = wrapper.get('.flow-panel')
    expect(sdk.listAdminDeviceFlows).toHaveBeenCalledWith({ query: { limit: 50 } })
    for (const field of [flow.nodeId, flow.subject, flow.projectId, flow.resourceId, flow.dstIp, flow.srcIp, flow.proto, '443']) {
      expect(panel.get('tbody').text()).toContain(field)
    }
    expect(panel.html()).not.toMatch(/hidden-content|hidden-credential|hidden-cursor/)
    await panel.get('.more').trigger('click')
    await flushPromises()
    expect(sdk.listAdminDeviceFlows).toHaveBeenLastCalledWith({ query: { limit: 50, cursor: 'hidden-cursor' } })
    expect(panel.findAll('tbody tr')).toHaveLength(2)
    expect(panel.text()).toContain('未关联')
    expect(panel.text()).toContain('udp')
    expect(panel.find('.more').exists()).toBe(false)
    wrapper.unmount()
  })

  it('clears previously visible flow records when a subsequent page is forbidden, without losing personal devices', async () => {
    auth.roles = ['platform_admin']
    sdk.listMyDevices.mockResolvedValue({ data: { items: [device] } })
    sdk.listAdminDeviceFlows
      .mockResolvedValueOnce({ data: { items: [flow], nextCursor: 'page2' } })
      .mockResolvedValueOnce({ error: problem(403, 'forbidden', 'hidden-detail') })
      .mockResolvedValueOnce({ data: { items: [], nextCursor: null } })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    const panel = wrapper.get('.flow-panel')
    await panel.get('.more').trigger('click')
    await flushPromises()
    expect(panel.get('[role="alert"]').text()).toContain('无权查看全站审计')
    expect(panel.text()).not.toContain(flow.nodeId)
    expect(panel.text()).not.toContain('hidden-detail')
    expect(wrapper.text()).toContain(device.hostname)
    await panel.get('.flow-header button').trigger('click')
    await flushPromises()
    expect(sdk.listAdminDeviceFlows).toHaveBeenLastCalledWith({ query: { limit: 50 } })
    expect(panel.text()).toContain('暂无实验网络流量记录')
    wrapper.unmount()
  })
})

describe('DevicesView', () => {
  it('lists devices with hostname, IP and last seen', async () => {
    sdk.listMyDevices.mockResolvedValue({ data: { items: [device] }, error: undefined })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.listMyDevices).toHaveBeenCalled()
    expect(wrapper.text()).toContain('wzh-laptop')
    expect(wrapper.text()).toContain('100.64.0.5')
    expect(wrapper.text()).toContain('2026/12/9')
    wrapper.unmount()
  })

  it('shows the empty state distinct from a permission refusal', async () => {
    sdk.listMyDevices.mockResolvedValue({ data: { items: [] }, error: undefined })
    const empty = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    expect(empty.text()).toContain('你还没有接入实验网络的设备。')
    empty.unmount()

    sdk.listMyDevices.mockResolvedValue({ data: undefined, error: problem(403, 'access_network_unavailable', 'access network is not enabled for this account') })
    const refused = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    expect(refused.get('[role="alert"]').text()).toContain('没有开通实验网络')
    refused.unmount()
  })

  it('shows the list error state when the service fails', async () => {
    sdk.listMyDevices.mockResolvedValue({ data: undefined, error: problem(500, 'device_store_unavailable', 'device store is down') })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[role="alert"]').text()).toContain('device store is down')
    wrapper.unmount()
  })

  it('deletes a device after confirmation and reloads the list', async () => {
    sdk.listMyDevices.mockResolvedValue({ data: { items: [device] }, error: undefined })
    sdk.deleteMyDevice.mockResolvedValue({ data: undefined, error: undefined })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get(`[data-testid="device-delete-${DEVICE_ID}"]`).trigger('click')
    await flushPromises()
    expect(document.body.textContent).toContain('wzh-laptop')
    expect(confirmDialogButton('删除')?.textContent).toBe('删除')
    confirmDialogButton('删除')?.click()
    await flushPromises()
    expect(sdk.deleteMyDevice).toHaveBeenCalledWith({
      path: { deviceId: DEVICE_ID },
      headers: { 'Idempotency-Key': expect.any(String) },
    })
    // The reload after deletion lists the device again (mock unchanged).
    expect(sdk.listMyDevices).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })

  it('surfaces a failed deletion', async () => {
    sdk.listMyDevices.mockResolvedValue({ data: { items: [device] }, error: undefined })
    sdk.deleteMyDevice.mockResolvedValue({ data: undefined, error: problem(409, 'device_in_use', 'device still has active sessions') })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get(`[data-testid="device-delete-${DEVICE_ID}"]`).trigger('click')
    await flushPromises()
    confirmDialogButton('删除')?.click()
    await flushPromises()
    expect(wrapper.text()).toContain('device still has active sessions')
    wrapper.unmount()
  })

  it.each(['vpn-dev.lab.example.edu', 'vpn-test.lab.example.edu', 'vpn.lab.example.edu', 'mesh.custom.example'])('uses only the deployed %s for every platform and clipboard command', async (host) => {
    await configureSite(host)
    sdk.listMyDevices.mockResolvedValue({ data: { items: [] }, error: undefined })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    const address = `https://${host}`
    const outputs = wrapper.findAll('.client-card .command code').map((node) => node.text())
    expect(outputs).toEqual([address, `tailscale up --login-server ${address}`, `/Applications/Tailscale.app/Contents/MacOS/Tailscale up --login-server ${address}`, `tailscale up --login-server ${address}`])
    expect(wrapper.findAllComponents({ name: 'CopyButton' }).map((button) => button.props('text'))).toEqual(outputs)
    expect(wrapper.get('.client-steps li:last-child code').text()).toBe(address)
    wrapper.unmount()
  })

  it('removes commands rather than guessing or keeping an old login server on invalid or absent config', async () => {
    await configureSite('vpn.example.edu')
    sdk.listMyDevices.mockResolvedValue({ data: { items: [] }, error: undefined })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    for (const host of ['vpn.example.edu;exit', undefined]) {
      await configureSite(host)
      expect(wrapper.get('[data-testid="client-login-server-unknown"]').text()).toContain('联系平台管理员')
      expect(wrapper.text()).not.toContain('vpn.example.edu')
      expect(wrapper.find('.client-card button').exists()).toBe(false)
    }
    wrapper.unmount()
  })
})
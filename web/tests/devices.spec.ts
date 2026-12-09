import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { TailnetDevice } from '@labweaver/client-sdk'
import DevicesView from '@/views/account/DevicesView.vue'

// The view under test imports the mocked module; the unit tests need the real one.
const { vpnLoginServer } = await vi.importActual<typeof import('@/utils/accessNetwork')>('@/utils/accessNetwork')

const sdk = vi.hoisted(() => ({ listMyDevices: vi.fn(), deleteMyDevice: vi.fn() }))
const accessState = vi.hoisted(() => ({ server: 'https://vpn-dev.lab.example.edu' as string | null }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, ...sdk }
})
vi.mock('@/utils/accessNetwork', () => ({ vpnLoginServer: () => accessState.server }))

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
  accessState.server = 'https://vpn-dev.lab.example.edu'
  document.body.innerHTML = ''
})

describe('vpnLoginServer', () => {
  it('derives the stage VPN host from the portal hostname', () => {
    expect(vpnLoginServer('dev.lab.example.edu')).toBe('https://vpn-dev.lab.example.edu')
    expect(vpnLoginServer('test.lab.example.edu')).toBe('https://vpn-test.lab.example.edu')
    expect(vpnLoginServer('portal.lab.example.edu')).toBe('https://vpn.lab.example.edu')
  })

  it('returns null for hosts without a derivable stage structure', () => {
    expect(vpnLoginServer('localhost')).toBeNull()
    expect(vpnLoginServer('lab.example.edu')).toBeNull()
    expect(vpnLoginServer('foo.lab.example.edu')).toBeNull()
    expect(vpnLoginServer('127.0.0.1')).toBeNull()
    expect(vpnLoginServer('')).toBeNull()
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

  it('shows per-system login steps with the derived login server', async () => {
    sdk.listMyDevices.mockResolvedValue({ data: { items: [] }, error: undefined })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.text()).toContain('tailscale up --login-server https://vpn-dev.lab.example.edu')
    expect(wrapper.text()).toContain('Windows')
    expect(wrapper.text()).toContain('macOS')
    expect(wrapper.text()).toContain('Linux')
    wrapper.unmount()
  })

  it('falls back to a note when the login server cannot be derived', async () => {
    accessState.server = null
    sdk.listMyDevices.mockResolvedValue({ data: { items: [] }, error: undefined })
    const wrapper = mount(DevicesView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[data-testid="client-login-server-unknown"]').text()).toContain('无法从当前访问地址')
    wrapper.unmount()
  })
})
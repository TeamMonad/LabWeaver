// @vitest-environment-options {"url":"https://portal.example.edu:9443/workspaces?redirect=untrusted#private"}
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { reactive } from 'vue'
import type * as Sdk from '@labweaver/client-sdk'
import type * as Router from 'vue-router'
import WorkspaceDetailView from '@/views/workspace/WorkspaceDetailView.vue'
import { downloadBlob } from '@/utils/sandbox'
import { FakeWebSocket } from './fakeWebSocket'

const sdk = vi.hoisted(() => ({
  getWorkspace: vi.fn(), getWorkspaceOperation: vi.fn(), retryWorkspaceOperation: vi.fn(),
  listWorkspacePiSessions: vi.fn(), createWorkspacePiSession: vi.fn(), getPiSession: vi.fn(),
  deletePiSession: vi.fn(), resumePiSession: vi.fn(), createResourceTerminal: vi.fn(), connectTerminal: vi.fn(),
}))
vi.mock('@labweaver/client-sdk', async (original) => ({ ...await original<typeof Sdk>(), ...sdk }))
vi.mock('@/utils/sandbox', () => ({ downloadBlob: vi.fn() }))
vi.mock('@/composables/useProjects', () => ({ useProjects: () => projects }))
vi.mock('vue-router', async (original) => ({
  ...await original<typeof Router>(),
  useRoute: () => route, useRouter: () => ({}), RouterLink: { template: '<a><slot /></a>' },
}))
vi.mock('@/components/console/XtermConsole.vue', () => ({
  default: { props: ['sendResize'], template: '<div />', mounted(this: { sendResize: (cols: number, rows: number) => void }) { this.sendResize(97, 33) } },
}))
const workspace: Sdk.Workspace = {
  id: '0198f3a4-0000-7000-8000-000000000001', projectId: '0198f3a4-0000-7000-8000-000000000002', clusterId: 'cluster',
  name: '研究环境', piEnabled: true, parameters: {}, status: 'ready', revision: 1,
  createdAt: '2026-12-01T08:00:00Z', resources: [], sshEndpoints: [],
}
const projects = reactive({ selectedProjectId: workspace.projectId, selectedProject: { id: workspace.projectId, effectiveRole: 'editor' } })
const route = reactive({ params: { workspaceId: workspace.id }, query: { projectId: workspace.projectId } })
const session: Sdk.WorkspacePiSession = {
  id: '0198f3a4-0000-7000-8000-000000000011', workspaceId: workspace.id, mode: 'interactive', status: 'running',
  terminalId: '0198f3a4-0000-7000-8000-000000000012', createdAt: '2026-12-01T08:01:00Z',
}
const op = '0198f3a4-0000-7000-8000-000000000013'
const accepted = { workspaceId: workspace.id, operationId: op, status: 'accepted', statusUrl: `/api/v1/workspaces/operations/${op}` }
const succeeded = { ...accepted, status: 'succeeded', results: [] }
const stopped = { ...session, status: 'stopped', terminalId: null }
const headers = { 'Idempotency-Key': expect.any(String) }
const ok = <T>(data: T) => ({ data })
const error = { error: { status: 503, diagnosticCode: 'cluster_unavailable', requestId: 'req-pi', detail: 'private runtime output' } }
function buttons(text: string) {
  return [...document.querySelectorAll('button')].filter((button) => button.textContent?.trim() === text)
}
async function click(text: string) {
  const [button] = buttons(text)
  if (!button || button.disabled) throw new Error(`Button unavailable: ${text}`)
  button.click()
  await flushPromises()
}
async function mountDetail() {
  const view = mount(WorkspaceDetailView, { attachTo: document.body })
  await flushPromises()
  return view
}
function openSocket() {
  const socket = FakeWebSocket.instances.at(-1)!
  socket.readyState = FakeWebSocket.OPEN
  socket.dispatchEvent(new Event('open'))
  return socket
}
enableAutoUnmount(afterEach)
beforeEach(() => {
  projects.selectedProjectId = projects.selectedProject.id = route.query.projectId = workspace.projectId
  projects.selectedProject.effectiveRole = 'editor'
  FakeWebSocket.instances.length = 0
  vi.stubGlobal('WebSocket', FakeWebSocket)
  sdk.getWorkspace.mockResolvedValue(ok(workspace))
  sdk.listWorkspacePiSessions.mockResolvedValue(ok({ items: [session], nextCursor: null }))
  sdk.getWorkspaceOperation.mockResolvedValue(ok(succeeded))
  sdk.getPiSession.mockResolvedValue(ok(session))
  sdk.connectTerminal.mockImplementation(({ path }) => ok({ connectUrl: `/connect/terminals/${path.terminalId}` }))
})
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.resetAllMocks()
})

describe('native pi workspace sessions', () => {
  it('downloads a credential-free local binding even if the managed service is unavailable', async () => {
    sdk.getWorkspace.mockResolvedValue(ok({ ...workspace, parameters: { tokenFile: '/remote', modelKey: 'never-copy' } }))
    sdk.listWorkspacePiSessions.mockResolvedValue(error)
    const view = await mountDetail()
    expect(view.text()).toContain('单独授权')
    expect(view.text()).toContain('可能回显')
    await click('下载 workspace.json')
    const [blob, name] = vi.mocked(downloadBlob).mock.calls[0]
    expect(name).toBe('workspace.json')
    const reader = new FileReader()
    const { promise, resolve } = Promise.withResolvers<string>()
    reader.onload = () => resolve(String(reader.result))
    reader.readAsText(blob)
    expect(JSON.parse(await promise)).toEqual({
      baseUrl: 'https://portal.example.edu:9443', projectId: workspace.projectId, workspaceId: workspace.id, tokenFile: '',
    })
    expect(sdk.createWorkspacePiSession).not.toHaveBeenCalled()
  })

  it('keeps local pi limits visible and puts setup behind a working disclosure with real links', async () => {
    const view = await mountDetail()
    const details = view.get('.local-pi-details')
    const element = details.element as HTMLDetailsElement
    expect(element.open).toBe(false)
    expect(details.findAll('ol li').length).toBeGreaterThanOrEqual(3)
    expect(view.get('.local-pi-details summary').text()).toBe('本机配置与安全说明')
    await view.get('.local-pi-details summary').trigger('click')
    expect(element.open).toBe(true)
    const links = view.findAll('a')
    const help = links.find((link) => link.text() === '本机配置步骤')
    expect(help?.attributes('href')).toBe('/help/research#workspace-pi')
    expect(help?.attributes('target')).toBe('_blank')
    expect(help?.attributes('rel')).toContain('noopener')
    const downloads = links.find((link) => link.text() === 'CLI 下载')
    expect(downloads?.attributes('href')).toBe('/downloads')
    expect(view.text()).not.toContain('lw_task_create')
    expect(view.text()).not.toContain('lw_artifact_publish')
  })

  it('waits for the accepted operation and connects using only the interactive session handoff', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    sdk.listWorkspacePiSessions.mockResolvedValue(ok({ items: [], nextCursor: null }))
    sdk.createWorkspacePiSession.mockResolvedValue(ok({ ...accepted, piSessionId: session.id }))
    sdk.getWorkspaceOperation.mockResolvedValueOnce(ok({ ...succeeded, status: 'running' }))
    const view = await mountDetail()
    await click('新建交互会话')
    expect(sdk.createWorkspacePiSession).toHaveBeenCalledWith({ path: { id: workspace.id }, headers, body: { mode: 'interactive' } })
    expect(view.text()).toContain('创建 pi 会话进行中')
    expect(buttons('新建交互会话')[0].disabled).toBe(true)
    expect(sdk.getPiSession).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1000)
    await flushPromises()
    expect(sdk.getPiSession).toHaveBeenCalledWith({ path: { id: session.id } })
    expect(sdk.connectTerminal).toHaveBeenCalledWith({ path: { terminalId: session.terminalId } })
    const send = vi.spyOn(FakeWebSocket.instances[0], 'send')
    const socket = openSocket()
    await flushPromises()
    expect(socket.url).toContain(`/connect/terminals/${session.terminalId}`)
    expect(send).toHaveBeenCalledWith(JSON.stringify({ type: 'resize', cols: 97, rows: 33 }))
    expect(view.text()).toContain('已连接')
    expect(sdk.createResourceTerminal).not.toHaveBeenCalled()
  })

  it('recovers an ambiguous submission with the original idempotency key and retries a failed progress read without creating again', async () => {
    sdk.createWorkspacePiSession.mockRejectedValueOnce(new Error('network')).mockResolvedValueOnce(ok({ ...accepted, piSessionId: session.id }))
    sdk.getWorkspaceOperation.mockResolvedValueOnce(error)
    const view = await mountDetail()
    await click('新建交互会话')
    expect(view.text()).toContain('请求未确认')
    await click('刷新会话')
    await click('新建交互会话')
    expect(sdk.createWorkspacePiSession.mock.calls[1][0].headers).toEqual(sdk.createWorkspacePiSession.mock.calls[0][0].headers)
    expect(sdk.connectTerminal).not.toHaveBeenCalled()
    await click('重试')
    expect(sdk.createWorkspacePiSession).toHaveBeenCalledTimes(2)
    expect(sdk.connectTerminal).toHaveBeenCalledWith({ path: { terminalId: session.terminalId } })
  })

  it('rechecks the session and obtains a fresh handoff after a socket loss, expired ticket or manual disconnect', async () => {
    sdk.getPiSession.mockResolvedValueOnce(ok(session)).mockResolvedValue(ok({ ...session, terminalId: 'replaced' }))
    sdk.connectTerminal.mockReturnValueOnce(ok({ connectUrl: `/connect/terminals/${session.terminalId}` }))
      .mockReturnValueOnce({ error: { status: 410, diagnosticCode: 'gone' } })
    await mountDetail()
    await click('连接')
    openSocket().serverClose(4404, '')
    await flushPromises()
    await click('重新连接')
    expect(sdk.connectTerminal).toHaveBeenLastCalledWith({ path: { terminalId: 'replaced' } })
    await click('重新连接')
    const socket = openSocket()
    await click('断开连接')
    expect(socket.readyState).toBe(3)
    await click('重新连接')
    expect(sdk.getPiSession).toHaveBeenCalledTimes(4)
    expect(FakeWebSocket.instances.at(-1)?.url).toContain('/connect/terminals/replaced')
    expect(sdk.deletePiSession).not.toHaveBeenCalled()
    expect(sdk.createWorkspacePiSession).not.toHaveBeenCalled()
    expect(sdk.createResourceTerminal).not.toHaveBeenCalled()
  })

  it('stops only on confirmation and resumes the same session even when neither operation returns piSessionId', async () => {
    sdk.deletePiSession.mockResolvedValue(ok(accepted))
    sdk.resumePiSession.mockResolvedValue(ok(accepted))
    sdk.getPiSession.mockResolvedValueOnce(ok(session)).mockResolvedValueOnce(ok(stopped)).mockResolvedValue(ok({ ...session, terminalId: 'resumed' }))
    const view = await mountDetail()
    await click('连接')
    const socket = openSocket()
    await click('停止会话')
    await click('取消')
    expect(sdk.deletePiSession).not.toHaveBeenCalled()
    await click('停止会话')
    await click('确认停止')
    expect(socket.readyState).toBe(3)
    expect(sdk.deletePiSession).toHaveBeenCalledWith({ path: { id: session.id }, headers })
    expect(view.text()).toContain('已停止')
    await click('恢复会话')
    expect(sdk.resumePiSession).toHaveBeenCalledWith({ path: { id: session.id }, headers })
    expect(sdk.connectTerminal).toHaveBeenLastCalledWith({ path: { terminalId: 'resumed' } })
    expect(sdk.createWorkspacePiSession).not.toHaveBeenCalled()
  })

  it('retries the failed provisioning operation, preserving its original session without copying runtime output', async () => {
    sdk.createWorkspacePiSession.mockResolvedValue(ok({ ...accepted, piSessionId: session.id }))
    sdk.retryWorkspaceOperation.mockResolvedValue(ok(accepted))
    sdk.getWorkspaceOperation.mockResolvedValueOnce(ok({ ...succeeded, status: 'failed', results: [{ status: 'failed', diagnostic: error.error }] }))
    sdk.listWorkspacePiSessions.mockResolvedValue(ok({ items: [{ ...stopped, status: 'failed' }], nextCursor: null }))
    const view = await mountDetail()
    await click('新建交互会话')
    expect(view.get('[role="alert"]').text()).toContain('cluster_unavailable')
    expect(view.text()).not.toContain(error.error.detail)
    expect(buttons('恢复会话')).toHaveLength(0)
    expect(sdk.connectTerminal).not.toHaveBeenCalled()
    await click('重试失败步骤')
    expect(sdk.retryWorkspaceOperation).toHaveBeenCalledWith({ path: { id: op }, headers })
    expect(sdk.createWorkspacePiSession).toHaveBeenCalledTimes(1)
    expect(sdk.getPiSession).toHaveBeenCalledWith({ path: { id: session.id } })
    expect(sdk.connectTerminal).toHaveBeenCalledWith({ path: { terminalId: session.terminalId } })
  })

  it('retries failed reads without resubmitting writes and lists older RPC sessions as metadata only', async () => {
    sdk.listWorkspacePiSessions.mockResolvedValueOnce(error)
      .mockResolvedValueOnce(ok({ items: [session], nextCursor: 'older' }))
      .mockResolvedValueOnce(ok({ items: [{ ...session, id: 'rpc-session', mode: 'rpc' }], nextCursor: null }))
    sdk.getPiSession.mockResolvedValueOnce(error)
    const view = await mountDetail()
    await click('重试')
    expect(view.text()).toContain('rpc-session')
    expect(buttons('连接')).toHaveLength(1)
    await click('连接')
    expect(view.text()).toContain('req-pi')
    await click('重试')
    expect(sdk.connectTerminal).toHaveBeenCalledTimes(1)
    expect(sdk.createWorkspacePiSession).not.toHaveBeenCalled()
  })

  it.each([{ terminalId: null }, { mode: 'rpc' }, { workspaceId: 'another' }, { id: 'different' }, { status: 'interrupted' }])(
    'refuses a stale running row when the session detail has %o', async (change) => {
      sdk.getPiSession.mockResolvedValue(ok({ ...session, ...change }))
      const view = await mountDetail()
      await click('连接')
      expect(view.get('[role="alert"]').text()).toMatch(/未连接|暂不可用/)
      expect(sdk.connectTerminal).not.toHaveBeenCalled()
      expect(sdk.createResourceTerminal).not.toHaveBeenCalled()
    },
  )

  it('does not use an operation ID as a missing session ID or open a mismatched terminal URL', async () => {
    sdk.createWorkspacePiSession.mockResolvedValue(ok(accepted))
    sdk.connectTerminal.mockResolvedValue(ok({ connectUrl: '/connect/terminals/other' }))
    const view = await mountDetail()
    await click('新建交互会话')
    expect(view.text()).toContain('无法核对')
    expect(sdk.getPiSession).not.toHaveBeenCalled()
    await click('连接')
    expect(view.text()).toContain('连接地址无效')
    expect(FakeWebSocket.instances).toHaveLength(0)
    expect(sdk.createResourceTerminal).not.toHaveBeenCalled()
  })

  it.each([false, undefined])('fails closed for policy %s even with a user-supplied piEnabled parameter', async (piEnabled) => {
    sdk.getWorkspace.mockResolvedValue(ok({ ...workspace, piEnabled, parameters: { piEnabled: true } }))
    const view = await mountDetail()
    expect(view.text()).toMatch(/已禁用原生 pi|未提供此工作区的 pi 使用策略/)
    expect(sdk.listWorkspacePiSessions).not.toHaveBeenCalled()
    expect(buttons('新建交互会话')).toHaveLength(0)
    expect(buttons('下载 workspace.json')).toHaveLength(0)
  })

  it('closes the live connection on permission loss, leaving only metadata for the viewer', async () => {
    const view = await mountDetail()
    await click('连接')
    const socket = openSocket()
    projects.selectedProject.effectiveRole = 'viewer'
    await flushPromises()
    expect(socket.readyState).toBe(3)
    await click('查看状态')
    expect(view.text()).toContain('运行中')
    expect(view.text()).not.toContain(session.terminalId)
    expect(view.text()).not.toMatch(/新建交互会话|停止会话|恢复会话|重新连接/)
    expect(buttons('下载 workspace.json')).toHaveLength(0)
    expect(buttons('连接')).toHaveLength(0)
    expect(sdk.connectTerminal).toHaveBeenCalledTimes(1)
  })

  it('removes private output and stale actions when the server revokes access during a live connection', async () => {
    const view = await mountDetail()
    await click('连接')
    const socket = openSocket()
    sdk.getPiSession.mockResolvedValueOnce({ error: { status: 403, diagnosticCode: 'forbidden', detail: 'private output' } })
    await click('查看状态')
    expect(socket.readyState).toBe(3)
    expect(view.text()).not.toContain('private output')
    expect(view.text()).not.toContain(session.id)
    expect(buttons('下载 workspace.json')).toHaveLength(0)
    expect(buttons('新建交互会话')[0].disabled).toBe(true)
    expect(buttons('重新连接')).toHaveLength(0)
    await click('重试')
    expect(view.text()).toContain(session.id)
    expect(sdk.connectTerminal).toHaveBeenCalledTimes(1)
  })

  it('shows the readiness requirement and does not offer to resume a stopped workspace session', async () => {
    sdk.getWorkspace.mockResolvedValue(ok({ ...workspace, status: 'stopped' }))
    sdk.listWorkspacePiSessions.mockResolvedValue(ok({ items: [stopped], nextCursor: null }))
    const view = await mountDetail()
    expect(view.text()).toContain('请先启动工作区')
    expect(buttons('下载 workspace.json')).toHaveLength(0)
    expect(buttons('新建交互会话')[0].disabled).toBe(true)
    expect(buttons('恢复会话')).toHaveLength(0)
  })

  it('discards a late session detail after switching active projects even with the same route workspace id', async () => {
    const pending = Promise.withResolvers<{ data: Sdk.WorkspacePiSession }>()
    sdk.getPiSession.mockReturnValue(pending.promise)
    const view = await mountDetail()
    await click('连接')
    projects.selectedProjectId = projects.selectedProject.id = route.query.projectId = 'other-project'
    await flushPromises()
    pending.resolve(ok(session))
    await flushPromises()
    expect(view.text()).toContain('工作区与当前项目不匹配')
    expect(buttons('下载 workspace.json')).toHaveLength(0)
    expect(view.text()).not.toContain(session.id)
    expect(sdk.connectTerminal).not.toHaveBeenCalled()
  })
})

import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type { Resource, TemplateVersion, Workspace } from '@labweaver/client-sdk'
import TemplateListView from '@/views/workspace/TemplateListView.vue'
import WorkspaceDetailView from '@/views/workspace/WorkspaceDetailView.vue'
import WorkspaceListView from '@/views/workspace/WorkspaceListView.vue'
import { parseStatusUrl } from '@/utils/statusUrl'
import { groupTemplates, templateInputJson, templateVisibilityLabel, validateTemplateInput, workspaceNameMismatch, workspaceStateLabel } from '@/utils/workspace'

const sdk = vi.hoisted(() => ({
  listWorkspaces: vi.fn(),
  createWorkspace: vi.fn(),
  getWorkspace: vi.fn(),
  listTemplates: vi.fn(),
  createTemplate: vi.fn(),
  createTemplateVersion: vi.fn(),
  getResource: vi.fn(),
  startWorkspace: vi.fn(),
  stopWorkspace: vi.fn(),
  startWorkspaceResource: vi.fn(),
  stopWorkspaceResource: vi.fn(),
  cancelWorkspaceTask: vi.fn(),
  previewWorkspaceUpgrade: vi.fn(),
  upgradeWorkspace: vi.fn(),
  deleteWorkspace: vi.fn(),
  getWorkspaceOperation: vi.fn(),
  listClusters: vi.fn(),
  createResourceConsole: vi.fn(),
  connectConsole: vi.fn(),
}))
const projectState = vi.hoisted(() => ({ role: 'editor' as string }))
const authState = vi.hoisted(() => ({ roles: ['editor'] as string[] }))
const routeState = vi.hoisted(() => ({ params: {} as Record<string, string>, query: {} as Record<string, string> }))
const routerPush = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>()
  return { ...actual, useRouter: () => ({ push: routerPush }), useRoute: () => routeState, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => ({
    selectedProjectId: PROJECT,
    selectedProject: { id: PROJECT, name: '操作系统课题组', effectiveRole: projectState.role },
    projects: { kind: 'success', data: [{ id: PROJECT, name: '操作系统课题组' }] },
  }),
}))
vi.mock('@/composables/useAuth', () => ({
  useAuth: () => ({ user: { value: { expired: false, profile: { actor_id: '0198f3a4-0000-7000-8000-0000000000a1', roles: authState.roles } } } }),
}))

const PROJECT = '0198f3a4-0000-7000-8000-0000000000b1'
const OTHER_PROJECT = '0198f3a4-0000-7000-8000-0000000000b2'
const CLUSTER = '0198f3a4-0000-7000-8000-0000000000c9'
const WS_ID = '0198f3a4-0000-7000-8000-0000000000d7'
const OP = '0198f3a4-0000-7000-8000-0000000000aa'
const RES_CONTAINER = '0198f3a4-0000-7000-8000-0000000000e1'
const RES_VM = '0198f3a4-0000-7000-8000-0000000000e2'
const TPL_A_V1 = '0198f3a4-0000-7000-8000-0000000000f1'
const TPL_A_V2 = '0198f3a4-0000-7000-8000-0000000000f2'
const TPL_PLATFORM = '0198f3a4-0000-7000-8000-0000000000f3'

const workspace: Workspace = {
  id: WS_ID,
  projectId: PROJECT,
  clusterId: CLUSTER,
  name: '毕业设计',
  templateVersionId: TPL_A_V2,
  parameters: {},
  status: 'ready',
  revision: 3,
  createdAt: '2026-12-01T08:00:00.000Z',
  sshEndpoints: [],
  resources: [
    { logicalName: 'dev', resourceId: RES_CONTAINER, dependsOn: [], shared: true, deletePolicy: 'delete' },
    { logicalName: 'gpu', resourceId: RES_VM, dependsOn: ['dev'], shared: false, deletePolicy: 'retain' },
  ],
}
const resource = (id: string, kind: Resource['kind'], status: Resource['status'], ips: string[]): Resource => ({
  resourceId: id,
  projectId: PROJECT,
  billingProjectId: PROJECT,
  clusterId: CLUSTER,
  owner: { projectId: PROJECT, ownerService: 'workspace', ownerId: WS_ID },
  kind,
  status,
  revision: 2,
  createdAt: '2026-12-01T08:01:00.000Z',
  conditions: [],
  references: [],
  spec: {},
  observation: { ipAddresses: ips },
})
const containerResource = resource(RES_CONTAINER, 'container', 'ready', ['10.0.1.5'])
const vmResource = resource(RES_VM, 'vm', 'ready', ['10.0.2.7'])
const templateVersion = (id: string, name: string, version: string, visibility: TemplateVersion['visibility'], createdAt: string): TemplateVersion => ({
  id, name, version, visibility, createdAt,
  resources: [{ name: 'dev', kind: 'container', spec: {}, deletePolicy: 'delete' }],
  parameters: {},
  sharedDirectory: { sizeGiB: 5, backing: 'local' },
})
const templates: TemplateVersion[] = [
  templateVersion(TPL_A_V1, 'PyTorch GPU', 'v1', 'project', '2026-11-01T00:00:00.000Z'),
  templateVersion(TPL_A_V2, 'PyTorch GPU', 'v2', 'project', '2026-11-20T00:00:00.000Z'),
  templateVersion(TPL_PLATFORM, 'Ubuntu 24.04 VM', 'v1', 'platform', '2026-10-01T00:00:00.000Z'),
]
const problem = (status: number, diagnosticCode: string, detail: string) =>
  ({ type: `urn:labweaver:problem:${diagnosticCode}`, title: diagnosticCode, status, instance: 'urn:x', requestId: 'req-w', retryable: false, diagnosticCode, detail, violations: [] })
const accepted = (action: string) => ({ operationId: OP, workspaceId: WS_ID, status: 'accepted', statusUrl: `/api/v1/workspaces/operations/${OP}`, action })

function mockList() {
  sdk.listWorkspaces.mockResolvedValue({ data: { items: [workspace, { ...workspace, id: '0198f3a4-0000-7000-8000-0000000000d8', projectId: OTHER_PROJECT, name: '别的项目' }], nextCursor: null }, error: undefined })
  sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
}
function mockMembers() {
  sdk.getWorkspace.mockResolvedValue({ data: workspace, error: undefined })
  sdk.getResource.mockImplementation(async ({ path }: { path: { id: string } }) => ({
    data: path.id === RES_CONTAINER ? containerResource : vmResource,
    error: undefined,
  }))
}
const lastDialogButton = (text: string) =>
  [...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === text).at(-1)
// FormDialog content is teleported to document.body, so dialog controls are queried there.
async function setInput(testId: string, value: string) {
  const input = document.body.querySelector<HTMLInputElement>(`[data-testid="${testId}"]`)
  if (!input) throw new Error(`missing input ${testId}`)
  input.value = value
  input.dispatchEvent(new Event('input', { bubbles: true }))
  await flushPromises()
}
async function setSelect(testId: string, value: string) {
  const select = document.body.querySelector<HTMLSelectElement>(`[data-testid="${testId}"]`)
  if (!select) throw new Error(`missing select ${testId}`)
  select.value = value
  select.dispatchEvent(new Event('change', { bubbles: true }))
  await flushPromises()
}
function clickBody(testId: string) {
  const element = document.body.querySelector<HTMLElement>(`[data-testid="${testId}"]`)
  if (!element) throw new Error(`missing element ${testId}`)
  element.click()
}

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  projectState.role = 'editor'
  authState.roles = ['editor']
  routeState.params = {}
  routeState.query = {}
  document.body.innerHTML = ''
})

describe('workspace helpers', () => {
  it('labels workspace statuses and falls back to the raw value', () => {
    expect(workspaceStateLabel('creating')).toBe('创建中')
    expect(workspaceStateLabel('upgrade_failed')).toBe('升级失败')
    expect(workspaceStateLabel('brand_new')).toBe('brand_new')
    expect(templateVisibilityLabel('platform')).toBe('平台模板')
    expect(templateVisibilityLabel(null)).toBe('未标记')
  })

  it('groups template versions newest first and picks the latest', () => {
    const groups = groupTemplates(templates)
    expect(groups.map((group) => group.name)).toEqual(['PyTorch GPU', 'Ubuntu 24.04 VM'])
    const gpu = groups[0]
    expect(gpu.versions.map((version) => version.version)).toEqual(['v2', 'v1'])
    expect(gpu.latest.id).toBe(TPL_A_V2)
  })

  it('requires the exact workspace name to confirm deletion', () => {
    expect(workspaceNameMismatch('毕业设计', '')).toContain('请输入')
    expect(workspaceNameMismatch('毕业设计', ' 毕业设计 ')).toBeNull()
    expect(workspaceNameMismatch('毕业设计', '毕')).toContain('名称不一致')
  })
})

describe('statusUrl', () => {
  it('parses workspace operation status URLs', () => {
    expect(parseStatusUrl(`/api/v1/workspaces/operations/${OP}`, 'http://portal.test')).toEqual({ kind: 'workspace-operation', id: OP })
    expect(parseStatusUrl(`/api/v1/workspaces/operations/not-a-uuid`, 'http://portal.test')).toBeNull()
  })
})

describe('WorkspaceListView', () => {
  it('lists only the selected project workspaces with member count and template', async () => {
    mockList()
    const wrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.listWorkspaces).toHaveBeenCalled()
    expect(wrapper.text()).toContain('毕业设计')
    expect(wrapper.text()).not.toContain('别的项目')
    expect(wrapper.text()).toContain('PyTorch GPU v2')
    wrapper.unmount()
  })

  it('shows the empty state when the project has no workspace and the error state when the list fails', async () => {
    sdk.listWorkspaces.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
    const empty = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    expect(empty.text()).toContain('当前项目还没有工作区。')
    empty.unmount()

    sdk.listWorkspaces.mockResolvedValue({ data: undefined, error: problem(500, 'workspace_store_unavailable', '工作区存储暂时不可用') })
    const failed = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    expect(failed.get('[role="alert"]').text()).toContain('工作区存储暂时不可用')
    failed.unmount()
  })

  it('validates the name, creates through the operation tracker and maps placement_conflict to the manual', async () => {
    mockList()
    sdk.listClusters.mockResolvedValue({ data: { items: [{ id: CLUSTER, name: 'primary', status: 'ready' }], nextCursor: null }, error: undefined })
    sdk.createWorkspace.mockResolvedValue({ data: accepted('create'), error: undefined })
    sdk.getWorkspaceOperation.mockResolvedValue({ data: { operationId: OP, workspaceId: WS_ID, status: 'running', action: 'create', results: [], createdAt: '2026-12-01T08:00:00.000Z' }, error: undefined })
    const wrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="ws-create-open"]').trigger('click')
    await flushPromises()
    clickBody('ws-create-submit')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="ws-error-name"]')?.textContent).toContain('请输入工作区名称')
    expect(sdk.createWorkspace).not.toHaveBeenCalled()

    await setInput('ws-create-name', ' 毕业设计环境 ')
    clickBody('ws-create-submit')
    await flushPromises()
    expect(sdk.createWorkspace).toHaveBeenCalledWith({
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { projectId: PROJECT, clusterId: CLUSTER, name: '毕业设计环境' },
    })
    expect(sdk.getWorkspaceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    wrapper.unmount()

    // A template whose shared directory cannot be placed fails with a linked explanation.
    sdk.createWorkspace.mockResolvedValue({ data: undefined, error: problem(422, 'placement_conflict', 'A network shared directory requires every member to be a virtual machine, but gpu is a container') })
    const second = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    await second.get('[data-testid="ws-create-open"]').trigger('click')
    await flushPromises()
    await setInput('ws-create-name', '冲突工作区')
    clickBody('ws-create-submit')
    await flushPromises()
    const banner = [...document.body.querySelectorAll('[role="alert"]')].at(-1)
    expect(banner?.textContent).toContain('共享目录的放置约束无法满足')
    expect(banner?.textContent).toContain('A network shared directory requires')
    expect(banner?.querySelector('a.diagnostic-help')?.getAttribute('href')).toBe('/help/student#placement_conflict')
    second.unmount()
  })

  it('is read-only for viewers', async () => {
    projectState.role = 'viewer'
    mockList()
    const wrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[data-testid="ws-readonly"]').text()).toContain('viewer')
    expect(wrapper.find('[data-testid="ws-create-open"]').exists()).toBe(false)
    wrapper.unmount()
  })
})

describe('WorkspaceDetailView', () => {
  it('shows member machines with kind, status and experiment IPs', async () => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.getWorkspace).toHaveBeenCalledWith({ path: { id: WS_ID } })
    expect(sdk.getResource).toHaveBeenCalledWith({ path: { id: RES_CONTAINER } })
    expect(wrapper.text()).toContain('dev')
    expect(wrapper.text()).toContain('容器')
    expect(wrapper.text()).toContain('虚拟机')
    expect(wrapper.text()).toContain('10.0.1.5')
    expect(wrapper.text()).toContain('10.0.2.7')
    expect(wrapper.get('[data-testid="ws-state"]').text()).toContain('就绪')
    wrapper.unmount()
  })

  it('reports a missing workspace as an error state', async () => {
    routeState.params = { workspaceId: WS_ID }
    sdk.getWorkspace.mockResolvedValue({ data: undefined, error: problem(404, 'workspace_not_found', 'Workspace not found') })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[role="alert"]').text()).toContain('Workspace not found')
    wrapper.unmount()
  })

  it('starts a stopped member machine through the workspace operation API', async () => {
    routeState.params = { workspaceId: WS_ID }
    sdk.getWorkspace.mockResolvedValue({ data: workspace, error: undefined })
    sdk.getResource.mockResolvedValue({ data: { ...containerResource, status: 'stopped', observation: null }, error: undefined })
    sdk.startWorkspaceResource.mockResolvedValue({ data: accepted('start'), error: undefined })
    sdk.getWorkspaceOperation.mockResolvedValue({ data: { operationId: OP, workspaceId: WS_ID, status: 'running', action: 'start', results: [], createdAt: '2026-12-01T08:00:00.000Z' }, error: undefined })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="ws-member-start-dev"]').trigger('click')
    await flushPromises()
    expect(sdk.startWorkspaceResource).toHaveBeenCalledWith({
      path: { id: WS_ID, resourceId: RES_CONTAINER },
      headers: { 'Idempotency-Key': expect.any(String) },
    })
    expect(sdk.getWorkspaceOperation).toHaveBeenCalledWith({ path: { id: OP } })
    wrapper.unmount()
  })

  it('opens the desktop console for a ready container member', async () => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    sdk.createResourceConsole.mockResolvedValue({ data: { consoleId: 'c-1', connectUrl: '/connect/consoles/c-1' }, error: undefined })
    sdk.connectConsole.mockResolvedValue({ data: { connectUrl: '/connect/consoles/c-1' }, error: undefined })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body, global: { stubs: { NoVncConsole: true, XtermConsole: true } } })
    await flushPromises()
    await wrapper.get('[data-testid="ws-member-desktop-dev"]').trigger('click')
    await flushPromises()
    clickBody('console-open-vnc')
    await flushPromises()
    expect(sdk.createResourceConsole).toHaveBeenCalledWith({ path: { id: RES_CONTAINER }, headers: { 'Idempotency-Key': expect.any(String) }, body: { kind: 'vnc' } })
    expect(sdk.connectConsole).toHaveBeenCalledWith({ path: { consoleId: 'c-1' }, headers: { 'Idempotency-Key': expect.any(String) } })
    wrapper.unmount()
  })

  it('deletes only after the typed name matches and confirms with confirmName', async () => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    sdk.deleteWorkspace.mockResolvedValue({ data: accepted('delete'), error: undefined })
    sdk.getWorkspaceOperation.mockResolvedValue({ data: { operationId: OP, workspaceId: WS_ID, status: 'running', action: 'delete', results: [], createdAt: '2026-12-01T08:00:00.000Z' }, error: undefined })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="ws-delete-open"]').trigger('click')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="ws-delete-mismatch"]')?.textContent).toContain('请输入工作区名称')
    expect((lastDialogButton('删除') as HTMLButtonElement).disabled).toBe(true)

    await setInput('ws-delete-name', '错误名称')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="ws-delete-mismatch"]')?.textContent).toContain('名称不一致')

    await setInput('ws-delete-name', '毕业设计')
    await flushPromises()
    expect((lastDialogButton('删除') as HTMLButtonElement).disabled).toBe(false)
    lastDialogButton('删除')?.click()
    await flushPromises()
    expect(sdk.deleteWorkspace).toHaveBeenCalledWith({
      path: { id: WS_ID },
      query: { confirmName: '毕业设计' },
      headers: { 'Idempotency-Key': expect.any(String) },
    })
    wrapper.unmount()
  })

  it('previews a template upgrade and applies it with the preview id', async () => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    sdk.previewWorkspaceUpgrade.mockResolvedValue({
      data: {
        previewId: '0198f3a4-0000-7000-8000-0000000000b8', workspaceId: WS_ID, targetTemplateVersionId: TPL_A_V1, expectedRevision: 3,
        expiresAt: '2026-12-10T09:00:00.000Z', resourceFingerprints: {},
        changes: [{ logicalName: 'dev', action: 'update', restartRequired: true, deletesResource: false }],
      },
      error: undefined,
    })
    sdk.upgradeWorkspace.mockResolvedValue({ data: accepted('upgrade'), error: undefined })
    sdk.getWorkspaceOperation.mockResolvedValue({ data: { operationId: OP, workspaceId: WS_ID, status: 'running', action: 'upgrade', results: [], createdAt: '2026-12-01T08:00:00.000Z' }, error: undefined })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()

    await wrapper.get('[data-testid="ws-upgrade-open"]').trigger('click')
    await flushPromises()
    expect(sdk.previewWorkspaceUpgrade).not.toHaveBeenCalled()
    await setSelect('ws-upgrade-target', TPL_A_V1)
    clickBody('ws-upgrade-preview')
    await flushPromises()
    expect(sdk.previewWorkspaceUpgrade).toHaveBeenCalledWith({
      path: { id: WS_ID },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { targetTemplateVersionId: TPL_A_V1, expectedRevision: 3 },
    })
    const preview = document.body.querySelector('[data-testid="ws-upgrade-preview-body"]')
    expect(preview?.textContent).toContain('变更规格')
    expect(preview?.textContent).toContain('需要重启')

    lastDialogButton('确认升级')?.click()
    await flushPromises()
    expect(sdk.upgradeWorkspace).toHaveBeenCalledWith({
      path: { id: WS_ID },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { previewId: '0198f3a4-0000-7000-8000-0000000000b8', expectedRevision: 3 },
    })
    wrapper.unmount()
  })
})

describe('TemplateListView', () => {
  it('lists templates grouped by name with visibility and filters by search', async () => {
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.text()).toContain('PyTorch GPU')
    expect(wrapper.text()).toContain('v2')
    expect(wrapper.text()).toContain('项目模板')
    expect(wrapper.text()).toContain('平台模板')
    expect(wrapper.text()).toContain('5 GiB · 本地存储')

    await wrapper.get('[data-testid="tpl-search"]').setValue('ubuntu')
    await flushPromises()
    expect(wrapper.text()).toContain('Ubuntu 24.04 VM')
    expect(wrapper.text()).not.toContain('PyTorch GPU')
    wrapper.unmount()
  })

  it('opens a platform template as read-only', async () => {
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    const rows = wrapper.findAll('[data-testid="tpl-view"]')
    const platformRow = rows.find((row) => row.text() === 'Ubuntu 24.04 VM')
    await platformRow?.trigger('click')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="tpl-platform-readonly"]')?.textContent).toContain('平台模板只读')
    expect(document.body.querySelector('[data-testid="tpl-resource-dev"]')?.textContent).toContain('容器')
    wrapper.unmount()
  })

  it('shows the error state when templates cannot be loaded', async () => {
    sdk.listTemplates.mockResolvedValue({ data: undefined, error: problem(503, 'template_store_unavailable', '模板存储暂时不可用') })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get('[role="alert"]').text()).toContain('模板存储暂时不可用')
    wrapper.unmount()
  })
})

describe('template input validation', () => {
  it('rejects broken definitions and accepts a minimal template', () => {
    expect(validateTemplateInput('{').ok).toBe(false)
    expect(validateTemplateInput('{"version":"v1","resources":[]}').ok).toBe(false)
    expect(validateTemplateInput('{"name":"a","version":"v1","resources":[]}').ok).toBe(true)
    const badKind = validateTemplateInput('{"name":"a","version":"v1","resources":[{"name":"x","kind":"pod","spec":{},"deletePolicy":"delete"}]}')
    expect(badKind.ok).toBe(false)
    expect(!badKind.ok && badKind.error).toContain('kind')
    const duplicate = validateTemplateInput('{"name":"a","version":"v1","resources":[{"name":"x","kind":"container","spec":{},"deletePolicy":"delete"},{"name":"x","kind":"container","spec":{},"deletePolicy":"delete"}]}')
    expect(!duplicate.ok && duplicate.error).toContain('重复')
    const reserved = validateTemplateInput('{"name":"a","version":"v1","resources":[{"name":"project-work","kind":"container","spec":{},"deletePolicy":"delete"}]}')
    expect(!reserved.ok && reserved.error).toContain('project-work')
  })

  it('prefills family JSON without row metadata', () => {
    const parsed = JSON.parse(templateInputJson(templates[1]))
    expect(Object.keys(parsed).sort()).toEqual(['name', 'resources', 'sharedDirectory', 'version'])
    expect(parsed.name).toBe('PyTorch GPU')
    expect(parsed.version).toBe('v2')
  })
})

describe('template maintenance', () => {
  it('hides publishing from non-admins and says who may publish', async () => {
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="tpl-new"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="tpl-admin-only"]').text()).toContain('平台管理员')
    wrapper.unmount()
  })

  it('publishes a new template after client-side validation', async () => {
    authState.roles = ['platform_admin']
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    sdk.createTemplate.mockResolvedValue({ data: templates[0], error: undefined })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()

    await setInput('tpl-editor-json', '{ not json')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="tpl-editor-error"]')?.textContent).toContain('JSON 解析失败')
    expect(sdk.createTemplate).not.toHaveBeenCalled()

    await setInput('tpl-editor-json', JSON.stringify({ name: '新模板', version: 'v1', resources: [] }))
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplate).toHaveBeenCalledWith({
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { name: '新模板', version: 'v1', resources: [] },
    })
    wrapper.unmount()
  })

  it('prefills a new version from the family latest and posts it to the family', async () => {
    authState.roles = ['platform_admin']
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    sdk.createTemplateVersion.mockResolvedValue({ data: templates[1], error: undefined })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    const rows = wrapper.findAll('[data-testid="tpl-new-version"]')
    await rows[0].trigger('click')
    await flushPromises()
    const textarea = document.body.querySelector('[data-testid="tpl-editor-json"]') as HTMLTextAreaElement
    const prefill = JSON.parse(textarea.value)
    expect(prefill.name).toBe('PyTorch GPU')
    expect(prefill.version).toBe('v2')
    expect(textarea.value).not.toContain(TPL_A_V2)
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplateVersion).toHaveBeenCalledWith({
      path: { id: TPL_A_V2 },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: expect.objectContaining({ name: 'PyTorch GPU', version: 'v2' }),
    })
    wrapper.unmount()
  })

  it('surfaces a server rejection in the editor', async () => {
    authState.roles = ['platform_admin']
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    sdk.createTemplate.mockResolvedValue({ data: undefined, error: problem(422, 'invalid_argument', 'template name is empty') })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setInput('tpl-editor-json', JSON.stringify({ name: '模板', version: 'v1', resources: [] }))
    clickBody('tpl-editor-submit')
    await flushPromises()
    const banner = [...document.body.querySelectorAll('[role="alert"]')].at(-1)
    expect(banner?.textContent).toContain('template name is empty')
    wrapper.unmount()
  })
})
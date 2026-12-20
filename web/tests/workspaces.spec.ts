import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { advanceSessionEpoch } from '@/api/session'
import type { Resource, TemplateVersion, Workspace } from '@labweaver/client-sdk'
import TemplateListView from '@/views/workspace/TemplateListView.vue'
import WorkspaceDetailView from '@/views/workspace/WorkspaceDetailView.vue'
import WorkspaceListView from '@/views/workspace/WorkspaceListView.vue'
import { parseStatusUrl } from '@/utils/statusUrl'
import { groupTemplates, templateInputJson, templateVisibilityLabel, validateTemplateInput, workspaceNameMismatch, workspaceStateLabel } from '@/utils/workspace'

const sdk = vi.hoisted(() => ({
  listWorkspaces: vi.fn(),
  listResources: vi.fn(),
  exportResource: vi.fn(),
  listWorkspacePiSessions: vi.fn(),
  createWorkspace: vi.fn(),
  getWorkspace: vi.fn(),
  listTemplates: vi.fn(),
  listSandboxProfiles: vi.fn(),
  listImages: vi.fn(),
  experimentListCourses: vi.fn(),
  getMe: vi.fn(),
  experimentListMembers: vi.fn(),
  experimentGetCourse: vi.fn(),
  createResourceTerminal: vi.fn(),
  connectTerminal: vi.fn(),
  retryWorkspaceOperation: vi.fn(),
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
  deleteWorkspaceResource: vi.fn(),
  getWorkspaceOperation: vi.fn(),
  listClusters: vi.fn(),
  createResourceConsole: vi.fn(),
  connectConsole: vi.fn(),
}))
const projectState = vi.hoisted(() => ({ role: 'editor' as string }))
const account = { issuer: 'school', subject: 'instructor', roles: ['teacher'] }
const routeState = vi.hoisted(() => ({ params: {} as Record<string, string>, query: {} as Record<string, string> }))
const routerPush = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>()
  return { ...actual, useRouter: () => ({ push: routerPush, replace: vi.fn() }), useRoute: () => routeState, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})
vi.mock('@/composables/useProjects', () => ({
  useProjects: () => {
    const selectedProject = { id: PROJECT, name: '操作系统课题组', effectiveRole: projectState.role }
    return {
      selectedProjectId: PROJECT,
      selectedProject,
      projects: { kind: 'success', data: [selectedProject, { id: OTHER_PROJECT, name: '只读项目', effectiveRole: 'viewer' }] },
      hasMore: false, loadingMore: false, loadMoreError: null,
    }
  },
}))
vi.mock('@/composables/useAuth', () => ({
  useAuth: () => ({ user: { value: { expired: false, profile: { actor_id: '0198f3a4-0000-7000-8000-0000000000a1', roles: [] } } } }),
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
const volume = {
  ...resource('0198f3a4-0000-7000-8000-0000000000e3', 'volume', 'ready', []),
  owner: { ...vmResource.owner, ownerId: '0198f3a4-0000-7000-8000-0000000000d8' },
  spec: { shared: true, private: false },
}
const retainedWorkspace: Workspace = {
  ...workspace, status: 'deleted', templateVersionId: null,
  resources: [{ logicalName: 'project-work', shared: true, deletePolicy: 'retain', resourceId: volume.resourceId, dependsOn: [] }],
}
const templateVersion = (id: string, name: string, version: string, visibility: TemplateVersion['visibility'], createdAt: string): TemplateVersion => ({
  id, name, version, visibility, createdAt, ownerId: visibility === 'project' ? PROJECT : null,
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
const baseProfile = {
  name: 'research', imageId: RES_CONTAINER, cpu: '500m', memory: '1Gi', diskGiB: 8, maxTimeoutSeconds: 600,
  egressPolicy: 'limited', sudo: false, dockerMode: 'none', gpu: null, nodeGroup: null,
}
const DESKTOP_ID = '0198f3a4-0000-7000-8000-0000000000e9'
const desktopProfile = { ...baseProfile, imageId: DESKTOP_ID }
const desktopTemplate: TemplateVersion = {
  ...templates[1],
  resources: [{ name: 'dev', kind: 'container', spec: { profile: desktopProfile, desktop: true }, deletePolicy: 'delete' }],
}
function mockCatalog() {
  mockList()
  sdk.experimentListCourses.mockResolvedValue({ data: { items: [], nextCursor: null } })
  sdk.listImages.mockResolvedValue({ data: { items: [
    { name: '内置镜像', imageId: RES_CONTAINER, status: 'ready', kind: 'container' },
    { name: 'ubuntu-24.04-desktop', imageId: DESKTOP_ID, status: 'ready', kind: 'container', capabilities: { desktop: true } },
    { name: '项目工具', projectId: PROJECT, imageId: RES_VM, status: 'ready', kind: 'container' },
    { name: '其他项目镜像', projectId: OTHER_PROJECT, imageId: OTHER_PROJECT, status: 'ready', kind: 'container' },
    { name: '停用镜像', imageId: TPL_A_V1, status: 'disabled', kind: 'container' },
  ] } })
  sdk.listSandboxProfiles.mockImplementation(async ({ query }) => ({ data: query.cursor
    ? { items: [{ ...baseProfile, enabled: true, idleDefaultSeconds: 50, revision: 3 }], nextCursor: null }
    : { items: [{ ...baseProfile, name: 'disabled', enabled: false }], nextCursor: 'second' },
  }))
}
function mockClusters() {
  sdk.listClusters.mockResolvedValue({ data: { items: [{ id: CLUSTER, name: '实验集群', status: 'ready' }], nextCursor: null } })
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

beforeEach(() => {
  advanceSessionEpoch()
  sdk.getMe.mockResolvedValue({ data: { ...account, roles: [] } })
  sdk.experimentListCourses.mockResolvedValue({ data: { items: [], nextCursor: null } })
})
afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  projectState.role = 'editor'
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
    expect(templateVisibilityLabel(null)).toBe('平台模板')
  })

  it('groups template versions newest first and picks the latest', () => {
    const groups = groupTemplates(templates)
    expect(groups.map((group) => group.name)).toEqual(['PyTorch GPU', 'Ubuntu 24.04 VM'])
    const gpu = groups[0]
    expect(gpu.versions.map((version) => version.version)).toEqual(['v2', 'v1'])
    expect(gpu.latest.id).toBe(TPL_A_V2)
  })

  it('never mixes versions with identical names in different scopes', () => {
    const cross = { ...templates[0], ownerId: OTHER_PROJECT }
    const platform = { ...templates[0], visibility: 'platform' as const, ownerId: null }
    const groups = groupTemplates([...templates.slice(0, 2), cross, platform])
    expect(groups.map((item) => item.versions.map((version) => version.ownerId))).toEqual([[PROJECT, PROJECT], [OTHER_PROJECT], [null]])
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
  it.each(['viewer', 'editor'])('loads only standalone containers of this project on demand for %s', async (role) => {
    projectState.role = role
    mockList()
    const standalone = { ...containerResource, owner: { ownerService: 'project', ownerId: PROJECT, projectId: PROJECT } }
    sdk.listResources.mockResolvedValueOnce({ data: { items: [
      { ...standalone, resourceId: 'other-project', projectId: OTHER_PROJECT },
      { ...standalone, resourceId: 'other-owner', owner: { ...standalone.owner, ownerId: WS_ID } },
      { ...containerResource, resourceId: 'workspace-member' },
    ], nextCursor: 'second' } }).mockResolvedValue({ data: { items: [standalone], nextCursor: null } })
    const wrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    expect(sdk.listResources).not.toHaveBeenCalled()
    const details = wrapper.get('details.containers')
    details.element.setAttribute('open', '')
    await details.trigger('toggle')
    await flushPromises()
    expect(sdk.listResources).toHaveBeenLastCalledWith(expect.objectContaining({
      query: { projectId: PROJECT, ownerId: PROJECT, kind: 'container', limit: 200, cursor: 'second' },
    }))
    expect(details.findAll('tbody tr')).toHaveLength(1)
    expect(details.get('tbody').text()).toContain(RES_CONTAINER)
    expect(details.text()).not.toMatch(/other-project|other-owner|workspace-member/)
    expect(details.find(`[data-testid="resource-export-${RES_CONTAINER}"]`).exists()).toBe(role === 'editor')
    expect(details.find('tbody button').exists()).toBe(role === 'editor')
    wrapper.unmount()
  })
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

  it('flags deleted workspaces whose shared volume is still retained', async () => {
    const bareDeleted = { ...retainedWorkspace, id: '0198f3a4-0000-7000-8000-0000000000d9', name: '已清理的工作区', resources: [] }
    const readyWorkspace = { ...workspace, id: '0198f3a4-0000-7000-8000-0000000000d6', name: '运行中的工作区' }
    sdk.listWorkspaces.mockResolvedValue({ data: { items: [retainedWorkspace, readyWorkspace, bareDeleted], nextCursor: null }, error: undefined })
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    const wrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    const pending = wrapper.get(`[data-testid="ws-release-pending-${WS_ID}"]`)
    expect(pending.text()).toContain('共享卷未释放，可能继续计费')
    expect(pending.text()).toContain('去释放共享卷')
    expect(pending.attributes('data-to')).toContain(`/workspaces/${WS_ID}`)
    expect(wrapper.find(`[data-testid="ws-release-pending-${readyWorkspace.id}"]`).exists()).toBe(false)
    expect(wrapper.find(`[data-testid="ws-release-pending-${bareDeleted.id}"]`).exists()).toBe(false)
    wrapper.unmount()

    projectState.role = 'viewer'
    const readonlyWrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    const readonlyPending = readonlyWrapper.get(`[data-testid="ws-release-pending-${WS_ID}"]`)
    expect(readonlyPending.text()).toContain('查看共享卷')
    expect(readonlyPending.text()).not.toContain('去释放共享卷')
    readonlyWrapper.unmount()
    projectState.role = 'editor'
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

  it('uses a registered cluster with unknown readiness and retries only failed steps for the selected version', async () => {
    mockList()
    sdk.listClusters.mockResolvedValue({ data: { items: [{ id: CLUSTER, name: '实验集群', status: 'unknown' }], nextCursor: null } })
    routeState.query = { projectId: PROJECT, templateVersionId: TPL_A_V2 }
    sdk.createWorkspace.mockResolvedValue({ data: accepted('create') })
    const failed = { operationId: OP, workspaceId: WS_ID, status: 'failed', results: [{ logicalName: 'dev', status: 'failed', diagnostic: { detail: '节点暂不可用' } }] }
    sdk.getWorkspaceOperation.mockResolvedValueOnce({ data: failed }).mockResolvedValueOnce({ data: { ...failed, status: 'succeeded', results: [] } })
    sdk.retryWorkspaceOperation.mockResolvedValue({ data: accepted('retry') })
    const wrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    expect(document.body.querySelector<HTMLSelectElement>('[data-testid="ws-create-template"]')?.value).toBe(TPL_A_V2)
    expect(document.body.textContent).toContain('仍可提交')
    await setInput('ws-create-name', '建'.repeat(41))
    clickBody('ws-create-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('120 字节')
    expect(sdk.createWorkspace).not.toHaveBeenCalled()
    await setInput('ws-create-name', '试验环境')
    clickBody('ws-create-submit')
    await flushPromises()
    expect(sdk.createWorkspace).toHaveBeenCalledWith(expect.objectContaining({ body: { projectId: PROJECT, clusterId: CLUSTER, templateVersionId: TPL_A_V2, name: '试验环境' } }))
    expect(wrapper.text()).toContain('dev：节点暂不可用')
    await wrapper.get('[data-testid="ws-retry"]').trigger('click')
    await flushPromises()
    expect(sdk.retryWorkspaceOperation).toHaveBeenCalledWith(expect.objectContaining({ path: { id: OP } }))
    expect(sdk.createWorkspace).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).toContain('试验环境」已创建')
    wrapper.unmount()
  })

  it('does not downgrade a hidden template to an empty workspace or forget parameters across selections', async () => {
    mockList()
    mockClusters()
    routeState.query = { projectId: PROJECT, templateVersionId: TPL_A_V1 }
    sdk.listTemplates.mockResolvedValue({ data: { items: [
      { ...templates[0], ownerId: OTHER_PROJECT, name: '他人的项目' },
      { ...templates[1], parameters: { count: { fields: [{ resource: 'dev', pointer: '/count' }] } } },
      { ...templates[2], visibility: 'course', name: '实验专用' },
    ], nextCursor: null } })
    sdk.createWorkspace.mockResolvedValue({ error: problem(422, 'invalid_argument', '请重新核对') })
    const wrapper = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    await setInput('ws-create-name', '实验项目')
    clickBody('ws-create-submit')
    await flushPromises()
    expect(document.body.textContent).not.toContain('他人的项目')
    expect(document.body.textContent).not.toContain('实验专用')
    expect(sdk.createWorkspace).not.toHaveBeenCalled()
    await setSelect('ws-create-template', TPL_A_V2)
    await setInput('ws-param-0', '3')
    await setSelect('ws-create-template', '')
    await setSelect('ws-create-template', TPL_A_V2)
    clickBody('ws-create-submit')
    await flushPromises()
    expect(sdk.createWorkspace).toHaveBeenCalledWith(expect.objectContaining({ body: expect.objectContaining({ templateVersionId: TPL_A_V2, parameters: { count: 3 } }) }))
    expect(document.body.querySelector<HTMLInputElement>('[data-testid="ws-param-0"]')?.value).toBe('3')
    wrapper.unmount()
  })

  it('shows the additional desktop memory before requesting a workspace', async () => {
    mockList()
    mockClusters()
    sdk.listTemplates.mockResolvedValue({ data: { items: [desktopTemplate], nextCursor: null } })
    const view = mount(WorkspaceListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="ws-create-open"]').trigger('click')
    await flushPromises()
    await setSelect('ws-create-template', TPL_A_V2)
    expect(document.querySelector('.machines')?.textContent).toContain('桌面另加 1 GiB · 总内存 2048Mi')
    view.unmount()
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

  it('opens the selected stopped member export without stopping the workspace or its machines', async () => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    sdk.getResource.mockImplementation(async ({ path }) => ({
      data: path.id === RES_CONTAINER ? { ...containerResource, status: 'stopped', spec: { profile: baseProfile } } : vmResource,
    }))
    sdk.exportResource.mockResolvedValue({ error: problem(403, 'forbidden', '无导出权限') })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.get(`[data-testid="resource-export-${RES_VM}"]`).text()).toContain('导出')
    await wrapper.get(`[data-testid="resource-export-${RES_CONTAINER}"]`).trigger('click')
    await flushPromises()
    expect(document.body.querySelector('[role="dialog"]')?.textContent).toContain('workspace.tar.gz')
    expect(document.body.querySelector('[role="dialog"]')?.textContent).toContain('8 GiB')
    clickBody('resource-export-confirm')
    await flushPromises()
    expect(sdk.exportResource).toHaveBeenCalledWith({ path: { id: RES_CONTAINER }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(document.body.textContent).toContain('无导出权限')
    expect(sdk.stopWorkspace).not.toHaveBeenCalled()
    expect(sdk.stopWorkspaceResource).not.toHaveBeenCalled()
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

  it('opens a shell on the selected container without requiring a typed resource id', async () => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    sdk.createResourceTerminal.mockResolvedValue({ data: { terminalId: OP } })
    sdk.connectTerminal.mockResolvedValue({ error: problem(403, 'forbidden', '终端权限不足') })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body, global: { stubs: { XtermConsole: true } } })
    await flushPromises()
    await wrapper.get('[data-testid="ws-terminal-dev"]').trigger('click')
    await flushPromises()
    expect(sdk.createResourceTerminal).toHaveBeenCalledWith(expect.objectContaining({ path: { id: RES_CONTAINER }, body: {} }))
    expect(sdk.connectTerminal).toHaveBeenCalledWith({ path: { terminalId: OP } })
    expect(document.body.textContent).toContain('终端权限不足')
    wrapper.unmount()
  })

  it.each([
    { status: 'ready', spec: {} },
    { status: 'ready', spec: { desktop: false } },
    { status: 'ready', spec: { desktop: 'true' } },
    { status: 'stopped', spec: { desktop: true } },
  ])('hides VNC for a container without an enabled, running desktop: %o', async ({ status, spec }) => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    sdk.getResource.mockResolvedValueOnce({ data: { ...containerResource, status, spec } })
    const view = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    expect(view.find('[data-testid="ws-member-desktop-dev"]').exists()).toBe(false)
    expect(view.find('[data-testid="ws-terminal-dev"]').exists()).toBe(status === 'ready')
    view.unmount()
  })

  it('opens VNC only for a ready desktop and uses the runtime total without adding the budget twice', async () => {
    routeState.params = { workspaceId: WS_ID }
    mockMembers()
    sdk.getResource.mockResolvedValueOnce({ data: {
      ...containerResource, spec: { desktop: true, desktopBaseMemory: '1Gi', profile: { ...desktopProfile, memory: '2048Mi' } },
    } })
    sdk.createResourceConsole.mockResolvedValue({ data: { consoleId: 'c-1', connectUrl: '/connect/consoles/c-1' }, error: undefined })
    sdk.connectConsole.mockResolvedValue({ data: { connectUrl: '/connect/consoles/c-1' }, error: undefined })
    const wrapper = mount(WorkspaceDetailView, { attachTo: document.body, global: { stubs: { NoVncConsole: true, XtermConsole: true } } })
    await flushPromises()
    expect(wrapper.text()).toContain('基础内存 1Gi + 桌面 1 GiB · 总内存 2048Mi')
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
    const retained = document.body.querySelector('[data-testid="ws-delete-retained"]')
    expect(retained?.textContent).toContain('gpu')
    expect(retained?.textContent).toContain(RES_VM)
    expect(retained?.textContent).toContain('不会随工作区删除，仍可能继续计费')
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

  it('refuses to export a local credential binding from an HTTP portal', async () => {
    routeState.params = { workspaceId: WS_ID }
    sdk.getWorkspace.mockResolvedValue({ data: { ...workspace, templateVersionId: null, resources: [], piEnabled: true } })
    sdk.listWorkspacePiSessions.mockResolvedValue({ data: { items: [], nextCursor: null } })
    const view = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    expect(view.text()).toContain('HTTPS 门户')
    expect(view.find('[data-testid="pi-download-config"]').exists()).toBe(false)
    view.unmount()
  })

  it('never reclaims shared data on workspace deletion; requires a separate volume confirmation and operation', async () => {
    routeState.params = { workspaceId: WS_ID }
    const releaseId = '0198f3a4-0000-7000-8000-0000000000ab'
    sdk.getWorkspace.mockResolvedValueOnce({ data: { ...retainedWorkspace, status: 'ready' } })
      .mockResolvedValueOnce({ data: retainedWorkspace })
      .mockResolvedValue({ data: { ...retainedWorkspace, resources: [] } })
    sdk.getResource.mockResolvedValue({ data: volume })
    sdk.deleteWorkspace.mockResolvedValue({ data: accepted('delete') })
    sdk.deleteWorkspaceResource.mockResolvedValue({ data: { ...accepted('resource_action'), operationId: releaseId, statusUrl: `/api/v1/workspaces/operations/${releaseId}` } })
    sdk.getWorkspaceOperation.mockImplementation(async ({ path }) => ({
      data: { operationId: path.id, workspaceId: WS_ID, status: 'succeeded', results: [] },
    }))
    const view = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    expect(view.find('[data-testid="ws-release-open"]').exists()).toBe(false)
    await view.get('[data-testid="ws-delete-open"]').trigger('click')
    await flushPromises()
    const retained = document.body.querySelector('[data-testid="ws-delete-retained"]')
    expect(retained?.textContent).toContain('project-work')
    expect(retained?.textContent).toContain(volume.resourceId)
    expect(retained?.textContent).toContain('不会自动释放')
    expect(retained?.textContent).toContain('「项目共享卷」区点「释放共享卷…」')
    expect(retained?.textContent).toContain('不要到「资源」页直接删除该卷')
    await setInput('ws-delete-name', workspace.name)
    clickBody('ws-delete-confirm')
    await flushPromises()
    expect(view.get('[data-testid="ws-state"]').text()).toContain('已删除')
    expect(sdk.deleteWorkspaceResource).not.toHaveBeenCalled()
    expect(view.text()).toContain('请先备份并确认无其他工作区占用，再在本页「释放共享卷…」输入完整 ID 释放')
    const writeText = vi.fn().mockRejectedValue(new Error('denied'))
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    try {
      await view.get('[aria-label="复制共享卷 ID"]').trigger('click')
      await flushPromises()
      await flushPromises()
      expect(writeText).toHaveBeenCalledWith(volume.resourceId)
      const fallback = view.element.querySelector<HTMLTextAreaElement>('.copy-fallback__input')
      expect(fallback?.value).toBe(volume.resourceId)
    } finally {
      Reflect.deleteProperty(navigator, 'clipboard')
    }
    await view.get('[data-testid="ws-release-open"]').trigger('click')
    await flushPromises()
    expect(document.body.querySelector<HTMLInputElement>('[data-testid="ws-release-id"]')?.value).toBe('')
    expect(document.querySelector('[role="dialog"]')?.textContent).toMatch(/共享.*不可恢复.*备份/s)
    await setInput('ws-release-id', WS_ID)
    clickBody('ws-release-confirm')
    expect(sdk.deleteWorkspaceResource).not.toHaveBeenCalled()
    await setInput('ws-release-id', volume.resourceId)
    clickBody('ws-release-confirm')
    await flushPromises()
    expect(sdk.deleteWorkspaceResource).toHaveBeenCalledWith({ path: { id: WS_ID, resourceId: volume.resourceId }, headers: { 'Idempotency-Key': expect.any(String) } })
    expect(sdk.deleteWorkspaceResource.mock.calls[0][0].headers['Idempotency-Key']).not.toBe(sdk.deleteWorkspace.mock.calls[0][0].headers['Idempotency-Key'])
    expect(sdk.getWorkspaceOperation).toHaveBeenLastCalledWith({ path: { id: releaseId } })
    expect(view.text()).toContain('释放操作已完成')
    expect(view.text()).toContain('不再因保留而继续计费')
    expect(view.find('[data-testid="ws-release-open"]').exists()).toBe(false)
    view.unmount()
  })

  it('does not claim the volume was released when the completion belongs to another workspace', async () => {
    routeState.params = { workspaceId: WS_ID }
    sdk.getWorkspace.mockResolvedValue({ data: retainedWorkspace })
    sdk.getResource.mockResolvedValue({ data: volume })
    sdk.deleteWorkspaceResource.mockResolvedValue({ data: accepted('resource_action') })
    sdk.getWorkspaceOperation.mockResolvedValue({ data: { operationId: OP, workspaceId: volume.owner.ownerId, status: 'succeeded', results: [] } })
    const view = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="ws-release-open"]').trigger('click')
    await setInput('ws-release-id', volume.resourceId)
    clickBody('ws-release-confirm')
    await flushPromises()
    expect(view.get('[role="alert"]').text()).toContain('与当前工作区不匹配')
    expect(view.text()).not.toContain('释放操作已完成')
    view.unmount()
  })

  it('explains occupied project directories and refreshes state without retrying the release', async () => {
    routeState.params = { workspaceId: WS_ID }
    sdk.getWorkspace.mockResolvedValue({ data: retainedWorkspace })
    sdk.getResource.mockResolvedValueOnce({ data: { ...volume, status: 'failed' } })
      .mockResolvedValue({ data: { ...volume, status: 'deleting' } })
    sdk.deleteWorkspaceResource.mockResolvedValue({ error: problem(409, 'conflict', 'Attached workspaces remain') })
    const view = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="ws-release-open"]').trigger('click')
    await setInput('ws-release-id', volume.resourceId)
    clickBody('ws-release-confirm')
    await flushPromises()
    expect(view.get('[data-testid="ws-release-conflict"]').text()).toContain('仍被其他工作区占用')
    expect(view.get('[data-testid="ws-release-conflict"]').text()).toContain('尚未释放')
    expect(view.get('[data-testid="ws-release-conflict"]').text()).toContain('不要反复提交')
    await view.get('[data-testid="ws-refresh"]').trigger('click')
    await flushPromises()
    expect(view.find('[data-testid="ws-release-conflict"]').exists()).toBe(false)
    await flushPromises()
    expect(view.text()).toContain('删除中')
    expect(view.find('[data-testid="ws-release-open"]').exists()).toBe(false)
    expect(sdk.deleteWorkspaceResource).toHaveBeenCalledTimes(1)
    expect(sdk.getWorkspaceOperation).not.toHaveBeenCalled()
    view.unmount()
  })

  it.each([
    { role: 'viewer' }, { spec: { shared: true, private: true } }, { spec: { shared: false, private: false } },
    { kind: 'container' }, { projectId: OTHER_PROJECT }, { clusterId: 'other' }, { status: 'deleted' }, { status: 'unknown' },
  ])('does not offer release for an unauthorized or invalid resource: %o', async ({ role, ...change }) => {
    routeState.params = { workspaceId: WS_ID }
    projectState.role = role ?? 'editor'
    sdk.getWorkspace.mockResolvedValue({ data: retainedWorkspace })
    sdk.getResource.mockResolvedValue({ data: { ...volume, ...change } })
    const view = mount(WorkspaceDetailView, { attachTo: document.body })
    await flushPromises()
    expect(view.text()).toContain(volume.resourceId)
    expect(view.text()).toContain('共享卷尚未释放')
    expect(view.find('[data-testid="ws-release-open"]').exists()).toBe(false)
    expect(view.find('[data-testid="ws-release-refresh"]').exists()).toBe(role !== 'viewer')
    expect(view.find('[data-testid="ws-terminal-project-work"]').exists()).toBe(false)
    view.unmount()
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

describe('course template authority', () => {
  const taught = { id: 'taught', name: '本学期任课', archivedAt: null, viewerRole: 'teacher' }
  const attending = { id: 'attending', name: '旁听课程', archivedAt: null, viewerRole: 'student' }
  const assisting = { id: 'assisting', name: '助教课程', archivedAt: null, viewerRole: 'assistant' }
  const archived = { id: 'old', name: '归档课程', archivedAt: '2026-09-01', viewerRole: 'teacher' }
  const page = (items: unknown[], nextCursor: string | null = null) => ({ data: { items, nextCursor } })
  const courseTemplate = (courseId: string) => ({ ...templates[0], id: `template-${courseId}`, name: `模板-${courseId}`, visibility: 'course', ownerId: courseId })
  beforeEach(() => {
    mockCatalog()
    projectState.role = 'viewer'
    sdk.getMe.mockResolvedValue({ data: account })
    sdk.experimentListCourses.mockImplementation(async ({ query }) => query.cursor ? page([taught, archived]) : page([attending, assisting], 'second'))
    sdk.experimentGetCourse.mockResolvedValue({ data: taught })
    sdk.listTemplates.mockResolvedValue(page([taught, attending, assisting, archived].map(course => courseTemplate(course.id))))
  })

  it('lets a teacher without an OIDC role publish only to a currently taught course, including later pages', async () => {
    sdk.createTemplate.mockImplementation(async ({ body }) => ({ data: { ...body, id: TPL_A_V2 } }))
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(view.text()).toContain('模板-taught')
    expect(view.text()).toContain('模板-old')
    expect(view.text()).not.toMatch(/模板-attending|模板-assisting/)
    expect(view.findAll('[data-testid="tpl-new-version"]')).toHaveLength(1)
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    const selector = document.querySelector<HTMLSelectElement>('[data-testid="tpl-course"]')!
    expect([...selector.options].map(option => option.value)).toEqual(['', taught.id])
    await setInput('tpl-name', '任课专用')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.activeElement).toBe(selector)
    expect(selector.getAttribute('aria-invalid')).toBe('true')
    await setSelect('tpl-course', taught.id)
    expect(sdk.experimentGetCourse).not.toHaveBeenCalled()
    sdk.getMe.mockClear()
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.experimentListMembers).not.toHaveBeenCalled()
    expect(sdk.getMe).toHaveBeenCalledTimes(1)
    expect(sdk.experimentGetCourse).toHaveBeenCalledTimes(1)
    expect(sdk.experimentGetCourse).toHaveBeenCalledWith(expect.objectContaining({ path: { id: taught.id } }))
    expect(sdk.createTemplate.mock.calls[0][0].body).toMatchObject({ visibility: 'course', ownerId: taught.id })
    expect(JSON.parse(view.get('[data-testid="tpl-published"] a').attributes('data-to'))).toEqual({
      path: '/experiments/experiments', query: { courseId: taught.id },
    })
    view.unmount()
  })

  it.each(['student', 'assistant', null, undefined])('hides all course publishing actions when viewerRole is %s even for a global teacher', async viewerRole => {
    sdk.experimentListCourses.mockResolvedValue(page([{ ...taught, viewerRole }]))
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(view.find('[data-testid="tpl-new"]').exists()).toBe(false)
    expect(view.find('[data-testid="tpl-new-version"]').exists()).toBe(false)
    expect(view.text()).not.toContain('模板-taught')
    view.unmount()
  })

  it('allows the platform administrator only active course choices without a roster', async () => {
    sdk.getMe.mockResolvedValue({ data: { ...account, roles: ['platform_admin'] } })
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setSelect('tpl-scope', 'course')
    const menu = document.querySelector<HTMLSelectElement>('[data-testid="tpl-course"]')!
    expect([...menu.options].map(option => option.value)).toEqual(['', attending.id, assisting.id, taught.id])
    expect(sdk.experimentListMembers).not.toHaveBeenCalled()
    view.unmount()
  })

  it('rechecks the existing family before writing and closes the editor on revocation', async () => {
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new-version"]').trigger('click')
    await flushPromises()
    const textarea = document.querySelector<HTMLTextAreaElement>('[data-testid="tpl-editor-json"]')!
    await setInput('tpl-editor-json', JSON.stringify({ ...JSON.parse(textarea.value), version: 'v3' }))
    sdk.experimentGetCourse.mockResolvedValue({ data: { ...taught, viewerRole: null } })
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplateVersion).not.toHaveBeenCalled()
    expect(document.querySelector('[data-testid="tpl-editor-submit"]')).toBeNull()
    expect(view.text()).toContain('任课权限已变化')
    expect(view.find('[data-testid="tpl-new-version"]').exists()).toBe(false)
    view.unmount()
  })

  it('removes a course archived after selection without writing or silently changing to a project', async () => {
    projectState.role = 'editor'
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setSelect('tpl-scope', 'course')
    await setSelect('tpl-course', taught.id)
    await setInput('tpl-name', '本学期')
    sdk.experimentGetCourse.mockResolvedValue({ data: { ...taught, archivedAt: '2026-12-14' } })
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('课程已归档')
    const scope = document.querySelector<HTMLSelectElement>('[data-testid="tpl-scope"]')!
    expect(scope.value).toBe('course')
    expect(scope.selectedOptions[0].disabled).toBe(true)
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplate).not.toHaveBeenCalled()
    view.unmount()
  })

  it('keeps the course scope through a failed detail read and requires reselection before retrying a write', async () => {
    projectState.role = 'editor'
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setSelect('tpl-scope', 'course')
    await setSelect('tpl-course', taught.id)
    await setInput('tpl-name', '课件')
    sdk.experimentGetCourse.mockResolvedValueOnce({ error: problem(503, 'unavailable', '暂时无法确认课程') })
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain('暂时无法确认课程')
    lastDialogButton('重试')?.click()
    await flushPromises()
    const scope = document.querySelector<HTMLSelectElement>('[data-testid="tpl-scope"]')!
    expect(scope.value).toBe('course')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplate).not.toHaveBeenCalled()
    expect(document.activeElement?.getAttribute('data-testid')).toBe('tpl-course')
    await setSelect('tpl-course', taught.id)
    sdk.createTemplate.mockImplementation(async ({ body }) => ({ data: { ...body, id: TPL_A_V2 } }))
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplate).toHaveBeenCalledTimes(1)
    expect(sdk.createTemplate.mock.calls[0][0].body).toMatchObject({ ownerId: taught.id, visibility: 'course' })
    expect(sdk.experimentListMembers).not.toHaveBeenCalled()
    view.unmount()
  })

  it('recovers from a failed catalog or later page without stale grants', async () => {
    sdk.experimentListCourses.mockResolvedValueOnce({ error: problem(503, 'unavailable', '课程目录不可用') })
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(view.text()).toContain('未核实的课程不可编辑')
    expect(view.find('[data-testid="tpl-new"]').exists()).toBe(false)
    await view.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(view.find('[data-testid="tpl-new"]').exists()).toBe(true)
    sdk.experimentListCourses.mockResolvedValueOnce(page([taught], 'second'))
      .mockResolvedValueOnce({ error: problem(403, 'forbidden', '课程权限不可用') })
    await view.get('[data-testid="tpl-refresh"]').trigger('click')
    await flushPromises()
    expect(view.text()).toContain('课程权限不可用')
    expect(view.find('[data-testid="tpl-new"]').exists()).toBe(false)
    view.unmount()
  })

  it('loads the next account’s own courses after a switch and discards the original open draft', async () => {
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new-version"]').trigger('click')
    await flushPromises()
    sdk.getMe.mockResolvedValue({ data: { ...account, subject: 'next-teacher' } })
    sdk.experimentListCourses.mockResolvedValue(page([{ ...taught, viewerRole: 'student' }, { ...attending, viewerRole: 'teacher' }]))
    advanceSessionEpoch()
    await flushPromises()
    expect(document.querySelector('[data-testid="tpl-editor-submit"]')).toBeNull()
    expect(view.text()).not.toContain('模板-taught')
    expect(view.text()).toContain('模板-attending')
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    const selector = document.querySelector<HTMLSelectElement>('[data-testid="tpl-course"]')!
    expect([...selector.options].map(option => option.value)).toEqual(['', attending.id])
    view.unmount()
  })

  it('honors a server-side permission change during publication without replaying a write', async () => {
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    sdk.createTemplate.mockResolvedValue({ error: problem(403, 'forbidden', 'Not authorized to publish') })
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setSelect('tpl-course', taught.id)
    await setInput('tpl-name', '课程实验')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(view.text()).toContain('任课权限已变化')
    expect(view.find('[data-testid="tpl-new"]').exists()).toBe(false)
    await view.get('.diagnostic-retry').trigger('click')
    await flushPromises()
    expect(sdk.createTemplate).toHaveBeenCalledTimes(1)
    view.unmount()
  })

  it('rechecks permissions on return, including archiving, without requiring a page reload', async () => {
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(view.find('[data-testid="tpl-new-version"]').exists()).toBe(true)
    sdk.experimentListCourses.mockResolvedValue(page([{ ...taught, archivedAt: '2026-12-14' }]))
    document.dispatchEvent(new Event('visibilitychange'))
    await flushPromises()
    expect(view.text()).toContain('模板-taught')
    expect(view.find('[data-testid="tpl-new-version"]').exists()).toBe(false)
    expect(view.find('[data-testid="tpl-new"]').exists()).toBe(false)
    view.unmount()
  })

  it('discards late course reads and templates after account replacement', async () => {
    const stale = Promise.withResolvers<{ data: { items: unknown[]; nextCursor: string | null } }>()
    sdk.experimentListCourses.mockReturnValueOnce(stale.promise)
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(view.text()).toContain('正在核实')
    sdk.getMe.mockResolvedValue({ data: { ...account, subject: 'new-user', roles: [] } })
    sdk.experimentListCourses.mockResolvedValue(page([{ ...taught, viewerRole: 'student' }]))
    sdk.listTemplates.mockResolvedValue(page([]))
    advanceSessionEpoch()
    await flushPromises()
    stale.resolve(page([taught]))
    await flushPromises()
    expect(view.text()).toContain('登录账号已变化')
    expect(view.text()).not.toContain('模板-taught')
    expect(view.find('[data-testid="tpl-new"]').exists()).toBe(false)
    view.unmount()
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

  it('rejects managed mount collisions and impossible guest or storage combinations before publication', () => {
    const resource = templates[0].resources[0]
    const check = (item: unknown, backing: 'network' | 'local' = 'local') => validateTemplateInput(JSON.stringify({
      name: 'study', version: 'v1', resources: [item], sharedDirectory: { backing, sizeGiB: 5 },
    }))
    expect(check({ ...resource, spec: { volumes: [{ mountPath: '/workspace' }] } })).toMatchObject({ ok: false, error: expect.stringContaining('/workspace') })
    expect(check(resource, 'network')).toMatchObject({ ok: false, error: expect.stringContaining('local') })
    expect(check({ ...resource, kind: 'vm' })).toMatchObject({ ok: false, error: expect.stringContaining('virtiofs') })
    expect(check({ ...resource, kind: 'vm', guestSupportsVirtiofs: true }, 'network').ok).toBe(true)
  })

  it('checks desktop base and total memory exactly, including the last byte below the signed limit', () => {
    const validate = (memory: string, extra = {}) => validateTemplateInput(JSON.stringify({
      name: '桌面', version: 'v1', resources: [{
        ...desktopTemplate.resources[0], spec: { profile: { ...desktopProfile, memory }, desktop: true, ...extra },
      }],
    }))
    expect(validate('256Mi').ok).toBe(true)
    expect(validate('262144Ki').ok).toBe(true)
    expect(validate('9223372035781033983').ok).toBe(true)
    for (const invalid of ['255Mi', '1.5Gi', '9223372035781033984', '8388608Ti']) {
      expect(validate(invalid)).toMatchObject({ ok: false, error: expect.stringContaining('profile/memory') })
    }
    expect(validate('1Gi', { desktop: 'true' })).toMatchObject({ ok: false, error: expect.stringContaining('/desktop') })
    expect(validate('2048Mi', { desktopBaseMemory: '1Gi' })).toMatchObject({ ok: false, error: expect.stringContaining('运行时') })
    expect(validate('1Gi', { desktop: false }).ok).toBe(true)
  })

  it('prefills family JSON without row metadata', () => {
    const parsed = JSON.parse(templateInputJson(templates[1]))
    expect(parsed).toEqual({ name: templates[1].name, version: 'v2', resources: templates[1].resources, sharedDirectory: templates[1].sharedDirectory, parameters: {} })
    expect(parsed.name).toBe('PyTorch GPU')
    expect(parsed.version).toBe('v2')
  })
})

describe('template maintenance', () => {
  beforeEach(mockCatalog)

  it('hides publishing from project viewers and says who may publish', async () => {
    projectState.role = 'viewer'
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="tpl-new"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="tpl-readonly"]').text()).toContain('平台管理员')
    expect(wrapper.find('[data-testid="tpl-new-version"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('offers opt-in desktop on confirmed images only, never carries it into a plain image or another member', async () => {
    sdk.createTemplate.mockImplementation(async ({ body }) => ({ data: { ...body, id: TPL_A_V2 } }))
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setInput('tpl-name', '图形开发')
    const desktop = (i: number) => document.querySelector<HTMLInputElement>(`[data-testid="tpl-desktop-${i}"]`)
    expect(desktop(0)).toBeNull()
    await setSelect('tpl-image-0', DESKTOP_ID)
    expect(desktop(0)?.checked).toBe(false)
    clickBody('tpl-desktop-0')
    await flushPromises()
    expect(document.body.textContent).toContain('基础内存 1Gi · 总内存 2048Mi')
    clickBody('tpl-add')
    await flushPromises()
    expect(desktop(1)?.checked).toBe(false)
    clickBody('tpl-desktop-1')
    await setSelect('tpl-image-1', RES_CONTAINER)
    expect(desktop(1)).toBeNull()
    clickBody('tpl-advanced')
    await flushPromises()
    const serialized = document.querySelector<HTMLTextAreaElement>('[data-testid="tpl-editor-json"]')!.value
    const draft = JSON.parse(serialized)
    expect(draft.resources[0].spec).toEqual({ profile: desktopProfile, desktop: true })
    expect(draft.resources[1].spec).toEqual({ profile: baseProfile, desktop: false })
    await setInput('tpl-editor-json', JSON.stringify({ ...draft, version: 'v2' }))
    clickBody('tpl-basic')
    await flushPromises()
    expect(desktop(0)?.checked).toBe(true)
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplate.mock.calls[0][0].body.resources).toEqual(draft.resources)
    view.unmount()
  })

  it('preserves desktop settings for a new version but requires explicit removal if image support was lost', async () => {
    sdk.listTemplates.mockResolvedValue({ data: { items: [desktopTemplate], nextCursor: null } })
    sdk.listImages.mockResolvedValue({ data: { items: [
      { imageId: DESKTOP_ID, name: 'ubuntu-24.04-desktop', kind: 'container', status: 'ready', capabilities: { desktop: false } },
    ] } })
    sdk.createTemplateVersion.mockResolvedValue({ data: { ...desktopTemplate, version: 'v3' } })
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new-version"]').trigger('click')
    await flushPromises()
    await setInput('tpl-version-input', 'v3')
    expect(document.querySelector('[data-testid="tpl-desktop-0"]')).toBeNull()
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.activeElement?.getAttribute('data-testid')).toBe('tpl-image-0')
    expect(sdk.createTemplateVersion).not.toHaveBeenCalled()
    clickBody('tpl-advanced')
    await flushPromises()
    const text = document.querySelector<HTMLTextAreaElement>('[data-testid="tpl-editor-json"]')!.value
    expect(JSON.parse(text).resources).toEqual(desktopTemplate.resources)
    clickBody('tpl-basic')
    await flushPromises()
    lastDialogButton('关闭桌面')?.click()
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplateVersion.mock.calls[0][0].body.resources[0].spec).toEqual({ desktop: false, profile: desktopProfile })
    view.unmount()
  })

  it('blocks an over-limit desktop in the form and allows the same base profile when desktop is off', async () => {
    sdk.listSandboxProfiles.mockResolvedValue({ data: { items: [{ ...baseProfile, memory: '8589934591Gi', enabled: true }], nextCursor: null } })
    sdk.createTemplate.mockImplementation(async ({ body }) => ({ data: { ...body, id: TPL_A_V2 } }))
    const view = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await view.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setInput('tpl-name', '大内存容器')
    await setSelect('tpl-image-0', DESKTOP_ID)
    clickBody('tpl-desktop-0')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.activeElement?.getAttribute('data-testid')).toBe('tpl-profile-0')
    expect(document.body.textContent).toContain('总量不得超过')
    expect(sdk.createTemplate).not.toHaveBeenCalled()
    clickBody('tpl-desktop-0')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplate.mock.calls[0][0].body.resources[0].spec).toMatchObject({ desktop: false, profile: { memory: '8589934591Gi' } })
    view.unmount()
  })

  it('publishes multiple containers from catalog fields, retaining dependency links when renamed', async () => {
    sdk.createTemplate.mockImplementation(async ({ body }) => ({ data: { ...body, id: TPL_A_V2 } }))
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    expect(document.body.querySelector('[data-testid="tpl-scope"]')?.textContent).not.toContain('平台')
    expect(document.body.querySelector('[data-testid="tpl-project"]')?.textContent).not.toContain('只读项目')
    expect(document.body.querySelector('[data-testid="tpl-image-0"]')?.textContent).not.toMatch(/停用镜像|其他项目镜像/)
    expect(document.body.querySelector('[data-testid="tpl-profile-0"]')?.textContent).not.toContain('disabled')
    expect(sdk.listImages).toHaveBeenCalledWith({ query: { projectId: PROJECT, kind: 'container' } })
    await setInput('tpl-name', '分析环境')
    await setInput('tpl-size', '9')
    clickBody('tpl-add')
    await flushPromises()
    await setSelect('tpl-image-1', RES_VM)
    clickBody('tpl-dep-1-0')
    await setInput('tpl-member-0', 'primary')
    await setInput('tpl-member-1', 'primary')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('重复')
    expect(document.activeElement?.getAttribute('data-testid')).toBe('tpl-member-1')
    await setInput('tpl-member-1', 'analysis')
    clickBody('tpl-dep-0-1')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('循环')
    expect(sdk.createTemplate).not.toHaveBeenCalled()
    clickBody('tpl-dep-0-1')
    clickBody('tpl-advanced')
    await flushPromises()
    clickBody('tpl-basic')
    await flushPromises()
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplate.mock.calls[0][0].body).toEqual({
      name: '分析环境', version: 'v1', visibility: 'project', ownerId: PROJECT, sharedDirectory: { sizeGiB: 9, backing: 'local' },
      resources: [
        { name: 'primary', kind: 'container', spec: { profile: baseProfile }, deletePolicy: 'delete' },
        { name: 'analysis', kind: 'container', spec: { profile: { ...baseProfile, imageId: RES_VM } }, deletePolicy: 'delete', dependsOn: ['primary'] },
      ],
    })
    const target = JSON.parse(wrapper.get('[data-testid="tpl-create-workspace"]').attributes('data-to'))
    expect(target).toEqual({ path: '/workspaces', query: { projectId: PROJECT, templateVersionId: TPL_A_V2 } })
    wrapper.unmount()
  })

  it('does not expose project publishing to a teacher with only read access and no active course', async () => {
    projectState.role = 'viewer'
    sdk.getMe.mockResolvedValue({ data: account })
    sdk.experimentListCourses.mockResolvedValue({ data: { items: [{ id: OP, name: '往期课程', viewerRole: 'teacher', archivedAt: '2026-12-01' }], nextCursor: null } })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    expect(wrapper.find('[data-testid="tpl-new"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="tpl-new-version"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('retains a private image selection when changing scope but refuses to publish it as a platform default', async () => {
    sdk.getMe.mockResolvedValue({ data: { ...account, roles: ['platform_admin'] } })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setInput('tpl-name', '分析')
    await setSelect('tpl-image-0', RES_VM)
    await setSelect('tpl-scope', 'platform')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('所选镜像不可用')
    expect(sdk.createTemplate).not.toHaveBeenCalled()
    await setSelect('tpl-scope', 'project')
    expect(document.body.querySelector<HTMLSelectElement>('[data-testid="tpl-image-0"]')?.value).toBe(RES_VM)
    wrapper.unmount()
  })

  it('keeps incomplete drafts across mode changes, catalog errors and rejected submissions', async () => {
    sdk.listImages.mockResolvedValueOnce({ error: problem(503, 'unavailable', '目录暂不可用') })
    sdk.createTemplate.mockRejectedValueOnce(new Error('offline'))
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    await setInput('tpl-member-0', 'retained')
    expect(document.body.textContent).toContain('目录暂不可用')
    lastDialogButton('重试')?.click()
    await flushPromises()
    clickBody('tpl-advanced')
    await flushPromises()
    clickBody('tpl-basic')
    await flushPromises()
    await setInput('tpl-name', '本地草稿')
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(document.body.textContent).toContain('内容已保留')
    expect(document.body.querySelector<HTMLInputElement>('[data-testid="tpl-member-0"]')?.value).toBe('retained')
    clickBody('tpl-advanced')
    await flushPromises()
    const json = document.body.querySelector<HTMLTextAreaElement>('[data-testid="tpl-editor-json"]')!
    const content = JSON.parse(json.value)
    content.resources[0].spec.env = { CUSTOM: 'original' }
    const raw = JSON.stringify(content)
    await setInput('tpl-editor-json', raw)
    clickBody('tpl-basic')
    await flushPromises()
    expect(json.value).toBe(raw)
    expect(document.body.textContent).toContain('无损')
    wrapper.unmount()
  })

  it('publishes a new template after client-side validation', async () => {
    sdk.getMe.mockResolvedValue({ data: { ...account, roles: ['platform_admin'] } })
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    sdk.createTemplate.mockResolvedValue({ data: templates[0], error: undefined })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()

    clickBody('tpl-advanced')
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
      body: { name: '新模板', version: 'v1', resources: [], visibility: 'project', ownerId: PROJECT },
    })
    wrapper.unmount()
  })

  it('prefills a new version from the family latest and posts it to the family', async () => {
    sdk.getMe.mockResolvedValue({ data: { ...account, roles: ['platform_admin'] } })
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
    expect(sdk.createTemplateVersion).not.toHaveBeenCalled()
    await setInput('tpl-editor-json', JSON.stringify({ ...prefill, version: 'v3' }))
    clickBody('tpl-editor-submit')
    await flushPromises()
    expect(sdk.createTemplateVersion).toHaveBeenCalledWith({
      path: { id: TPL_A_V2 },
      headers: { 'Idempotency-Key': expect.any(String) },
      body: { ...prefill, version: 'v3', visibility: 'project', ownerId: PROJECT },
    })
    wrapper.unmount()
  })

  it('surfaces a server rejection in the editor', async () => {
    sdk.getMe.mockResolvedValue({ data: { ...account, roles: ['platform_admin'] } })
    sdk.listTemplates.mockResolvedValue({ data: { items: templates, nextCursor: null }, error: undefined })
    sdk.createTemplate.mockResolvedValue({ data: undefined, error: problem(422, 'invalid_argument', 'template name is empty') })
    const wrapper = mount(TemplateListView, { attachTo: document.body })
    await flushPromises()
    await wrapper.get('[data-testid="tpl-new"]').trigger('click')
    await flushPromises()
    clickBody('tpl-advanced')
    await flushPromises()
    await setInput('tpl-editor-json', JSON.stringify({ name: '模板', version: 'v1', resources: [] }))
    clickBody('tpl-editor-submit')
    await flushPromises()
    const banner = [...document.body.querySelectorAll('[role="alert"]')].at(-1)
    expect(banner?.textContent).toContain('template name is empty')
    wrapper.unmount()
  })
})
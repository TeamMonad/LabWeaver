import type { DeployedFeatures } from '@/config/runtime'
export type ScenarioId = 'sandbox' | 'resources' | 'workspace' | 'experiment' | 'supervisor' | 'account'
export type NavigationItemId =
  | 'sandbox-sessions'
  | 'resources-vms'
  | 'resources-tasks'
  | 'resources-networks'
  | 'resources-requests'
  | 'resources-images'
  | 'workspace-list'
  | 'workspace-templates'
  | 'experiment-courses'
  | 'experiment-experiments'
  | 'experiment-evaluations'
  | 'supervisor-sandboxes'
  | 'supervisor-sandbox-profiles'
  | 'supervisor-projects'
  | 'supervisor-clients'
  | 'supervisor-nodes'
  | 'supervisor-images'
  | 'supervisor-network'
  | 'supervisor-usage'
  | 'supervisor-vms'
  | 'supervisor-queues'
  | 'supervisor-accounts'
  | 'supervisor-organizations'
  | 'supervisor-policies'
  | 'supervisor-announcements'
  | 'supervisor-audit'
  | 'supervisor-feedback'
  | 'supervisor-site-settings'
  | 'supervisor-approvals'
  | 'supervisor-pools'
  | 'supervisor-billing'
  | 'supervisor-reservations'
  | 'account-profile'
  | 'account-projects'
  | 'account-ssh-keys'
  | 'account-devices'
  | 'account-tokens'
  | 'account-notifications'
  | 'account-downloads'
export interface NavigationItem {
  id: NavigationItemId
  label: string
  description: string
  path: string
  icon: string
  keywords: string[]
  projectScoped?: boolean
}
export interface NavigationScenario {
  id: ScenarioId
  label: string
  basePath: string
  deployedIn: readonly DeployedFeatures[]
  requiresPlatformAdmin: boolean
  items: readonly NavigationItem[]
}
export interface AuthorizedNavigationItem extends NavigationItem {
  scenarioId: ScenarioId
  scenarioLabel: string
}
export interface NavigationReader {
  features: DeployedFeatures | null
  platformAdmin: boolean
}
export const PLATFORM_ADMIN_ROLE = 'platform_admin'
export const NAVIGATION_SCENARIOS: readonly NavigationScenario[] = [
  {
    id: 'sandbox',
    label: 'Sandbox',
    basePath: '/sandboxes',
    deployedIn: ['sandbox', 'full'],
    requiresPlatformAdmin: false,
    items: [
      { id: 'sandbox-sessions', label: 'Sandbox 会话', description: '创建会话、上传文件、运行命令和发布产物', path: '/sandboxes', icon: 'terminal', keywords: ['sandbox', '沙箱', '会话', '执行'], projectScoped: true },
    ],
  },
  {
    id: 'resources',
    label: '资源',
    basePath: '/resources',
    deployedIn: ['sandbox', 'full'],
    requiresPlatformAdmin: false,
    items: [
      { id: 'resources-vms', label: '虚拟机', description: '创建和管理项目 VM，打开 VNC、串口控制台，用 lw vm ssh 登录', path: '/resources/vms', icon: 'computer', keywords: ['vm', '虚拟机', 'vnc', '串口', 'ssh', 'kubevirt'], projectScoped: true },
      { id: 'resources-tasks', label: '任务', description: '提交排队运行的批任务和镜像构建，查看排队原因、日志和产物', path: '/resources/tasks', icon: 'play_circle', keywords: ['task', '任务', '队列', 'kueue', 'batch', 'build', '构建', '日志'], projectScoped: true },
      { id: 'resources-networks', label: '网络', description: '创建附属子网，在拓扑图中用点对点链路连接容器和 VM', path: '/resources/networks', icon: 'hub', keywords: ['network', '网络', '子网', '拓扑', '链路', 'link', 'subnet'], projectScoped: true },
      { id: 'resources-requests', label: '资源申请', description: '申请临时配额、Credits 和课堂预留，查看并取消自己的申请', path: '/resources/requests', icon: 'assignment', keywords: ['request', '申请', '配额', 'quota', 'credits', '预留', 'reservation'] },
      { id: 'resources-images', label: '项目镜像', description: '上传、查看和管理本项目的镜像，平台镜像只读', path: '/resources/images', icon: 'layers', keywords: ['image', '镜像', '上传', '项目镜像', 'container', 'vm_disk'], projectScoped: true },
    ],
  },
  {
    id: 'workspace',
    label: 'Workspace',
    basePath: '/workspaces',
    deployedIn: ['full'],
    requiresPlatformAdmin: false,
    items: [
      { id: 'workspace-list', label: '工作区', description: '从模板创建多机开发工作区，管理成员机器、升级模板并删除', path: '/workspaces', icon: 'apps', keywords: ['workspace', '工作区', '开发环境', '共享目录', '升级'], projectScoped: true },
      { id: 'workspace-templates', label: '模板', description: '查看平台、项目和课程模板及版本，维护自己的私有模板', path: '/workspaces/templates', icon: 'layers', keywords: ['template', '模板', '版本', '可见性', '私有'] },
    ],
  },
  {
    id: 'experiment',
    label: '实验',
    basePath: '/experiments',
    deployedIn: ['full'],
    requiresPlatformAdmin: false,
    items: [
      { id: 'experiment-courses', label: '课程', description: '我加入或任教的课程：成员、小组、分班、邀请码、名单导入与课程实验', path: '/experiments/courses', icon: 'assignment', keywords: ['course', '课程', '教学', '成员', '小组', '分班', '邀请', '名单'] },
      { id: 'experiment-experiments', label: '实验', description: '实验的发布、作业、延期与成绩册；学生在此提交并查看评测', path: '/experiments/experiments', icon: 'play_circle', keywords: ['experiment', '实验', '发布', '作业', '延期', '成绩', '提交', '评测'] },
      { id: 'experiment-evaluations', label: '评测', description: '全平台评测记录：查看判定与证据、触发重评、取消排队中的评测', path: '/experiments/evaluations', icon: 'monitoring', keywords: ['evaluation', '评测', '判定', '证据', '重评', '取消', 'verdict'] },
    ],
  },
  {
    id: 'supervisor',
    label: 'Supervisor',
    basePath: '/supervisor',
    deployedIn: ['sandbox', 'full'],
    requiresPlatformAdmin: true,
    items: [
      { id: 'supervisor-sandboxes', label: 'Sandbox 管理', description: '按用户、项目和状态查看全部会话，删除并跟踪清理', path: '/supervisor/sandboxes', icon: 'dns', keywords: ['sandbox', '管理', '清理', '用量'] },
      { id: 'supervisor-sandbox-profiles', label: '运行规格', description: '配置镜像、资源、sudo/Docker/GPU 能力、节点分组、出网策略、时限与并发', path: '/supervisor/sandbox-profiles', icon: 'tune', keywords: ['profile', '规格', '运行规格', 'docker', 'gpu', 'TTL', '并发'] },
      { id: 'supervisor-projects', label: '项目与成员', description: '创建项目，管理 owner、editor、viewer 成员', path: '/supervisor/projects', icon: 'folder_shared', keywords: ['project', '项目', '成员', 'member'] },
      { id: 'supervisor-clients', label: '应用接入', description: '创建、轮换、停用外部调用方', path: '/supervisor/clients', icon: 'key', keywords: ['client', 'consumer', '接入', '密钥'] },
      { id: 'supervisor-nodes', label: '节点与 GPU', description: '查看节点容量，调整节点分组和 GPU 共享模式', path: '/supervisor/nodes', icon: 'memory', keywords: ['node', 'gpu', '节点', '分组', '时间片', '显卡'] },
      { id: 'supervisor-images', label: '镜像', description: '登记 Harbor 镜像、上传归档、导入 lxc-images 容器镜像与 VM 磁盘', path: '/supervisor/images', icon: 'layers', keywords: ['image', '镜像', 'harbor', 'lxc', 'qcow2', '磁盘'] },
      { id: 'supervisor-network', label: '网络', description: '维护命名出网策略', path: '/supervisor/network', icon: 'lan', keywords: ['egress', 'network', '出网', '策略', 'allowlist', '网络'] },
      { id: 'supervisor-usage', label: '用量', description: '按应用、项目、用户或规格统计 Sandbox 用量并导出 CSV', path: '/supervisor/usage', icon: 'monitoring', keywords: ['usage', '用量', 'csv', '统计', '报表'] },
      { id: 'supervisor-vms', label: '虚拟机', description: '全平台 VM：状态、节点、GPU、项目；停止、删除、打开控制台', path: '/supervisor/vms', icon: 'computer', keywords: ['vm', '虚拟机', 'kubevirt', '控制台'] },
      { id: 'supervisor-queues', label: '队列', description: '按节点分组设置任务队列配额，查看排队原因并取消任务', path: '/supervisor/queues', icon: 'pending_actions', keywords: ['queue', '队列', 'kueue', '配额', '任务', 'task'] },
      { id: 'supervisor-accounts', label: '账号', description: '新建、CSV 导入、重置密码、停用和启用平台账号', path: '/supervisor/accounts', icon: 'manage_accounts', keywords: ['account', '账号', '用户', 'csv', '导入', '停用', '密码'] },
      { id: 'supervisor-organizations', label: '组织', description: '维护学院与课题组、组织成员、组织管理员和自动加入规则', path: '/supervisor/organizations', icon: 'account_tree', keywords: ['organization', '组织', '学院', '课题组', '管理员'] },
      { id: 'supervisor-policies', label: '使用规范', description: '发布使用规范和个人信息说明的新版本', path: '/supervisor/policies', icon: 'gavel', keywords: ['policy', '使用规范', '隐私', '个人信息', '同意'] },
      { id: 'supervisor-announcements', label: '公告', description: '发布和撤回全站公告与维护通知', path: '/supervisor/announcements', icon: 'campaign', keywords: ['announcement', '公告', '维护', '通知'] },
      { id: 'supervisor-audit', label: '审计', description: '查询登录、管理操作、资源变更和连接事件', path: '/supervisor/audit', icon: 'policy', keywords: ['audit', '审计', '日志', '登录'] },
      { id: 'supervisor-feedback', label: '反馈与举报', description: '处理用户提交的反馈、举报和个人信息问题', path: '/supervisor/feedback', icon: 'feedback', keywords: ['feedback', '反馈', '举报'] },
      { id: 'supervisor-site-settings', label: '站点设置', description: '站点名称、Logo、页脚联系方式和教师角色规则', path: '/supervisor/site-settings', icon: 'settings', keywords: ['site', '站点', 'logo', '联系方式', '教师'] },
      { id: 'supervisor-approvals', label: '资源审批', description: '审批配额、Credits 和预留申请，批准时写明决定说明', path: '/supervisor/approvals', icon: 'fact_check', keywords: ['approval', '审批', '申请', 'approve', 'reject', '配额', 'credits'] },
      { id: 'supervisor-pools', label: '资源池', description: '查看平台、组织与课程资源池的上限，调整上限并查看组织 Credits 账户', path: '/supervisor/pools', icon: 'database', keywords: ['pool', '资源池', '配额', '上限', '组织', 'credits'] },
      { id: 'supervisor-billing', label: '计费', description: '发布费率，发放、转移、冲正和批量发放 Credits，开启或关闭计费', path: '/supervisor/billing', icon: 'wallet', keywords: ['billing', '计费', '费率', 'rate', 'credits', '发放', '转移', '冲正', '批量'] },
      { id: 'supervisor-reservations', label: '课堂预留', description: '按课程、星期和时间段登记课堂预留，查看预留时段与数量', path: '/supervisor/reservations', icon: 'calendar_clock', keywords: ['reservation', '预留', '课堂', '课程', '时段', 'weekday'] },
    ],
  },
  {
    id: 'account',
    label: '个人设置',
    basePath: '/account',
    deployedIn: ['sandbox', 'full'],
    requiresPlatformAdmin: false,
    items: [
      { id: 'account-profile', label: '个人资料', description: '账号、平台角色、所属组织和已同意的使用规范版本', path: '/account/profile', icon: 'badge', keywords: ['profile', '个人', '账号', '组织', '角色'] },
      { id: 'account-projects', label: '我的项目', description: '创建项目，管理成员，查看项目审计', path: '/account/projects', icon: 'folder', keywords: ['project', '项目', '成员', '组织', '审计'] },
      { id: 'account-ssh-keys', label: 'SSH 公钥', description: '登记和删除自己的 SSH 公钥', path: '/account/ssh-keys', icon: 'vpn_key', keywords: ['ssh', '公钥', 'key', '密钥'] },
      { id: 'account-devices', label: '实验网络', description: '接入实验网络：查看已登记设备，按系统安装客户端并登录，删除不再使用的设备', path: '/account/devices', icon: 'lan', keywords: ['device', '设备', 'vpn', 'tailnet', '实验网络', 'headscales', '接入'], projectScoped: false },
      { id: 'account-tokens', label: '访问令牌', description: '为脚本和命令行创建、撤销个人访问令牌', path: '/account/tokens', icon: 'token', keywords: ['token', 'pat', '令牌', 'api'] },
      { id: 'account-notifications', label: '通知', description: '查看通知和当前公告，标为已读', path: '/account/notifications', icon: 'notifications', keywords: ['notification', '通知', '公告', '消息'] },
      { id: 'account-downloads', label: 'CLI 下载', description: '下载 lw 命令行工具的 npm 包并核对 SHA-256', path: '/downloads', icon: 'download', keywords: ['cli', 'download', '下载', 'lw', 'npm', 'tarball'] },
    ],
  },
]
export function scenarioDeployed(scenario: NavigationScenario, features: DeployedFeatures | null): boolean {
  return features !== null && scenario.deployedIn.includes(features)
}
export function deployedScenarios(features: DeployedFeatures | null): NavigationScenario[] {
  return NAVIGATION_SCENARIOS.filter((scenario) => scenarioDeployed(scenario, features))
}
export function scenarioById(id: ScenarioId): NavigationScenario {
  const scenario = NAVIGATION_SCENARIOS.find((candidate) => candidate.id === id)
  if (!scenario) throw new Error(`unknown scenario ${id}`)
  return scenario
}
export function navigationScenariosFor(reader: NavigationReader): NavigationScenario[] {
  return deployedScenarios(reader.features)
    .filter((scenario) => !scenario.requiresPlatformAdmin || reader.platformAdmin)
    .filter((scenario) => scenario.items.length > 0)
}
export function navigationItemsFor(reader: NavigationReader): AuthorizedNavigationItem[] {
  return navigationScenariosFor(reader).flatMap((scenario) => scenario.items.map((item) => ({
    ...item,
    scenarioId: scenario.id,
    scenarioLabel: scenario.label,
  })))
}
export function navigationItemForPath(path: string): AuthorizedNavigationItem | null {
  // Longest match wins: '/workspaces/templates' must resolve to the template item
  // even though the workspace list item's path is a prefix of it.
  let best: AuthorizedNavigationItem | null = null
  for (const scenario of NAVIGATION_SCENARIOS) {
    for (const item of scenario.items) {
      if (path !== item.path && !path.startsWith(`${item.path}/`)) continue
      if (best && best.path.length >= item.path.length) continue
      best = { ...item, scenarioId: scenario.id, scenarioLabel: scenario.label }
    }
  }
  return best
}
export function projectScopedBasePath(path: string): string | null {
  const item = navigationItemForPath(path)
  return item?.projectScoped ? item.path : null
}
export function rolesFromProfile(profile: unknown): string[] {
  if (!profile || typeof profile !== 'object') return []
  const claim = (profile as Record<string, unknown>).roles
  const values = Array.isArray(claim) ? claim : typeof claim === 'string' ? claim.split(',') : []
  return [...new Set(values.filter((value): value is string => typeof value === 'string').map((value) => value.trim()).filter(Boolean))]
}
export function isPlatformAdmin(profile: unknown): boolean {
  return rolesFromProfile(profile).includes(PLATFORM_ADMIN_ROLE)
}
export function actorIdFromProfile(profile: unknown): string | null {
  if (!profile || typeof profile !== 'object') return null
  const claims = profile as Record<string, unknown>
  for (const key of ['actor_id', 'actorId', 'sub']) {
    const value = claims[key]
    if (typeof value === 'string' && value.trim()) return value.trim()
  }
  return null
}
export function navigateTopLevel(url: string): void {
  window.location.assign(url)
}
export function appendNavigationQuery(
  path: string,
  params: Record<string, string | null | undefined>,
): string {
  const query = Object.entries(params)
    .filter(([, value]) => typeof value === 'string' && value.length > 0)
    .reduce((searchParams, [key, value]) => {
      searchParams.set(key, value as string)
      return searchParams
    }, new URLSearchParams())
    .toString()
  if (!query) return path
  return `${path}${path.includes('?') ? '&' : '?'}${query}`
}
export function navigationTarget(item: NavigationItem, projectId?: string | null): string {
  const normalizedProjectId = projectId?.trim()
  return item.projectScoped && normalizedProjectId
    ? appendNavigationQuery(item.path, { projectId: normalizedProjectId })
    : item.path
}

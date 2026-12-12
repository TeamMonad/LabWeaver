import { createRouter, createWebHistory } from 'vue-router'
import type { RouteRecordRaw } from 'vue-router'
import { accountDisabled } from '@/api/accountDisabled'
import { useAuth } from '@/composables/useAuth'
import { OIDC_ENABLED } from '@/config'
import { runtimeConfig } from '@/config/runtime'
import {
  NAVIGATION_SCENARIOS,
  isPlatformAdmin,
  scenarioById,
  scenarioDeployed,
  type NavigationItemId,
  type ScenarioId,
} from '@/utils/navigation'
import { trackPendingNavigation } from '@/utils/pendingNavigation'
export interface AppRouteMeta {
  title?: string
  scenario?: ScenarioId
  requiresAuth?: boolean
  requiresPlatformAdmin?: boolean
  projectScoped?: boolean
}
declare module 'vue-router' {
  interface RouteMeta extends AppRouteMeta {}
}
type ViewLoader = () => Promise<unknown>
const ITEM_VIEWS: Record<NavigationItemId, ViewLoader> = {
  'sandbox-sessions': () => import('@/views/sandbox/SandboxListView.vue'),
  'resources-vms': () => import('@/views/resources/VmListView.vue'),
  'resources-tasks': () => import('@/views/resources/TaskListView.vue'),
  'resources-networks': () => import('@/views/resources/NetworkView.vue'),
  'resources-requests': () => import('@/views/resources/ResourceRequestView.vue'),
  'resources-images': () => import('@/views/resources/ProjectImagesView.vue'),
  'workspace-list': () => import('@/views/workspace/WorkspaceListView.vue'),
  'workspace-templates': () => import('@/views/workspace/TemplateListView.vue'),
  'experiment-courses': () => import('@/views/experiment/CourseListView.vue'),
  'experiment-experiments': () => import('@/views/experiment/ExperimentListView.vue'),
  'experiment-evaluations': () => import('@/views/experiment/EvaluationListView.vue'),
  'supervisor-sandboxes': () => import('@/views/supervisor/SandboxAdminView.vue'),
  'supervisor-sandbox-profiles': () => import('@/views/supervisor/SandboxSettingsView.vue'),
  'supervisor-projects': () => import('@/views/supervisor/ProjectAdminView.vue'),
  'supervisor-clients': () => import('@/views/supervisor/ClientAdminView.vue'),
  'supervisor-nodes': () => import('@/views/supervisor/NodesAdminView.vue'),
  'supervisor-images': () => import('@/views/supervisor/ImagesAdminView.vue'),
  'supervisor-network': () => import('@/views/supervisor/NetworkAdminView.vue'),
  'supervisor-usage': () => import('@/views/supervisor/UsageAdminView.vue'),
  'supervisor-vms': () => import('@/views/supervisor/VmsAdminView.vue'),
  'supervisor-queues': () => import('@/views/supervisor/QueuesAdminView.vue'),
  'supervisor-accounts': () => import('@/views/supervisor/AccountsAdminView.vue'),
  'supervisor-organizations': () => import('@/views/supervisor/OrganizationsAdminView.vue'),
  'supervisor-policies': () => import('@/views/supervisor/PoliciesAdminView.vue'),
  'supervisor-announcements': () => import('@/views/supervisor/AnnouncementsView.vue'),
  'supervisor-audit': () => import('@/views/supervisor/AuditView.vue'),
  'supervisor-feedback': () => import('@/views/supervisor/FeedbackAdminView.vue'),
  'supervisor-site-settings': () => import('@/views/supervisor/SiteSettingsView.vue'),
  'supervisor-approvals': () => import('@/views/supervisor/ApprovalsAdminView.vue'),
  'supervisor-pools': () => import('@/views/supervisor/PoolsAdminView.vue'),
  'supervisor-billing': () => import('@/views/supervisor/BillingAdminView.vue'),
  'supervisor-reservations': () => import('@/views/supervisor/ReservationsAdminView.vue'),
  'account-profile': () => import('@/views/account/ProfileView.vue'),
  'account-projects': () => import('@/views/supervisor/ProjectAdminView.vue'),
  'account-ssh-keys': () => import('@/views/account/SshKeysView.vue'),
  'account-devices': () => import('@/views/account/DevicesView.vue'),
  'account-tokens': () => import('@/views/account/TokensView.vue'),
  'account-notifications': () => import('@/views/account/NotificationsView.vue'),
  'account-downloads': () => import('@/views/DownloadsView.vue'),
}
const ITEM_DETAIL_VIEWS: Partial<Record<NavigationItemId, { path: string; title: string; view: ViewLoader }>> = {
  'sandbox-sessions': { path: ':sandboxId', title: 'Sandbox 会话详情', view: () => import('@/views/sandbox/SandboxDetailView.vue') },
  'resources-vms': { path: ':resourceId', title: 'VM 详情', view: () => import('@/views/resources/VmDetailView.vue') },
  'resources-tasks': { path: ':resourceId', title: '任务详情', view: () => import('@/views/resources/TaskDetailView.vue') },
  'workspace-list': { path: ':workspaceId', title: 'Workspace 详情', view: () => import('@/views/workspace/WorkspaceDetailView.vue') },
  'experiment-courses': { path: ':courseId', title: '课程详情', view: () => import('@/views/experiment/CourseDetailView.vue') },
  'experiment-experiments': { path: ':experimentId', title: '实验详情', view: () => import('@/views/experiment/ExperimentDetailView.vue') },
  'experiment-evaluations': { path: ':evaluationId', title: '评测详情', view: () => import('@/views/experiment/EvaluationDetailView.vue') },
}
function scenarioRoutes(): RouteRecordRaw[] {
  return NAVIGATION_SCENARIOS.flatMap((scenario) => scenario.items.flatMap((item): RouteRecordRaw[] => {
    const meta = {
      scenario: scenario.id,
      requiresAuth: true,
      requiresPlatformAdmin: scenario.requiresPlatformAdmin,
      projectScoped: Boolean(item.projectScoped),
    }
    const detail = ITEM_DETAIL_VIEWS[item.id]
    return [
      { path: item.path, component: ITEM_VIEWS[item.id], meta: { ...meta, title: item.label } },
      ...(detail ? [{ path: `${item.path}/${detail.path}`, component: detail.view, meta: { ...meta, title: detail.title } }] : []),
      ...(item.id === 'experiment-experiments' ? [{
        path: `${item.path}/:experimentId/assignments/:assignmentId`,
        component: () => import('@/views/experiment/AssignmentWorkspaceView.vue'),
        meta: { ...meta, title: '作业工作区' },
      }] : []),
    ]
  }))
}
const routes: RouteRecordRaw[] = [
  {
    path: '/',
    name: 'home',
    component: () => import('@/views/HomeView.vue'),
    meta: { title: 'LabWeaver' },
  },
  {
    path: '/auth/callback',
    name: 'auth-callback',
    component: () => import('@/views/AuthCallbackView.vue'),
    meta: { title: '登录回调' },
  },
  {
    path: '/auth/error',
    name: 'auth-error',
    component: () => import('@/views/AuthErrorView.vue'),
    props: (route) => ({ reason: route.query.reason }),
    meta: { title: '认证失败' },
  },
  ...scenarioRoutes(),
  { path: '/account', redirect: '/account/profile' },
  { path: '/announcements', redirect: '/account/notifications' },
  { path: '/help', redirect: '/help/student' },
  {
    path: '/help/:chapter',
    name: 'help',
    component: () => import('@/views/HelpView.vue'),
    meta: { title: '使用手册' },
  },
  {
    path: '/:pathMatch(.*)*',
    name: 'not-found',
    component: () => import('@/views/NotFoundView.vue'),
    meta: { title: '页面不存在' },
  },
]
const router = createRouter({
  history: createWebHistory(import.meta.env.BASE_URL),
  routes,
  scrollBehavior(_to, _from, savedPosition) {
    if (savedPosition) return savedPosition
    return window.innerWidth <= 760 ? { left: 0, top: 0 } : false
  },
})
trackPendingNavigation(router)
router.beforeEach(async (to) => {
  const scenario = to.meta.scenario
  if (scenario) {
    const config = runtimeConfig.value
    if (config.kind !== 'ready' || !scenarioDeployed(scenarioById(scenario), config.features)) {
      return { name: 'not-found', params: { pathMatch: to.path.split('/').filter(Boolean) } }
    }
  }
  if ((to.meta.requiresAuth || to.meta.requiresPlatformAdmin) && !accountDisabled.value) {
    if (!OIDC_ENABLED) {
      return { name: 'auth-error', query: { reason: 'oidc_not_configured' } }
    }
    const auth = useAuth()
    await auth.loadUser()
    // The session read may itself be the first answer that reports the account as
    // disabled. Keep the requested page and let the shell show the refusal; signing
    // in again is only offered from that refusal's own button.
    if (accountDisabled.value) return true
    if (!auth.isAuthenticated.value) {
      window.sessionStorage.setItem('auth-return-to', to.fullPath)
      await auth.login()
      return false
    }
    if (to.meta.requiresPlatformAdmin && !isPlatformAdmin(auth.user.value?.profile)) {
      return { name: 'auth-error', query: { reason: 'role_denied' } }
    }
  }
  if (to.meta.title) document.title = to.meta.title === 'LabWeaver' ? 'LabWeaver' : `${to.meta.title} · LabWeaver`
})
const prefetchedPaths = new Set<string>()
export function prefetchRoute(path: string): void {
  const clean = path.split('?')[0]
  if (prefetchedPaths.has(clean)) return
  prefetchedPaths.add(clean)
  for (const record of router.resolve(clean).matched) {
    const loader = record.components?.default
    if (typeof loader === 'function') {
      void (loader as () => Promise<unknown>)().catch(() => prefetchedPaths.delete(clean))
    }
  }
}
export default router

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
  /** The scenario that owns the page; it is reachable only while the deployment runs that scenario. */
  scenario?: ScenarioId
  /** Signed-in actors only. Project roles are checked by the services on every request. */
  requiresAuth?: boolean
  requiresPlatformAdmin?: boolean
  /** The page reads or writes one project; the shell keeps `?projectId=` authoritative. */
  projectScoped?: boolean
}

declare module 'vue-router' {
  interface RouteMeta extends AppRouteMeta {}
}

type ViewLoader = () => Promise<unknown>

/**
 * Path, title and project scope live in `utils/navigation.ts`; the router only
 * binds each navigation item to its view. The `Record` keeps the binding
 * exhaustive, so a menu entry cannot exist without a view.
 */
const ITEM_VIEWS: Record<NavigationItemId, ViewLoader> = {
  'sandbox-sessions': () => import('@/views/sandbox/SandboxListView.vue'),
  'resources-vms': () => import('@/views/resources/VmListView.vue'),
  'resources-tasks': () => import('@/views/resources/TaskListView.vue'),
  'resources-networks': () => import('@/views/resources/NetworkView.vue'),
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
  'account-profile': () => import('@/views/account/ProfileView.vue'),
  'account-projects': () => import('@/views/supervisor/ProjectAdminView.vue'),
  'account-ssh-keys': () => import('@/views/account/SshKeysView.vue'),
  'account-tokens': () => import('@/views/account/TokensView.vue'),
  'account-notifications': () => import('@/views/account/NotificationsView.vue'),
}

/**
 * Detail pages under a navigation item. They share the item's scenario,
 * permission and project scope, and the menu highlights the owning item.
 */
const ITEM_DETAIL_VIEWS: Partial<Record<NavigationItemId, { path: string; title: string; view: ViewLoader }>> = {
  'sandbox-sessions': { path: ':sandboxId', title: 'Sandbox 会话详情', view: () => import('@/views/sandbox/SandboxDetailView.vue') },
  'resources-vms': { path: ':resourceId', title: 'VM 详情', view: () => import('@/views/resources/VmDetailView.vue') },
  'resources-tasks': { path: ':resourceId', title: '任务详情', view: () => import('@/views/resources/TaskDetailView.vue') },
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
  // Announcement notifications link here.
  { path: '/announcements', redirect: '/account/notifications' },
  // The manual is public: it explains signing in and the errors seen before it.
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

// First, so a navigation is known as pending while the session guard below waits.
trackPendingNavigation(router)

router.beforeEach(async (to) => {
  // A scenario the deployment does not run has no page, whatever the address says.
  const scenario = to.meta.scenario
  if (scenario) {
    const config = runtimeConfig.value
    if (config.kind !== 'ready' || !scenarioDeployed(scenarioById(scenario), config.features)) {
      return { name: 'not-found', params: { pathMatch: to.path.split('/').filter(Boolean) } }
    }
  }

  // Fail closed: a protected route requires OIDC and a confirmed actor. A disabled
  // account cannot sign in: the shell shows the refusal on protected pages instead.
  if ((to.meta.requiresAuth || to.meta.requiresPlatformAdmin) && !accountDisabled.value) {
    if (!OIDC_ENABLED) {
      return { name: 'auth-error', query: { reason: 'oidc_not_configured' } }
    }

    const auth = useAuth()
    await auth.loadUser()

    if (!auth.isAuthenticated.value) {
      // Remember the originally requested path so the callback view can
      // redirect back after a successful OIDC login.
      window.sessionStorage.setItem('auth-return-to', to.fullPath)
      await auth.login()
      return false
    }

    if (to.meta.requiresPlatformAdmin && !isPlatformAdmin(auth.user.value?.profile)) {
      return { name: 'auth-error', query: { reason: 'role_denied' } }
    }
  }

  // Project-scoped titles are finalized by the AppShell once the project resolves.
  if (to.meta.title) document.title = to.meta.title === 'LabWeaver' ? 'LabWeaver' : `${to.meta.title} · LabWeaver`
})

export default router

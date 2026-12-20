import { describe, it, expect, vi, beforeEach } from 'vitest'
import router from '@/router'
import { clearAccountDisabled, reportAccountDisabled } from '@/api/accountDisabled'
import { NAVIGATION_SCENARIOS } from '@/utils/navigation'
// Pre-warm lazy route target used in the disabled-account navigation test so
// cold Vue SFC transform happens during collection rather than inside the 5s timeout.
import '@/views/sandbox/SandboxDetailView.vue'

vi.mock('@/config', () => ({
  OIDC_ENABLED: true,
  OIDC_CONFIG: {
    authority: 'https://auth.example.com',
    client_id: 'labweaver-web',
    redirect_uri: 'http://localhost/auth/callback',
    post_logout_redirect_uri: 'http://localhost/',
    response_type: 'code',
    scope: 'openid profile email',
  },
  // Public API base URL must be an origin (never /api/v1) — see client.ts.
  API_BASE_URL: '/',
  API_AUTH_MODE: 'bff',
  APP_TITLE: 'LabWeaver',
}))

const auth = vi.hoisted(() => ({ login: vi.fn(), loadUser: vi.fn() }))

vi.mock('@/composables/useAuth', () => ({
  useAuth: () => ({
    user: { value: null },
    isLoading: { value: false },
    error: { value: null },
    isAuthenticated: { value: false },
    login: auth.login,
    logout: vi.fn(),
    handleCallback: vi.fn(),
    loadUser: auth.loadUser,
  }),
}))

vi.mock('@/config/runtime', () => ({ runtimeConfig: { value: { kind: 'ready', features: 'sandbox' } } }))

describe('router', () => {
  beforeEach(async () => {
    await router.push('/')
    await router.isReady()
  })

  it('opens the home page without signing in', async () => {
    await router.push('/')
    expect(router.currentRoute.value.name).toBe('home')
  })

  // The static downloads directory sits under the same prefix, so the web
  // server serves the portal entry for both spellings; each must land on the
  // downloads page itself, never the not-found page behind a bare 200.
  it.each(['/downloads', '/downloads/'])('resolves the CLI downloads entry %s to the downloads page', (path) => {
    const resolved = router.resolve(path)
    expect(resolved.name).not.toBe('not-found')
    expect(resolved.matched.map((route) => route.path)).toContain('/downloads')
    expect(resolved.meta).toMatchObject({ scenario: 'account', title: 'CLI 下载', requiresAuth: true })
  })

  it.each(['/teacher', '/student', '/researcher', '/admin', '/notifications'])('has no page for the retired route %s', async (path) => {
    await router.push(path)
    expect(router.currentRoute.value.name).toBe('not-found')
  })

  it('routes exactly the navigation items and their detail pages, each under its scenario and gated by it', () => {
    const scenarioRoutes = router.getRoutes().filter((route) => route.meta.scenario)
    const items = NAVIGATION_SCENARIOS.flatMap((scenario) => scenario.items.map((item) => ({ scenario, item })))
    for (const { scenario, item } of items) {
      const resolved = router.resolve(item.path)
      expect(resolved.meta.scenario).toBe(scenario.id)
      expect(resolved.meta.title).toBe(item.label)
      expect(resolved.meta.requiresAuth).toBe(true)
      expect(Boolean(resolved.meta.requiresPlatformAdmin)).toBe(scenario.requiresPlatformAdmin)
      expect(Boolean(resolved.meta.projectScoped)).toBe(Boolean(item.projectScoped))
    }
    // Every other scenario route is a detail page nested under one item and gated like it.
    const details = scenarioRoutes.filter((route) => !items.some(({ item }) => item.path === route.path))
    expect(details.map((route) => route.path).sort()).toEqual(['/experiments/courses/:courseId', '/experiments/evaluations/:evaluationId', '/experiments/experiments/:experimentId', '/experiments/experiments/:experimentId/assignments/:assignmentId', '/resources/tasks/:resourceId', '/resources/vms/:resourceId', '/sandboxes/:sandboxId', '/workspaces/:workspaceId'])
    const assignment = router.resolve('/experiments/experiments/example/assignments/work')
    expect(assignment.meta).toMatchObject({ scenario: 'experiment', requiresAuth: true, projectScoped: false })
    const detail = router.resolve('/sandboxes/0198f3a4-0000-7000-8000-000000000001')
    expect(detail.meta).toMatchObject({ scenario: 'sandbox', requiresAuth: true, projectScoped: true })
    expect(detail.meta.requiresPlatformAdmin).toBe(false)
    const vm = router.resolve('/resources/vms/0198f3a4-0000-7000-8000-000000000002')
    expect(vm.meta).toMatchObject({ scenario: 'resources', requiresAuth: true, projectScoped: true })
    expect(vm.meta.requiresPlatformAdmin).toBe(false)
  })

  it('gates every Supervisor page behind platform_admin', () => {
    for (const path of ['/supervisor/sandboxes', '/supervisor/sandbox-profiles', '/supervisor/projects', '/supervisor/clients', '/supervisor/nodes', '/supervisor/images', '/supervisor/network', '/supervisor/usage', '/supervisor/vms', '/supervisor/queues']) {
      expect(router.resolve(path).meta.requiresPlatformAdmin).toBe(true)
    }
  })

  it('sends a visitor whose session ended to the BFF login and remembers the protected page', async () => {
    auth.login.mockReset()
    sessionStorage.clear()
    const path = '/sandboxes/0198f3a4-0000-7000-8000-000000000001?projectId=p1'

    await router.push(path)

    expect(auth.loadUser).toHaveBeenCalled()
    expect(auth.login).toHaveBeenCalledOnce()
    // `useAuth().login()` sends this remembered page as `return_to` (see useAuth.bff.spec).
    expect(sessionStorage.getItem('auth-return-to')).toBe(path)
    expect(router.currentRoute.value.name).toBe('home')
  })

  it('keeps a disabled account on the protected page instead of sending it to the login', async () => {
    auth.login.mockReset()
    auth.loadUser.mockReset()
    sessionStorage.clear()
    reportAccountDisabled('req-1')
    const path = '/sandboxes/0198f3a4-0000-7000-8000-000000000001?projectId=p1'

    await router.push(path)

    // The shell shows the refusal on this page; signing in again cannot help.
    expect(auth.login).not.toHaveBeenCalled()
    expect(router.currentRoute.value.fullPath).toBe(path)
    clearAccountDisabled()
  })
})

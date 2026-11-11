import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import router from '@/router'
import { NAVIGATION_SCENARIOS } from '@/utils/navigation'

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

vi.mock('@/composables/useAuth', () => ({
  useAuth: () => ({
    user: { value: null },
    isLoading: { value: false },
    error: { value: null },
    isAuthenticated: { value: false },
    login: vi.fn(),
    logout: vi.fn(),
    handleCallback: vi.fn(),
    loadUser: vi.fn(),
  }),
}))

describe('router', () => {
  beforeEach(async () => {
    setActivePinia(createPinia())
    await router.push('/')
    await router.isReady()
  })

  it('opens the home page without signing in', async () => {
    await router.push('/')
    expect(router.currentRoute.value.name).toBe('home')
  })

  it.each(['/teacher', '/student', '/researcher', '/admin', '/notifications'])('has no page for the retired route %s', async (path) => {
    await router.push(path)
    expect(router.currentRoute.value.name).toBe('not-found')
  })

  it('routes exactly the navigation items, each under its scenario and gated by it', () => {
    const scenarioRoutes = router.getRoutes().filter((route) => route.meta.scenario)
    const items = NAVIGATION_SCENARIOS.flatMap((scenario) => scenario.items.map((item) => ({ scenario, item })))
    expect(scenarioRoutes).toHaveLength(items.length)
    for (const { scenario, item } of items) {
      const resolved = router.resolve(item.path)
      expect(resolved.meta.scenario).toBe(scenario.id)
      expect(resolved.meta.title).toBe(item.label)
      expect(resolved.meta.requiresAuth).toBe(true)
      expect(Boolean(resolved.meta.requiresPlatformAdmin)).toBe(scenario.requiresPlatformAdmin)
      expect(Boolean(resolved.meta.projectScoped)).toBe(Boolean(item.projectScoped))
    }
  })
})

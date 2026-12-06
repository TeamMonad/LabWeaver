import { describe, expect, it } from 'vitest'
import { loadRuntimeConfig, parseRuntimeConfig, runtimeConfig } from '@/config/runtime'
import {
  NAVIGATION_SCENARIOS,
  deployedScenarios,
  isPlatformAdmin,
  navigationItemsFor,
  navigationScenariosFor,
  rolesFromProfile,
} from '@/utils/navigation'

describe('scenario navigation', () => {
  it('runs Sandbox, Resources, Supervisor and personal settings in a sandbox deployment', () => {
    expect(deployedScenarios('sandbox').map((scenario) => scenario.id)).toEqual(['sandbox', 'resources', 'supervisor', 'account'])
    expect(deployedScenarios('full').map((scenario) => scenario.id)).toEqual(['sandbox', 'resources', 'workspace', 'experiment', 'supervisor', 'account'])
  })

  it('shows no scenario when the deployed features are unknown', () => {
    expect(deployedScenarios(null)).toEqual([])
    expect(navigationScenariosFor({ features: null, platformAdmin: true })).toEqual([])
  })

  it('keeps Supervisor platform administration', () => {
    expect(NAVIGATION_SCENARIOS.filter((scenario) => scenario.requiresPlatformAdmin).map((scenario) => scenario.id)).toEqual(['supervisor'])
  })

  it('offers no menu entry for a scenario without a routed page', () => {
    for (const features of ['sandbox', 'full'] as const) {
      for (const platformAdmin of [false, true]) {
        const reader = { features, platformAdmin }
        expect(navigationScenariosFor(reader).every((scenario) => scenario.items.length > 0)).toBe(true)
        expect(navigationItemsFor(reader)).toHaveLength(navigationScenariosFor(reader).flatMap((scenario) => scenario.items).length)
      }
    }
  })

  it('reads platform_admin from the verified role claim without aliasing other values', () => {
    expect(rolesFromProfile({ roles: ['teacher', 'platform_admin', 'teacher'] })).toEqual(['teacher', 'platform_admin'])
    expect(rolesFromProfile({ roles: 'student, platform_admin' })).toEqual(['student', 'platform_admin'])
    expect(isPlatformAdmin({ roles: ['platform_admin'] })).toBe(true)
    expect(isPlatformAdmin({ roles: ['admin', 'platform-admin'] })).toBe(false)
    expect(isPlatformAdmin(null)).toBe(false)
  })
})

describe('runtime config', () => {
  it('accepts exactly the deployed feature sets', () => {
    expect(parseRuntimeConfig({ features: 'sandbox' })).toBe('sandbox')
    expect(parseRuntimeConfig({ features: 'full' })).toBe('full')
  })

  it.each([null, [], 'sandbox', {}, { features: 'all' }, { features: ['sandbox'] }])('rejects %j instead of guessing a feature set', (body) => {
    expect(() => parseRuntimeConfig(body)).toThrow()
  })

  it('treats an unreadable config as no deployed scenario', async () => {
    const missing = async () => new Response('not found', { status: 404 })
    expect(await loadRuntimeConfig(missing as typeof fetch)).toMatchObject({ kind: 'unavailable' })
    expect(runtimeConfig.value.kind).toBe('unavailable')

    const served = async () => new Response(JSON.stringify({ features: 'sandbox' }), { status: 200 })
    expect(await loadRuntimeConfig(served as typeof fetch)).toEqual({ kind: 'ready', features: 'sandbox' })
  })
})
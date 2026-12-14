import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import axios, { AxiosError, type InternalAxiosRequestConfig } from 'axios'
import { client } from '@labweaver/client-sdk/client.gen'
import { experimentListCourses } from '@labweaver/client-sdk'
import { initializeSdkClient } from '@/api/client'
import { useAuth } from '@/composables/useAuth'
import { useMe } from '@/composables/useAccount'
import AppShell from '@/components/layout/AppShell.vue'
import CourseListView from '@/views/experiment/CourseListView.vue'
import ProjectAdminView from '@/views/supervisor/ProjectAdminView.vue'

vi.mock('@/config', () => ({ API_AUTH_MODE: 'bff', API_BASE_URL: '/', DIRECT_OIDC_ENABLED: false, OIDC_ENABLED: true }))

const projects = '/api/v1/projects'
const courses = '/api/v1/courses'
const current = '/api/v1/policies/current'
const accept = '/api/v1/policies/accept'
const account = '/api/v1/me'
const expiresAt = '2099-01-01T00:00:00Z'
const invitationId = '01900000-0000-7000-8000-000000000001'
const requests: { actor: string; path: string; method: string; body: unknown }[] = []
let sequence = 0
let actor: string
let accepted: boolean
let version: number
let intercept: ((config: InternalAxiosRequestConfig, path: string) => Promise<unknown> | undefined) | undefined
function consent() { return { accepted, terms: version, privacy: 2, accountStatus: 'active' } }
function profile() {
  return { issuer: 'campus', subject: actor, organizations: [], roles: [], consent: consent() }
}
function response(config: InternalAxiosRequestConfig, data: unknown, status = 200) {
  return { config, data, status, headers: {}, statusText: String(status) }
}
function refuse(config: InternalAxiosRequestConfig, status = 403, diagnosticCode = 'consent_required'): never {
  const problem = { status, diagnosticCode, detail: diagnosticCode, requestId: 'request', retryable: false }
  throw new AxiosError(diagnosticCode, AxiosError.ERR_BAD_REQUEST, config, undefined, response(config, problem, status))
}
const adapter = async (config: InternalAxiosRequestConfig) => {
  const path = config.url!.split('?')[0]
  requests.push({ actor, path, method: config.method!, body: config.data ? JSON.parse(config.data) : undefined })
  const special = intercept?.(config, path)
  if (special) return response(config, await special)
  if (path === account) return response(config, profile())
  if (path === current) {
    const publishedAt = '2026-01-01T00:00:00Z'
    return response(config, {
      terms: { kind: 'terms', body: `使用规范正文 ${version}`, version, publishedAt },
      privacy: { kind: 'privacy', body: '隐私说明正文', version: 2, publishedAt },
      consent: consent(),
    })
  }
  if (path === accept) {
    accepted = true
    return response(config, consent())
  }
  if (!accepted) refuse(config)
  if (path === projects && config.method === 'post') return response(config, { id: 'new', name: '新项目' }, 201)
  if (path === projects) return response(config, { items: [{ id: 'project', name: `${actor} 的项目`, billingProjectId: 'project', effectiveRole: 'owner' }], nextCursor: null })
  if (path === courses) return response(config, { items: [{ id: 'course', name: `${actor} 的课程`, term: '2026', concurrencyCap: 3 }], nextCursor: null })
  if (/^\/api\/v1\/projects\/(new|project)\/members$/.test(path)) return response(config, { items: [], nextCursor: null })
  throw new Error(`unexpected request ${path}`)
}
function calls(path: string, method = 'get') { return requests.filter(req => req.path === path && req.method === method) }
function acceptButton() { return document.querySelector<HTMLButtonElement>('[data-testid="consent-accept"]')! }
async function open(path: string) {
  const router = createRouter({ history: createMemoryHistory(), routes: [
    { path: '/account/projects', component: ProjectAdminView, meta: { requiresAuth: true } },
    { path: '/experiments/courses', component: CourseListView, meta: { requiresAuth: true } },
    { path: '/experiments/courses/:courseId', component: CourseListView, meta: { requiresAuth: true } },
  ] })
  await router.push(path)
  await router.isReady()
  await useAuth().loadUser()
  const wrapper = mount(AppShell, { attachTo: document.body, global: {
    plugins: [router, createPinia()],
    stubs: { TopAppBar: true, NavigationDrawer: true, AnnouncementBanner: true, AppFooter: true },
  } })
  await flushPromises()
  return wrapper
}

beforeAll(async () => {
  await initializeSdkClient()
  client.getConfig().axios!.defaults.adapter = adapter
})
beforeEach(() => {
  requests.length = 0
  actor = `user-${++sequence}`
  accepted = false
  version = 1
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({
    actor: { actorId: actor, roles: ['student'], expiresAt },
    expiresAt, authorizationRevision: 1, scopes: [{ kind: 'global' }],
  })))
  vi.spyOn(axios, 'get').mockImplementation(async () => ({ data: { csrfToken: 'test', actorId: actor, expiresAt } }))
})
afterEach(() => {
  intercept = undefined
  vi.mocked(axios.get).mockRestore()
  vi.unstubAllGlobals()
  localStorage.clear()
  document.body.replaceChildren()
})
enableAutoUnmount(afterEach)

describe('首次同意与受保护读取恢复', () => {
  it('restores the real projects list in place and sends only one consent while the response is pending', async () => {
    const pending = Promise.withResolvers<void>()
    intercept = (_config, path) => path === accept ? pending.promise.then(() => { accepted = true; return consent() }) : undefined
    const wrapper = await open('/account/projects')
    expect(document.body.textContent).toContain('使用规范正文 1')
    expect(document.body.textContent).toContain('隐私说明正文')
    const button = acceptButton()
    button.click()
    button.click()
    await flushPromises()
    expect(button.disabled).toBe(true)
    expect(calls(accept, 'post').map(r => r.body)).toEqual([{ terms: 1, privacy: 2 }])
    expect(wrapper.text()).not.toContain(`${actor} 的项目`)
    pending.resolve()
    await flushPromises()
    expect(document.querySelector('[data-testid="consent-dialog"]')).toBeNull()
    expect(wrapper.text()).toContain(`${actor} 的项目`)
    expect(wrapper.text()).not.toContain('consent_required')
    expect(useMe().me.value).toMatchObject({ kind: 'success', data: { consent: { accepted: true } } })
  })

  it('recovers the course GET even when the refusal arrives after acceptance, without dropping the invite', async () => {
    const delayed = Promise.withResolvers<void>()
    intercept = (config, path) => path === courses && !accepted ? delayed.promise.then(() => refuse(config)) : undefined
    const wrapper = await open(`/experiments/courses?join=${invitationId}`)
    const invitation = wrapper.get('[data-testid="join-link"]').element
    acceptButton().click()
    await flushPromises()
    delayed.resolve()
    await flushPromises()
    expect(wrapper.text()).toContain(`${actor} 的课程`)
    expect(wrapper.text()).not.toContain('consent_required')
    expect(wrapper.get('[data-testid="join-link"]').element).toBe(invitation)
    expect((invitation as HTMLInputElement).value).toContain(`?join=${invitationId}`)
    expect(wrapper.get('[data-testid="join-course"]').attributes('disabled')).toBeUndefined()
    expect(calls(current)).toHaveLength(1)
    expect(calls(courses)).toHaveLength(2)
  })

  it('leaves a persistent denial actionable instead of looping or presenting an empty project list', async () => {
    const wrapper = await open('/account/projects')
    intercept = (config, path) => path === projects ? Promise.resolve().then(() => refuse(config)) : undefined
    const before = calls(projects).length
    acceptButton().click()
    await flushPromises()
    expect(calls(projects)).toHaveLength(before + 1)
    expect(calls(accept, 'post')).toHaveLength(1)
    expect(wrapper.text()).toContain('重新读取项目列表')
    expect(wrapper.text()).not.toContain('还没有项目')
    intercept = undefined
    await wrapper.get('.list-card .diagnostic-retry').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain(`${actor} 的项目`)
    expect(wrapper.text()).not.toContain('consent_required')
  })

  it('keeps an entered project name but never replays a refused write', async () => {
    accepted = true
    const wrapper = await open('/account/projects')
    const input = wrapper.get('[data-testid="project-new-name"]')
    await input.setValue('保留的表单')
    accepted = false
    version++
    await wrapper.get('.create-form').trigger('submit')
    await flushPromises()
    expect(document.body.textContent).toContain('使用规范正文 2')
    acceptButton().click()
    await flushPromises()
    expect(calls(projects, 'post')).toHaveLength(1)
    expect((wrapper.get('[data-testid="project-new-name"]').element as HTMLInputElement).value).toBe('保留的表单')
    expect(wrapper.text()).toContain('手动重新操作')
    await wrapper.get('.create-form').trigger('submit')
    await flushPromises()
    expect(calls(projects, 'post')).toHaveLength(2)
    expect(wrapper.text()).toContain('项目 新项目 已创建')
  })

  it.each(['conflict', 'unaccepted receipt'])('requires a second explicit choice for a changed version (%s)', async outcome => {
    intercept = (config, path) => {
      if (path !== accept || version !== 1) return
      version++
      return outcome === 'conflict' ? Promise.resolve().then(() => refuse(config, 409, 'conflict')) : Promise.resolve(consent())
    }
    const wrapper = await open('/experiments/courses')
    acceptButton().click()
    await flushPromises()
    expect(document.body.textContent).toContain('协议版本已更新')
    expect(document.body.textContent).toContain('使用规范正文 2')
    expect(calls(accept, 'post')).toHaveLength(1)
    expect(wrapper.text()).not.toContain(`${actor} 的课程`)
    acceptButton().click()
    await flushPromises()
    expect(calls(accept, 'post').map(req => req.body)).toEqual([{ terms: 1, privacy: 2 }, { terms: 2, privacy: 2 }])
    expect(wrapper.text()).toContain(`${actor} 的课程`)
  })

  it('checks whether a lost acceptance committed before offering another write', async () => {
    intercept = (config, path) => path === accept ? Promise.resolve().then(() => {
      accepted = true
      refuse(config, 503, 'service_unavailable')
    }) : undefined
    const wrapper = await open('/experiments/courses')
    acceptButton().click()
    await flushPromises()
    expect(document.body.textContent).toContain('不会重复提交')
    expect(acceptButton().disabled).toBe(true)
    document.querySelector<HTMLButtonElement>('.consent-dialog .diagnostic-retry')!.click()
    await flushPromises()
    expect(calls(accept, 'post')).toHaveLength(1)
    expect(wrapper.text()).toContain(`${actor} 的课程`)
  })

  it('does not use a previous actor’s late acceptance to satisfy the new actor or resume their reads', async () => {
    const late = Promise.withResolvers<unknown>()
    const previous = actor
    intercept = (_config, path) => path === accept && actor === previous ? late.promise : undefined
    const wrapper = await open('/experiments/courses')
    await wrapper.get('[data-testid="join-code"]').setValue('old draft')
    acceptButton().click()
    await flushPromises()
    actor = 'different-user'
    version = 3
    await useAuth().loadUser()
    await flushPromises()
    late.resolve({ accepted: true, accountStatus: 'active', terms: 1, privacy: 2 })
    await flushPromises()
    expect(document.body.textContent).toContain('使用规范正文 3')
    expect((wrapper.get('[data-testid="join-code"]').element as HTMLInputElement).value).toBe('')
    expect(calls(courses).filter(r => r.actor === actor)).toHaveLength(1)
    expect(useMe().me.value).toMatchObject({ data: { subject: actor, consent: { accepted: false } } })
    acceptButton().click()
    await flushPromises()
    expect(wrapper.text()).toContain(`${actor} 的课程`)
    expect(wrapper.text()).not.toContain(`${previous} 的课程`)
    expect(calls(courses).filter(r => r.actor === actor)).toHaveLength(2)
  })

  it('removes cancelled reads from the waiters and ignores a late pre-consent profile', async () => {
    const late = Promise.withResolvers<unknown>()
    const wrapper = await open('/account/projects')
    intercept = (_config, path) => path === account ? late.promise : undefined
    const old = profile()
    const read = useMe().load(true)
    const controller = new AbortController()
    const cancelled = experimentListCourses({ signal: controller.signal })
    await flushPromises()
    controller.abort()
    expect(await cancelled).toMatchObject({ diagnosticCode: 'LW_SDK_REQUEST_CANCELLED' })
    acceptButton().click()
    await flushPromises()
    late.resolve(old)
    await read
    await flushPromises()
    expect(calls(courses)).toHaveLength(1)
    expect(wrapper.text()).toContain(`${actor} 的项目`)
    expect(useMe().me.value).toMatchObject({ data: { consent: { accepted: true } } })
    expect(document.querySelector('[data-testid="consent-dialog"]')).toBeNull()
  })
})

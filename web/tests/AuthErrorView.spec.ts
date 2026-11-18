import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { ref } from 'vue'
import type * as VueRouter from 'vue-router'
import AuthErrorView from '@/views/AuthErrorView.vue'

const loginMock = vi.fn()
const signedIn = vi.hoisted(() => ({ value: false }))
const router = vi.hoisted(() => ({ back: vi.fn(), push: vi.fn() }))

vi.mock('@/composables/useAuth', () => ({
  useAuth: () => ({
    login: loginMock,
    isAuthenticated: ref(signedIn.value),
  }),
}))

vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, useRouter: () => router }
})

vi.mock('@/config', () => ({
  OIDC_ENABLED: true,
  OIDC_CONFIG: {},
  API_BASE_URL: '/api/v1',
  APP_TITLE: 'LabWeaver',
}))

function createWrapper(reason?: string) {
  return mount(AuthErrorView, {
    props: { reason },
    global: {
      plugins: [createPinia()],
      stubs: {
        RouterLink: {
          props: ['to'],
          template: '<a :href="to"><slot /></a>',
        },
      },
    },
  })
}

describe('AuthErrorView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    signedIn.value = false
    window.history.replaceState(null, '', '/')
  })

  it('renders role_denied diagnostics', () => {
    const wrapper = createWrapper('role_denied')
    expect(wrapper.text()).toContain('无权访问该页面')
    expect(wrapper.text()).toContain('该页面仅限平台管理员访问，当前账号没有平台管理员权限')
  })

  it('renders session_required diagnostics', () => {
    const wrapper = createWrapper('session_required')
    expect(wrapper.text()).toContain('需要登录')
    expect(wrapper.text()).toContain('该页面需要登录后才能访问')
  })

  it('renders oidc_not_configured diagnostics', () => {
    const wrapper = createWrapper('oidc_not_configured')
    expect(wrapper.text()).toContain('身份认证未配置')
  })

  it('calls login when the login button is clicked', async () => {
    const wrapper = createWrapper('session_required')
    await wrapper.find('button').trigger('click')
    expect(loginMock).toHaveBeenCalled()
  })

  it('offers a way back instead of a sign-in to a signed-in user refused a page', async () => {
    signedIn.value = true
    window.history.replaceState({ back: '/sandboxes' }, '', '/auth/error?reason=role_denied')
    const wrapper = createWrapper('role_denied')

    expect(wrapper.text()).not.toContain('登录')
    await wrapper.get('[data-testid="auth-error-back"]').trigger('click')
    expect(router.back).toHaveBeenCalledOnce()
    expect(loginMock).not.toHaveBeenCalled()
  })
})

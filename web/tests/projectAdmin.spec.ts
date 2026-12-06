import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type * as VueRouter from 'vue-router'
import ProjectAdminView from '@/views/supervisor/ProjectAdminView.vue'
import { useProjects } from '@/composables/useProjects'
import { resetProjectCatalog } from './projectCatalog'

const sdk = vi.hoisted(() => ({
  listPlatformProjects: vi.fn(),
  createPlatformProject: vi.fn(),
  deletePlatformProject: vi.fn(),
  listPlatformMembers: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})
vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof VueRouter>()
  return { ...actual, RouterLink: { props: ['to'], template: '<a :data-to="JSON.stringify(to)"><slot /></a>' } }
})

const A = '0198f3a4-0000-7000-8000-0000000000b1'
const B = '0198f3a4-0000-7000-8000-0000000000b2'
const SANDBOX = '0198f3a4-0000-7000-8000-0000000000d1'
const project = (id: string, name: string) => ({ id, name, billingProjectId: id, effectiveRole: 'platform_admin', revision: 1, createdAt: '', updatedAt: '' })

const stubs = { ProjectLimitsPanel: true }

afterEach(() => {
  for (const mock of Object.values(sdk)) mock.mockReset()
  useProjects().outcome = null
  document.body.innerHTML = ''
})

async function mounted() {
  resetProjectCatalog()
  sdk.listPlatformProjects.mockResolvedValue({ data: { items: [project(A, '课题组 A'), project(B, '课题组 B')], nextCursor: null }, error: undefined })
  sdk.listPlatformMembers.mockResolvedValue({ data: { items: [], nextCursor: null }, error: undefined })
  const wrapper = mount(ProjectAdminView, { attachTo: document.body, global: { stubs } })
  await flushPromises()
  return wrapper
}

describe('ProjectAdminView', () => {
  it('shows a failed create at page level while no project is selected', async () => {
    sdk.createPlatformProject.mockResolvedValue({ data: undefined, error: { status: 400, retryable: false, diagnosticCode: 'invalid_argument', detail: 'name is too long' } })
    const wrapper = await mounted()
    expect(wrapper.find('#admin-project-title').exists()).toBe(false)

    await wrapper.get('[data-testid="project-new-name"]').setValue('x')
    await wrapper.get('.create-form').trigger('submit')
    await flushPromises()

    expect(sdk.createPlatformProject).toHaveBeenCalledTimes(1)
    const outcome = wrapper.get('[data-testid="project-outcome"]')
    expect(outcome.get('.diagnostic-code').text()).toBe('invalid_argument')
    wrapper.unmount()
  })

  it('lists delete references by Chinese object name with links and clears them when another project is selected', async () => {
    sdk.deletePlatformProject.mockResolvedValue({
      data: undefined,
      error: {
        status: 409,
        retryable: false,
        diagnosticCode: 'conflict',
        detail: 'Project still has references',
        violations: [
          { field: 'projectReference', code: 'conflict', message: `sandbox sandbox ${SANDBOX}` },
          { field: 'projectReference', code: 'conflict', message: `resource credit_account ${A}` },
        ],
      },
    })
    const wrapper = await mounted()
    await wrapper.findAll('.project-item').find((item) => item.text().includes('课题组 A'))?.trigger('click')
    await wrapper.findAll('button').find((button) => button.text() === '删除项目')?.trigger('click')
    await flushPromises()
    ;[...document.body.querySelectorAll('button')].filter((button) => button.textContent?.trim() === '删除').at(-1)?.click()
    await flushPromises()

    const sandbox = wrapper.get('[data-testid="project-reference-sandbox"]')
    expect(JSON.parse(sandbox.get('a').attributes('data-to') ?? '{}')).toEqual({ path: `/sandboxes/${SANDBOX}`, query: { projectId: A } })
    expect(sandbox.text()).not.toContain('sandbox ·')
    const credit = wrapper.get('[data-testid="project-reference-credit_account"]')
    expect(credit.find('a').exists()).toBe(false)
    expect(credit.text()).toMatch(/[\u4e00-\u9fff]/)

    await wrapper.findAll('.project-item').find((item) => item.text().includes('课题组 B'))?.trigger('click')
    expect(wrapper.find('[data-testid="project-outcome"]').exists()).toBe(false)
    wrapper.unmount()
  })
})

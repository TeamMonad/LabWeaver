import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import AuditEventsTable from '@/components/supervisor/AuditEventsTable.vue'
import FeedbackAdminView from '@/views/supervisor/FeedbackAdminView.vue'

const sdk = vi.hoisted(() => ({ listFeedback: vi.fn() }))

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))

const ok = <T>(data: T) => ({ data, error: undefined })
const event = {
  at: '2026-11-20T08:00:00Z',
  kind: 'login',
  actorKind: 'user',
  actorIssuer: 'https://id.example.edu/realms/labweaver',
  clientIp: null,
  projectId: null,
  object: null,
  detail: null,
}

afterEach(() => {
  sdk.listFeedback.mockReset()
  document.body.innerHTML = ''
})

describe('account names instead of subjects', () => {
  it('shows the actor name and username, and the subject when there is no account', async () => {
    const fetchPage = vi.fn().mockResolvedValue(ok({
      items: [
        { ...event, id: 'e1', actorSubject: 'kc-2024001', actorUsername: '2024001', actorDisplayName: '张三' },
        { ...event, id: 'e2', actorSubject: 'service-account-x', actorUsername: null, actorDisplayName: null },
      ],
      nextCursor: null,
    }))
    const wrapper = mount(AuditEventsTable, { props: { fetchPage }, attachTo: document.body })
    await flushPromises()

    const named = wrapper.get('[data-testid="audit-actor-e1"]')
    expect(named.text()).toContain('张三')
    expect(named.text()).toContain('2024001')
    expect(named.text()).not.toContain('kc-2024001')
    expect(named.attributes('title')).toBe('kc-2024001')
    expect(wrapper.get('[data-testid="audit-actor-e2"]').text()).toBe('service-account-x')
    wrapper.unmount()
  })

  it('shows the feedback reporter by name', async () => {
    sdk.listFeedback.mockResolvedValue(ok({
      items: [{
        id: 'f1',
        category: 'report',
        status: 'open',
        body: '页面报错',
        createdAt: '2026-11-20T08:00:00Z',
        reporterIssuer: 'https://id.example.edu/realms/labweaver',
        reporterSubject: 'kc-2024001',
        reporterUsername: '2024001',
        reporterDisplayName: '张三',
      }],
      nextCursor: null,
    }))
    const wrapper = mount(FeedbackAdminView, { attachTo: document.body })
    await flushPromises()

    const reporter = wrapper.get('[data-testid="feedback-reporter-f1"]')
    expect(reporter.text()).toContain('提交人 张三（2024001）')
    expect(reporter.text()).not.toContain('kc-2024001')
    wrapper.unmount()
  })
})

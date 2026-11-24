import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import EventTimeline from '@/components/common/EventTimeline.vue'
import { diagnosticFromError } from '@/types/async'

const disabled = diagnosticFromError(
  { diagnosticCode: 'account_disabled', detail: 'Account is disabled', status: 401, retryable: false, requestId: 'req-1' },
  'FALLBACK',
  'fallback',
)

describe('diagnostic manual links in shared renderers', () => {
  it('keeps the manual link of a failed list load', () => {
    const wrapper = mount(AsyncStateView, { props: { state: { kind: 'unauthorized', diagnostic: disabled } } })

    expect(wrapper.text()).toContain('该账号已被平台管理员停用。')
    expect(wrapper.text()).toContain('如需恢复，请联系平台管理员。')
    expect(wrapper.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.get('.diagnostic-request-id').text()).toBe('req-1')
  })

  it('keeps the manual link of a timeline event', () => {
    const wrapper = mount(EventTimeline, {
      props: { events: [{ id: 'e1', title: '失败', timestamp: '2026-11-24T00:00:00Z', diagnostic: disabled }] },
    })

    expect(wrapper.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
  })
})

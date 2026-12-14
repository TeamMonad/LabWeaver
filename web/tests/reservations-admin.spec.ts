import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DOMWrapper, enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import ReservationsAdminView from '@/views/supervisor/ReservationsAdminView.vue'

const sdk = vi.hoisted(() => ({
  listReservations: vi.fn(), createReservation: vi.fn(), cancelReservation: vi.fn(), approveReservation: vi.fn(),
  experimentListCourses: vi.fn(), listTemplates: vi.fn(), listNodeGroups: vi.fn(),
}))
const actor = vi.hoisted(() => ({ roles: ['platform_admin'] }))
vi.mock('@labweaver/client-sdk', async original => ({ ...await original<typeof Sdk>(), ...sdk }))
vi.mock('@/composables/useAuth', () => ({ useAuth: () => ({ user: { value: { profile: actor } } }) }))
enableAutoUnmount(afterEach)
const weekly = {
  id: 'slot', revision: 12, courseId: 'current', templateVersionId: 'base', status: 'approved', createdAt: '2031-04-05T10:00:00Z',
  startTime: '09:15:12', endTime: '11:30:00', timezone: 'Asia/Shanghai', weekdayMask: 5, count: 16, nodeGroup: 'teaching',
} satisfies Sdk.Reservation
const page = (items: unknown[], nextCursor: string | null = null) => ({ data: { items, nextCursor } })
const field = (id: string) => `[data-testid="${id}"]`
async function decide(execute: boolean) {
  await flushPromises()
  const dialog = new DOMWrapper(document.querySelector<HTMLElement>('[role="alertdialog"]')!)
  await dialog.get(execute ? '.filled-button' : '.text-button').trigger('click')
  await flushPromises()
}
async function show() {
  const view = mount(ReservationsAdminView, { attachTo: document.body })
  await flushPromises()
  return view
}
beforeEach(() => {
  actor.roles = ['platform_admin']
  sdk.experimentListCourses.mockResolvedValue(page([
    { id: 'current', name: '计算机网络', term: '春季' }, { id: 'old', name: '归档课程', archivedAt: '2031-03-01' },
  ]))
  sdk.listTemplates.mockResolvedValue(page([
    { id: 'base', name: '标准环境', version: 'v3', visibility: 'platform' },
    { id: 'lab', name: '网络实验', version: 'v2', visibility: 'course', ownerId: 'current' },
    { id: 'private', name: '项目私有', version: 'v1', visibility: 'project' },
    { id: 'foreign', name: '外课环境', version: 'v4', visibility: 'course', ownerId: 'other' },
  ]))
  sdk.listNodeGroups.mockResolvedValue({ data: { items: [{ name: 'teaching' }] } })
})
afterEach(() => { vi.resetAllMocks() })

describe('weekly reservation administration', () => {
  it.each(['approved', 'active'])('cancels an entire %s schedule after confirmation, not one weekday or the running environments', async status => {
    sdk.listReservations.mockResolvedValueOnce(page([{ ...weekly, status: 'cancelled', id: 'prior' }], 'more'))
      .mockResolvedValueOnce(page([{ ...weekly, status }]))
    sdk.cancelReservation.mockResolvedValue({ data: { ...weekly, status: 'cancelled', revision: 13 } })
    const view = await show()
    expect(view.get(field('reservation-day-0')).text()).toContain('计算机网络')
    expect(view.get(field('reservation-day-2')).text()).not.toContain('已取消')
    await view.get(field('cancel-slot')).trigger('click')
    await flushPromises()
    const description = document.querySelector('.confirm-dialog__description')?.textContent
    for (const text of ['计算机网络', '标准环境 v3', '周一、周三', '09:15:12', 'Asia/Shanghai', '16 个环境', '回收', '不会停止已有学生环境']) expect(description).toContain(text)
    await decide(false)
    expect(sdk.cancelReservation).not.toHaveBeenCalled()
    await view.get(field('cancel-slot')).trigger('click')
    await decide(true)
    expect(sdk.cancelReservation).toHaveBeenCalledWith({
      path: { reservationId: weekly.id }, headers: { 'If-Match': '"12"', 'Idempotency-Key': expect.any(String) },
    })
    expect(view.get(field('reservation-day-0')).text()).toContain('没有预留')
    expect(view.get(field('reservation-day-2')).text()).toContain('没有预留')
    expect(view.get('table').text().match(/已取消/g)).toHaveLength(2)
    expect(view.find(field('cancel-slot')).exists()).toBe(false)
  })

  it('offers no actions for archived, inaccessible or terminal records', async () => {
    sdk.listReservations.mockResolvedValue(page([
      ...['cancelled', 'completed', 'rejected'].map(status => ({ ...weekly, id: status, status })),
      { ...weekly, id: 'archived', courseId: 'old', status: 'pending' }, { ...weekly, id: 'unreadable', courseId: 'unknown' },
    ]))
    const view = await show()
    expect(view.get('table').text()).toContain('已归档')
    expect(view.get('table').find('button').exists()).toBe(false)
    expect(view.get(field('reservation-day-0')).text()).toContain('没有预留')
  })

  it('does not expose a registration or decision to a viewer without administrator privileges', async () => {
    actor.roles = ['teacher']
    sdk.listReservations.mockResolvedValue(page([weekly, { ...weekly, id: 'waiting', status: 'pending' }]))
    const view = await show()
    expect(view.find(field('reservation-submit')).exists()).toBe(false)
    expect(view.get('table').find('button').exists()).toBe(false)
  })

  it('uses the approval receipt revision for cancellation and refreshes a conflicting cancellation only once', async () => {
    sdk.listReservations.mockResolvedValueOnce(page([{ ...weekly, status: 'pending' }]))
      .mockResolvedValue(page([{ ...weekly, revision: 14, status: 'cancelled' }]))
    sdk.approveReservation.mockResolvedValue({ data: { ...weekly, revision: 13 } })
    sdk.cancelReservation.mockResolvedValue({ error: { status: 409, diagnosticCode: 'conflict', detail: '预留已变更' } })
    const view = await show()
    expect(view.get(field('withdraw-slot')).text()).toContain('撤回申请')
    await view.get(field('approve-slot')).trigger('click')
    await decide(true)
    expect(sdk.approveReservation).toHaveBeenCalledWith({ path: { reservationId: weekly.id }, headers: { 'If-Match': '"12"', 'Idempotency-Key': expect.any(String) } })
    expect(sdk.createReservation).not.toHaveBeenCalled()
    await view.get(field('cancel-slot')).trigger('click')
    await decide(true)
    expect(sdk.cancelReservation.mock.calls[0][0].headers['If-Match']).toBe('"13"')
    expect(sdk.cancelReservation).toHaveBeenCalledTimes(1)
    expect(view.text()).toContain('预留已变更')
    expect(view.text()).toContain('预留已刷新')
    expect(view.get('table').text()).toContain('已取消')
    expect(view.get('table').find('button').exists()).toBe(false)
  })

  it('uses scoped choices and never implicitly approves a duplicate registration', async () => {
    sdk.listReservations.mockResolvedValueOnce(page([])).mockResolvedValue(page([{ ...weekly, status: 'pending' }]))
    sdk.createReservation.mockResolvedValue({ error: { status: 409, diagnosticCode: 'conflict', detail: '已有申请' } })
    const view = await show()
    const course = view.get(field('reservation-course'))
    expect(course.findAll('option').map(option => option.attributes('value')).filter(Boolean)).toEqual(['current'])
    await course.setValue('current')
    const template = view.get(field('reservation-template'))
    expect(template.text()).toContain('网络实验')
    expect(template.text()).not.toMatch(/外课环境|项目私有/)
    await template.setValue('base')
    await view.get(field('reservation-node-group')).setValue('teaching')
    await view.get(field('reservation-count')).setValue('16')
    await view.get(field('reservation-weekday-0')).setValue(true)
    await view.get(field('reservation-weekday-2')).setValue(true)
    await view.get(field('reservation-start')).setValue('09:15:12')
    await view.get(field('reservation-end')).setValue('11:30:00')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(sdk.createReservation.mock.calls[0][0].body).toMatchObject({ courseId: 'current', templateVersionId: 'base', nodeGroup: 'teaching', weekdayMask: 5, count: 16 })
    expect(view.text()).toContain('重复登记不会批准')
    expect(view.get(field('approve-slot')).text()).toContain('批准预留')
    expect(sdk.approveReservation).not.toHaveBeenCalled()
    expect(view.get<HTMLInputElement>(field('reservation-count')).element.value).toBe('16')
  })
})

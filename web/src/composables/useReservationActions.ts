import { computed, onScopeDispose, ref, shallowRef, watch, type Ref } from 'vue'
import { approveReservation, cancelReservation } from '@labweaver/client-sdk'
import type { Reservation } from '@labweaver/client-sdk'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey, ifMatch } from '@/utils/format'

export const reservationDays = ['周一', '周二', '周三', '周四', '周五', '周六', '周日']
export const reservationStatuses: Record<string, string> = {
  pending: '待审批', approved: '已批准', active: '生效中', rejected: '已拒绝', cancelled: '已取消', completed: '已结束',
}
export function reservationWeekdays(mask: number) {
  const days = reservationDays.filter((_, index) => mask & (1 << index))
  return days.length === 7 ? '每天' : days.join('、')
}
export function reservationSummary(row: Reservation) {
  return `${reservationWeekdays(row.weekdayMask)} ${row.startTime} – ${row.endTime}（${row.timezone}）· ${row.nodeGroup || '不限节点组'} · ${row.count} 个环境`
}

const decisions = {
  approve: { label: '批准预留', effect: '批准此每周重复的预留。平台会按预留时段安排占位，不会立即启动学生环境。', done: '已批准预留，将按每周时段生效。' },
  withdraw: { label: '撤回申请', effect: '撤回整条每周重复的申请，之后不再等待审批。历史记录将保留，若需恢复须重新申请。', done: '已撤回申请，历史记录显示为“已取消”。' },
  cancel: { label: '取消预留', effect: '取消整条每周重复的预留，之后各周不再占位。当前时段尚未使用的占位将由平台回收，不会停止已有学生环境。历史记录保留，若需恢复须重新登记。', done: '已取消预留。以后各周不再预留，平台将回收空闲占位，不会停止已有学生环境。' },
}
type Decision = keyof typeof decisions
interface Options {
  reservations: Ref<AsyncState<Reservation[]>>
  role: (row: Reservation) => 'admin' | 'teacher' | null
  identify: (row: Reservation) => string
  refresh: () => Promise<void>
  denied?: (diagnostic: DiagnosticViewModel) => void
}

export function useReservationActions(options: Options) {
  const pending = shallowRef<{ row: Reservation; decision: Decision } | null>(null)
  const busy = ref(false)
  const actionError = shallowRef<DiagnosticViewModel | null>(null)
  const notice = ref('')
  let disposed = false
  onScopeDispose(() => { disposed = true })

  function allowed(row: Reservation, decision: Decision) {
    const role = options.role(row)
    if (!role) return false
    if (decision === 'withdraw') return row.status === 'pending'
    if (role !== 'admin') return false
    return decision === 'approve' ? row.status === 'pending' : row.status === 'approved' || row.status === 'active'
  }
  function current(row: Reservation, decision: Decision) {
    const state = options.reservations.value
    return allowed(row, decision) && state.kind === 'success' && state.data.some(item =>
      item.id === row.id && item.courseId === row.courseId && item.revision === row.revision && item.status === row.status,
    )
  }
  function ask(row: Reservation, decision: Decision) {
    if (busy.value || !current(row, decision)) return
    notice.value = ''
    actionError.value = null
    pending.value = { row, decision }
  }
  // A poll or role refresh must never silently retarget an open confirmation.
  watch(() => pending.value && !current(pending.value.row, pending.value.decision), (changed) => {
    if (!changed) return
    pending.value = null
    notice.value = '预留或权限已变化，请核对最新状态后重新选择。'
  })
  const confirmation = computed(() => {
    if (!pending.value) return { open: false, title: '', description: '' }
    const { row, decision } = pending.value
    const { label, effect } = decisions[decision]
    return {
      open: true,
      title: `${label}？`,
      description: `${options.identify(row)} · ${reservationSummary(row)}。${effect}`,
      cancelText: '返回，不修改',
      confirmText: `确认${label}`,
    }
  })
  function dismiss() { pending.value = null }
  async function confirm() {
    const request = pending.value
    dismiss()
    if (!request || disposed || busy.value || !current(request.row, request.decision)) return
    const { row, decision } = request
    const send = decision === 'approve' ? approveReservation : cancelReservation
    busy.value = true
    try {
      const result = await send({
        path: { reservationId: row.id },
        headers: { 'If-Match': ifMatch(row.revision), 'Idempotency-Key': idempotencyKey() },
      })
      if (disposed) return
      if (result.error) throw result.error
      const state = options.reservations.value
      if (state.kind === 'success') {
        options.reservations.value = { kind: 'success', data: state.data.map(item => item.id === row.id ? result.data : item) }
      }
      notice.value = `${options.identify(row)} · ${reservationSummary(row)}：${decisions[decision].done}`
    } catch (error) {
      if (disposed) return
      const detail = diagnosticFromError(error, 'RESERVATION_DECISION_FAILED', `无法确认${decisions[decision].label}结果，请刷新预留列表核对状态。`, false)
      actionError.value = detail
      if (detail.status === 403 || detail.status === 404) {
        if (options.denied) options.denied(detail)
        else await options.refresh()
      } else if (detail.status === 409 || detail.status === 412) {
        await options.refresh()
        actionError.value = { ...detail, nextStep: options.reservations.value.kind === 'error'
          ? '预留刷新失败，请先重新加载列表。此次操作不会自动重试。'
          : '预留已刷新。请核对最新状态后再操作，未自动重试。' }
      }
    } finally {
      busy.value = false
    }
  }
  return { allowed, ask, dismiss, confirm, confirmation, busy, actionError, notice }
}

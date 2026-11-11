import { onScopeDispose, reactive, ref } from 'vue'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { parseStatusUrl, readStatus, type StatusSnapshot } from '@/utils/statusUrl'

export type FollowState =
  | { kind: 'idle' }
  | { kind: 'following'; statusUrl: string; snapshot: StatusSnapshot | null }
  | { kind: 'done'; statusUrl: string; snapshot: StatusSnapshot }
  | { kind: 'error'; statusUrl: string; diagnostic: DiagnosticViewModel }

const INITIAL_DELAY_MS = 1_000
const MAX_DELAY_MS = 10_000

/**
 * Follow one long operation's `statusUrl` until it reaches a terminal status.
 * Progress is the reported status only; no percentage is invented. A failed
 * read stops following and can be retried; the operation itself continues on
 * the server either way.
 */
export function useOperationFollower(onDone?: (snapshot: StatusSnapshot) => void) {
  const state = ref<FollowState>({ kind: 'idle' })
  let generation = 0
  let timer: ReturnType<typeof setTimeout> | undefined

  function stop() {
    generation += 1
    clearTimeout(timer)
    timer = undefined
  }

  async function poll(statusUrl: string, current: number, delay: number) {
    const target = parseStatusUrl(statusUrl)
    if (!target) {
      state.value = { kind: 'error', statusUrl, diagnostic: makeDiagnostic('STATUS_URL_UNSUPPORTED', `平台返回了无法识别的状态地址：${statusUrl}`, false) }
      return
    }
    let snapshot: StatusSnapshot
    try {
      snapshot = await readStatus(target)
    } catch (error) {
      if (current !== generation) return
      state.value = { kind: 'error', statusUrl, diagnostic: diagnosticFromError(error, 'OPERATION_STATUS_READ_FAILED', '读取操作状态失败。') }
      return
    }
    if (current !== generation) return
    if (snapshot.terminal) {
      state.value = { kind: 'done', statusUrl, snapshot }
      onDone?.(snapshot)
      return
    }
    state.value = { kind: 'following', statusUrl, snapshot }
    timer = setTimeout(() => { void poll(statusUrl, current, Math.min(delay * 2, MAX_DELAY_MS)) }, delay)
  }

  function follow(statusUrl: string) {
    stop()
    const current = generation
    state.value = { kind: 'following', statusUrl, snapshot: null }
    void poll(statusUrl, current, INITIAL_DELAY_MS)
  }

  function retry() {
    if (state.value.kind === 'error') follow(state.value.statusUrl)
  }

  function reset() {
    stop()
    state.value = { kind: 'idle' }
  }

  onScopeDispose(stop)

  return reactive({ state, follow, retry, reset })
}

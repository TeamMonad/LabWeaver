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
export function useOperationFollower(onDone?: (snapshot: StatusSnapshot) => void) {
  const state = ref<FollowState>({ kind: 'idle' })
  let generation = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  let pausedPoll: { statusUrl: string; current: number; delay: number } | undefined
  function stop() {
    generation += 1
    clearTimeout(timer)
    timer = undefined
    pausedPoll = undefined
  }
  function scheduleNext(statusUrl: string, current: number, delay: number) {
    if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
      pausedPoll = { statusUrl, current, delay }
      return
    }
    pausedPoll = undefined
    timer = setTimeout(() => { void poll(statusUrl, current, Math.min(delay * 2, MAX_DELAY_MS)) }, delay)
  }
  function onVisibilityChange() {
    if (document.visibilityState === 'hidden') {
      if (timer && state.value.kind === 'following') {
        clearTimeout(timer)
        timer = undefined
        pausedPoll = { statusUrl: state.value.statusUrl, current: generation, delay: INITIAL_DELAY_MS }
      }
      return
    }
    const pending = pausedPoll
    if (pending && pending.current === generation) {
      pausedPoll = undefined
      void poll(pending.statusUrl, pending.current, INITIAL_DELAY_MS)
    }
  }
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', onVisibilityChange)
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
    scheduleNext(statusUrl, current, delay)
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
  onScopeDispose(() => {
    stop()
    if (typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', onVisibilityChange)
    }
  })
  return reactive({ state, follow, retry, reset })
}

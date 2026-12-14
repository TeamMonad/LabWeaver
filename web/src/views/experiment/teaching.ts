import { computed, inject, onScopeDispose, provide, shallowRef, watch, type InjectionKey } from 'vue'
import { getLocalTimeZone, parseDateTime, toZoned } from '@internationalized/date'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages, type CursorPageFetcher } from '@/utils/cursorPagination'

/** A complete, cursor-checked collection. Never let a previous selection replace a newer one. */
export function useCollection<T>(fetch: CursorPageFetcher<T>, code: string, label: string) {
  const state = shallowRef<AsyncState<T[]>>({ kind: 'idle' })
  const items = computed(() => state.value.kind === 'success' ? state.value.data : [])
  let generation = 0
  function reset() {
    generation++
    state.value = { kind: 'idle' }
  }
  onScopeDispose(reset)
  async function read(quiet: boolean) {
    const current = ++generation
    if (!quiet || state.value.kind !== 'success') state.value = { kind: 'loading', message: `加载${label}…` }
    try {
      const page = await collectCursorPages(fetch)
      if (current === generation) state.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
    } catch (error) {
      if (current === generation) state.value = { kind: 'error', diagnostic: diagnosticFromError(error, code, `加载${label}失败。`) }
    }
  }
  return { state, items, load: () => read(false), refresh: () => read(true), reset }
}

const accessDeniedKey: InjectionKey<(diagnostic: DiagnosticViewModel) => void> = Symbol('courseAccessDenied')
export function provideCourseRecovery(recover: (diagnostic: DiagnosticViewModel) => void) {
  provide(accessDeniedKey, recover)
}

/** A denied course action can mean the viewer has been reassigned. Never replay the mutation. */
export function watchCourseDenial(...sources: (() => DiagnosticViewModel | null | undefined)[]) {
  const recover = inject(accessDeniedKey, null)
  if (!recover) return
  watch(sources, diagnostics => {
    const denial = diagnostics.find(d => d?.status === 403 || d?.status === 404)
    if (denial) recover(denial)
  })
}

export const localZone = getLocalTimeZone()
export function toInstant(value: string): string | null {
  try {
    return toZoned(parseDateTime(value), localZone, 'reject').toAbsoluteString()
  } catch (error) {
    if (error instanceof Error) return null
    throw error
  }
}

export function pathsOf(text: string) {
  return text.split('\n').map(path => path.trim()).filter(Boolean)
}

export function validPaths(paths: string[]) {
  return paths.length > 0 && paths.length <= 1000 && new Set(paths).size === paths.length && paths.every(path =>
    !/^[A-Za-z]:/.test(path) && !path.includes('\\') && !/\p{Cc}/u.test(path)
    && path.split('/').every(part => part && part !== '.' && part !== '..'))
}

export const pathHint = '请填写相对于 /workspace 的文件路径，每行一个。不要使用绝对路径、重复路径、空目录段、. 或 ..。'
export const scorePattern = /^(0|[1-9]\d*)(\.\d{1,6})?$/

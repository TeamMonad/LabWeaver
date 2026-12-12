import { computed, onScopeDispose, shallowRef } from 'vue'
import { getLocalTimeZone, parseDateTime, toZoned } from '@internationalized/date'
import { diagnosticFromError, type AsyncState } from '@/types/async'
import { collectCursorPages, type CursorPageFetcher } from '@/utils/cursorPagination'

/** A complete, cursor-checked collection. Never let a previous selection replace a newer one. */
export function useCollection<T>(fetch: CursorPageFetcher<T>, code: string, label: string) {
  const state = shallowRef<AsyncState<T[]>>({ kind: 'idle' })
  const items = computed(() => state.value.kind === 'success' ? state.value.data : [])
  let generation = 0
  onScopeDispose(() => { generation++; state.value = { kind: 'idle' } })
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
  return { state, items, load: () => read(false), refresh: () => read(true) }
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

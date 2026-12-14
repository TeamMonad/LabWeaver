import { getCurrentScope, onScopeDispose, ref, type Ref } from 'vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage, type CursorPageFetcher } from '@/utils/cursorPagination'

export interface UseCursorListOptions<T, R = T> {
  fetchPage: CursorPageFetcher<T>
  loadingMessage?: string
  loadErrorCode: string
  loadErrorMessage: string
  moreErrorCode: string
  moreErrorMessage: string
  transform?: (items: T[]) => R[]
  onPage?: (items: R[], isFirstPage: boolean) => void
  onMoreError?: (diagnostic: DiagnosticViewModel) => void
}

export interface UseCursorListReturn<R> {
  state: Ref<AsyncState<R[]>>
  nextCursor: Ref<string | null>
  loadingMore: Ref<boolean>
  loadMoreError: Ref<DiagnosticViewModel | null>
  load: (quiet?: unknown) => Promise<void>
  loadMore: () => Promise<void>
  reset: () => void
}

/**
 * Shared cursor-paginated list state with generation guards, cursor cycle
 * detection, quiet refreshes, and double-click locking on `loadMore`.
 */
export function useCursorList<T, R = T>(options: UseCursorListOptions<T, R>): UseCursorListReturn<R> {
  const state = ref<AsyncState<R[]>>({ kind: 'idle' }) as Ref<AsyncState<R[]>>
  const nextCursor = ref<string | null>(null)
  const loadingMore = ref(false)
  const loadMoreError = ref<DiagnosticViewModel | null>(null)
  let seen = new Set<string>()
  let generation = 0

  function mapItems(items: T[]): R[] {
    return options.transform ? options.transform(items) : (items as unknown as R[])
  }

  async function load(quiet?: unknown): Promise<void> {
    const isQuiet = quiet === true
    const current = ++generation
    seen = new Set<string>()
    loadMoreError.value = null
    if (!isQuiet) {
      state.value = options.loadingMessage
        ? { kind: 'loading', message: options.loadingMessage }
        : { kind: 'loading' }
    }
    try {
      const page = await readCursorPage(options.fetchPage, undefined, seen)
      if (current !== generation) return
      const mapped = mapItems(page.items)
      options.onPage?.(mapped, true)
      nextCursor.value = page.nextCursor
      state.value = mapped.length > 0 ? { kind: 'success', data: mapped } : { kind: 'empty' }
    } catch (error) {
      if (current !== generation) return
      if (!isQuiet) {
        state.value = {
          kind: 'error',
          diagnostic: diagnosticFromError(error, options.loadErrorCode, options.loadErrorMessage),
        }
      }
    }
  }

  async function loadMore(): Promise<void> {
    const cursor = nextCursor.value
    const loaded = state.value
    if (!cursor || loadingMore.value || loaded.kind !== 'success') return
    const current = generation
    loadingMore.value = true
    loadMoreError.value = null
    try {
      const page = await readCursorPage(options.fetchPage, cursor, seen)
      if (current !== generation) return
      const mapped = mapItems(page.items)
      options.onPage?.(mapped, false)
      nextCursor.value = page.nextCursor
      state.value = { kind: 'success', data: [...loaded.data, ...mapped] }
    } catch (error) {
      if (current === generation) {
        const diagnostic = diagnosticFromError(error, options.moreErrorCode, options.moreErrorMessage)
        loadMoreError.value = diagnostic
        options.onMoreError?.(diagnostic)
      }
    } finally {
      if (current === generation) loadingMore.value = false
    }
  }

  function reset(): void {
    generation += 1
    seen = new Set<string>()
    nextCursor.value = null
    loadingMore.value = false
    loadMoreError.value = null
    state.value = { kind: 'idle' }
  }

  if (getCurrentScope()) {
    onScopeDispose(() => {
      generation += 1
    })
  }

  return { state, nextCursor, loadingMore, loadMoreError, load, loadMore, reset }
}

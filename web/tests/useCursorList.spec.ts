import { describe, expect, it, vi } from 'vitest'
import { useCursorList } from '@/composables/useCursorList'
import { useThemeStore } from '@/stores/theme'

describe('useCursorList', () => {
  it('locks concurrent loadMore calls and appends pages cleanly', async () => {
    let resolvePage2!: (value: { data: { items: string[]; nextCursor: string | null } }) => void
    const fetchPage = vi
      .fn()
      .mockResolvedValueOnce({ data: { items: ['a', 'b'], nextCursor: 'c2' } })
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolvePage2 = resolve
          }),
      )
    const list = useCursorList<string>({
      fetchPage,
      loadErrorCode: 'LOAD_ERR',
      loadErrorMessage: 'load failed',
      moreErrorCode: 'MORE_ERR',
      moreErrorMessage: 'more failed',
    })

    await list.load()
    expect(list.state.value).toEqual({ kind: 'success', data: ['a', 'b'] })
    expect(list.nextCursor.value).toBe('c2')

    const firstMore = list.loadMore()
    const duplicateMore = list.loadMore()
    expect(list.loadingMore.value).toBe(true)
    expect(fetchPage).toHaveBeenCalledTimes(2)

    resolvePage2({ data: { items: ['c'], nextCursor: null } })
    await Promise.all([firstMore, duplicateMore])

    expect(list.loadingMore.value).toBe(false)
    expect(list.nextCursor.value).toBeNull()
    expect(list.state.value).toEqual({ kind: 'success', data: ['a', 'b', 'c'] })
  })

  it('ignores stale load responses and treats non-boolean click events as non-quiet', async () => {
    let resolveFirst!: (value: { data: { items: string[]; nextCursor: null } }) => void
    let resolveSecond!: (value: { data: { items: string[]; nextCursor: null } }) => void
    const fetchPage = vi
      .fn()
      .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve }))
      .mockImplementationOnce(() => new Promise((resolve) => { resolveSecond = resolve }))
    const list = useCursorList<string>({
      fetchPage,
      loadingMessage: '加载…',
      loadErrorCode: 'LOAD_ERR',
      loadErrorMessage: 'load failed',
      moreErrorCode: 'MORE_ERR',
      moreErrorMessage: 'more failed',
    })

    const first = list.load(new MouseEvent('click'))
    expect(list.state.value).toEqual({ kind: 'loading', message: '加载…' })
    const second = list.load()
    resolveSecond({ data: { items: ['fresh'], nextCursor: null } })
    await second
    resolveFirst({ data: { items: ['stale'], nextCursor: null } })
    await first

    expect(list.state.value).toEqual({ kind: 'success', data: ['fresh'] })
  })
})

describe('useThemeStore (no pinia)', () => {
  it('persists and applies theme preference directly via Vue reactivity', () => {
    localStorage.clear()
    const store = useThemeStore()
    store.setTheme('dark')
    expect(store.preference).toBe('dark')
    expect(store.effectiveTheme).toBe('dark')
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark')
    store.setTheme('light')
    expect(store.effectiveTheme).toBe('light')
    expect(document.documentElement.getAttribute('data-theme')).toBe('light')
  })
})

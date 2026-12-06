const headerRequestIds = new WeakMap<object, string>()
export const REQUEST_ID_HEADER = 'x-request-id'
export function rememberHeaderRequestId(target: unknown, requestId: unknown): void {
  if (!target || typeof target !== 'object') return
  if (typeof requestId !== 'string') return
  const value = requestId.trim()
  if (value) headerRequestIds.set(target, value)
}
export function headerRequestId(target: unknown): string | undefined {
  if (!target || typeof target !== 'object') return undefined
  return headerRequestIds.get(target)
}

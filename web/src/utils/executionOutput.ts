import type { CancelReason, ExecutionEvent, ExecutionState } from '@labweaver/client-sdk'
export const DISPLAY_LIMIT_BYTES = 4 * 1024 * 1024
function decodeBase64(data: string): Uint8Array {
  const binary = atob(data)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index)
  return bytes
}
function eventIdAfter(candidate: string, last: string | null): boolean {
  if (last === null) return true
  if (/^\d+$/.test(candidate) && /^\d+$/.test(last)) return BigInt(candidate) > BigInt(last)
  return candidate > last
}
class StreamText {
  length = 0
  text = ''
  hiddenBytes = 0
  private decoder = new TextDecoder('utf-8')
  append(offset: number, bytes: Uint8Array): 'appended' | 'duplicate' | 'gap' {
    if (offset > this.length) return 'gap'
    const end = offset + bytes.length
    if (end <= this.length) return 'duplicate'
    const fresh = bytes.subarray(this.length - offset)
    this.length = end
    const shownBytes = this.length - fresh.length - this.hiddenBytes
    const room = this.hiddenBytes > 0 ? 0 : Math.max(0, DISPLAY_LIMIT_BYTES - shownBytes)
    const shown = fresh.subarray(0, Math.min(room, fresh.length))
    this.hiddenBytes += fresh.length - shown.length
    if (shown.length > 0) this.text += this.decoder.decode(shown, { stream: shown.length === fresh.length })
    return 'appended'
  }
}
export class ExecutionOutput {
  readonly stdout = new StreamText()
  readonly stderr = new StreamText()
  lastEventId: string | null = null
  state: ExecutionState | null = null
  exitCode: number | null = null
  diagnosticCode: string | null = null
  cancelReason: CancelReason | null = null
  finished = false
  gap = false
  apply(event: ExecutionEvent): boolean {
    if (!eventIdAfter(event.id, this.lastEventId)) return false
    switch (event.type) {
      case 'stdout':
      case 'stderr': {
        const outcome = this[event.type].append(event.offset, decodeBase64(event.data))
        if (outcome === 'gap') {
          this.gap = true
          return false
        }
        this.lastEventId = event.id
        return outcome === 'appended'
      }
      case 'state':
      case 'result':
        this.lastEventId = event.id
        this.state = event.state
        this.exitCode = event.exitCode ?? null
        this.diagnosticCode = event.diagnosticCode ?? null
        this.cancelReason = event.cancelReason ?? null
        if (event.type === 'result') this.finished = true
        return true
    }
  }
}
export function isExecutionEvent(value: unknown): value is ExecutionEvent {
  if (!value || typeof value !== 'object') return false
  const event = value as Record<string, unknown>
  if (typeof event.id !== 'string') return false
  if (event.type === 'stdout' || event.type === 'stderr') return typeof event.offset === 'number' && typeof event.data === 'string'
  return (event.type === 'state' || event.type === 'result') && typeof event.state === 'string'
}

import type { CancelReason, ExecutionState } from '@labweaver/client-sdk'

/**
 * Event of `GET /sandboxes/{id}/executions/{executionId}/events`. The
 * generated union does not discriminate on `type`, so events are read by
 * their `type` value here.
 */
interface OutputChunkEvent<T extends 'stdout' | 'stderr'> {
  type: T
  id: string
  offset: number
  data: string
}

interface StateEvent<T extends 'state' | 'result'> {
  type: T
  id: string
  state: ExecutionState
  exitCode?: number | null
  diagnosticCode?: string | null
  cancelReason?: CancelReason | null
}

export type ExecutionStreamEvent = OutputChunkEvent<'stdout'> | OutputChunkEvent<'stderr'> | StateEvent<'state'> | StateEvent<'result'>

/** Text kept per stream in the page; the full log stays on the sandbox volume. */
export const DISPLAY_LIMIT_BYTES = 4 * 1024 * 1024

function decodeBase64(data: string): Uint8Array {
  const binary = atob(data)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index)
  return bytes
}

/** Event ids are monotonic decimal strings; compare them as integers, not as text. */
function eventIdAfter(candidate: string, last: string | null): boolean {
  if (last === null) return true
  if (/^\d+$/.test(candidate) && /^\d+$/.test(last)) return BigInt(candidate) > BigInt(last)
  return candidate > last
}

class StreamText {
  /** Bytes of this stream received so far, counted from offset 0 of the persisted log. */
  length = 0
  text = ''
  /** Bytes received but not shown because the page limit was reached. */
  hiddenBytes = 0
  private decoder = new TextDecoder('utf-8')

  /**
   * Append the bytes at `offset`. Bytes this stream already holds (a replay
   * after reconnecting) are skipped; a chunk that starts beyond the held
   * length means bytes were lost and is reported instead of being appended.
   */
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
    // A cut chunk flushes the decoder: the page shows no further bytes of this stream.
    if (shown.length > 0) this.text += this.decoder.decode(shown, { stream: shown.length === fresh.length })
    return 'appended'
  }
}

/**
 * Output of one execution, assembled from SSE events that may be replayed or
 * resumed. `lastEventId` is what a reconnect sends as `Last-Event-ID`.
 */
export class ExecutionOutput {
  readonly stdout = new StreamText()
  readonly stderr = new StreamText()
  lastEventId: string | null = null
  state: ExecutionState | null = null
  exitCode: number | null = null
  diagnosticCode: string | null = null
  cancelReason: CancelReason | null = null
  /** The terminal `result` event arrived; the stream is complete. */
  finished = false
  /** Bytes were missing between two chunks; the shown output is incomplete. */
  gap = false

  apply(event: ExecutionStreamEvent): boolean {
    if (!eventIdAfter(event.id, this.lastEventId)) return false
    if (event.type === 'state' || event.type === 'result') {
      this.lastEventId = event.id
      this.state = event.state
      this.exitCode = event.exitCode ?? null
      this.diagnosticCode = event.diagnosticCode ?? null
      this.cancelReason = event.cancelReason ?? null
      if (event.type === 'result') this.finished = true
      return true
    }
    const outcome = this[event.type].append(event.offset, decodeBase64(event.data))
    if (outcome === 'gap') {
      this.gap = true
      return false
    }
    this.lastEventId = event.id
    return outcome === 'appended'
  }
}

export function isExecutionStreamEvent(value: unknown): value is ExecutionStreamEvent {
  if (!value || typeof value !== 'object') return false
  const event = value as Record<string, unknown>
  if (typeof event.id !== 'string') return false
  if (event.type === 'stdout' || event.type === 'stderr') return typeof event.offset === 'number' && typeof event.data === 'string'
  return (event.type === 'state' || event.type === 'result') && typeof event.state === 'string'
}

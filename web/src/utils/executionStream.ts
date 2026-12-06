import { sandboxExecutionEvents } from '@labweaver/client-sdk'
import { ExecutionOutput, isExecutionEvent } from '@/utils/executionOutput'
export type ExecutionStreamStatus =
  | 'connecting'
  | 'streaming'
  | 'reconnecting'
  | 'finished'
  | 'released'
  | 'denied'
  | 'gap'
  | 'stopped'
export interface FollowExecutionOptions {
  sandboxId: string
  executionId: string
  output: ExecutionOutput
  signal: AbortSignal
  onStatus: (status: ExecutionStreamStatus, httpStatus?: number) => void
  onOutput: () => void
  open?: typeof sandboxExecutionEvents
  sleep?: (ms: number) => Promise<void>
}
const MAX_BACKOFF_MS = 15_000
function httpStatusOf(error: unknown): number | null {
  const match = error instanceof Error ? /^SSE failed: (\d{3})\b/.exec(error.message) : null
  return match ? Number(match[1]) : null
}
function parseEvent(data: unknown): unknown {
  if (typeof data !== 'string') return data
  try {
    return JSON.parse(data)
  } catch {
    return null
  }
}
function defaultSleep(ms: number, signal: AbortSignal) {
  return new Promise<void>((resolve) => {
    const timer = setTimeout(done, ms)
    function done() {
      clearTimeout(timer)
      signal.removeEventListener('abort', done)
      resolve()
    }
    signal.addEventListener('abort', done, { once: true })
  })
}
export async function followExecution(options: FollowExecutionOptions): Promise<ExecutionStreamStatus> {
  const { output, signal } = options
  const open = options.open ?? sandboxExecutionEvents
  const sleep = options.sleep ?? ((ms: number) => defaultSleep(ms, signal))
  let attempt = 0
  while (!signal.aborted && !output.finished) {
    options.onStatus(attempt === 0 && output.lastEventId === null ? 'connecting' : 'reconnecting')
    let refused: number | null = null
    try {
      const { stream } = await open({
        path: { id: options.sandboxId, executionId: options.executionId },
        headers: output.lastEventId === null ? {} : { 'Last-Event-ID': output.lastEventId },
        signal,
        sseMaxRetryAttempts: 1,
        onSseError: (error) => { refused = httpStatusOf(error) },
      })
      let announced = false
      for await (const data of stream) {
        if (signal.aborted) break
        if (!announced) {
          announced = true
          options.onStatus('streaming')
        }
        const event = parseEvent(data)
        if (!isExecutionEvent(event)) continue
        if (output.apply(event)) {
          attempt = 0
          options.onOutput()
        }
        if (output.gap || output.finished) break
      }
    } catch (error) {
      refused = httpStatusOf(error)
    }
    if (signal.aborted) break
    if (output.finished) {
      options.onStatus('finished')
      return 'finished'
    }
    if (output.gap) {
      options.onStatus('gap')
      return 'gap'
    }
    if (refused === 410) {
      options.onStatus('released', 410)
      return 'released'
    }
    if (refused === 401 || refused === 403 || refused === 404) {
      options.onStatus('denied', refused)
      return 'denied'
    }
    attempt += 1
    options.onStatus('reconnecting')
    await sleep(Math.min(500 * 2 ** attempt, MAX_BACKOFF_MS))
  }
  if (output.finished) {
    options.onStatus('finished')
    return 'finished'
  }
  options.onStatus('stopped')
  return 'stopped'
}

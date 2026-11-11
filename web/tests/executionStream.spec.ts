import { describe, expect, it, vi } from 'vitest'
import type { ExecutionEvent } from '@labweaver/client-sdk'
import { ExecutionOutput } from '@/utils/executionOutput'
import { followExecution } from '@/utils/executionStream'

function b64(text: string) {
  return btoa(String.fromCharCode(...new TextEncoder().encode(text)))
}

function bytes(values: number[]) {
  return btoa(String.fromCharCode(...values))
}

function chunk(id: number, type: 'stdout' | 'stderr', offset: number, data: string): ExecutionEvent {
  return { id: String(id), type, offset, data }
}

describe('ExecutionOutput', () => {
  it('appends chunks in offset order and records the last event id', () => {
    const output = new ExecutionOutput()
    output.apply(chunk(1, 'stdout', 0, b64('1\n')))
    output.apply(chunk(2, 'stdout', 2, b64('2\n')))
    output.apply(chunk(3, 'stderr', 0, b64('warn\n')))
    expect(output.stdout.text).toBe('1\n2\n')
    expect(output.stderr.text).toBe('warn\n')
    expect(output.lastEventId).toBe('3')
  })

  it('skips bytes a resumed stream replays and keeps only the new tail of an overlapping chunk', () => {
    const output = new ExecutionOutput()
    output.apply(chunk(1, 'stdout', 0, b64('abc')))
    expect(output.apply(chunk(1, 'stdout', 0, b64('abc')))).toBe(false)
    output.apply(chunk(2, 'stdout', 1, b64('bcdef')))
    expect(output.stdout.text).toBe('abcdef')
    expect(output.stdout.length).toBe(6)
  })

  it('reports a gap instead of appending bytes beyond what it holds', () => {
    const output = new ExecutionOutput()
    output.apply(chunk(1, 'stdout', 0, b64('ab')))
    expect(output.apply(chunk(2, 'stdout', 10, b64('zz')))).toBe(false)
    expect(output.gap).toBe(true)
    expect(output.stdout.text).toBe('ab')
    expect(output.lastEventId).toBe('1')
  })

  it('decodes a UTF-8 character split across two chunks without corrupting it', () => {
    const output = new ExecutionOutput()
    const encoded = [...new TextEncoder().encode('完成')]
    output.apply(chunk(1, 'stdout', 0, bytes(encoded.slice(0, 2))))
    output.apply(chunk(2, 'stdout', 2, bytes(encoded.slice(2))))
    expect(output.stdout.text).toBe('完成')
  })

  it('compares event ids numerically', () => {
    const output = new ExecutionOutput()
    output.apply(chunk(9, 'stdout', 0, b64('a')))
    expect(output.apply(chunk(10, 'stdout', 1, b64('b')))).toBe(true)
    expect(output.lastEventId).toBe('10')
  })

  it('takes state, exit code and completion from result events', () => {
    const output = new ExecutionOutput()
    output.apply({ id: '1', type: 'state', state: 'running' })
    output.apply({ id: '2', type: 'result', state: 'failed', exitCode: 7 })
    expect(output.state).toBe('failed')
    expect(output.exitCode).toBe(7)
    expect(output.finished).toBe(true)
  })
})

/** A stream that yields the given SSE data payloads, then ends or fails. */
function streamOf(events: ExecutionEvent[], end: 'close' | Error = 'close') {
  return {
    stream: (async function* () {
      for (const event of events) yield JSON.stringify(event)
      if (end instanceof Error) throw end
    })(),
  }
}

describe('followExecution', () => {
  it('reconnects with Last-Event-ID of the last applied event and continues without repeating output', async () => {
    const calls: Array<string | undefined> = []
    const connections = [
      streamOf([chunk(1, 'stdout', 0, b64('1\n')), chunk(2, 'stdout', 2, b64('2\n'))], new Error('network')),
      // The server resumes after event 2, and may replay it.
      streamOf([chunk(2, 'stdout', 2, b64('2\n')), chunk(3, 'stdout', 4, b64('3\n')), { id: '4', type: 'result', state: 'succeeded', exitCode: 0 }]),
    ]
    const open = vi.fn(async (options: { headers?: Record<string, string> }) => {
      calls.push(options.headers?.['Last-Event-ID'])
      return connections.shift() as never
    })
    const output = new ExecutionOutput()
    const statuses: string[] = []
    const result = await followExecution({
      sandboxId: 's',
      executionId: 'e',
      output,
      signal: new AbortController().signal,
      onStatus: (status) => statuses.push(status),
      onOutput: () => {},
      open: open as never,
      sleep: async () => {},
    })
    expect(result).toBe('finished')
    expect(calls).toEqual([undefined, '2'])
    expect(output.stdout.text).toBe('1\n2\n3\n')
    expect(output.exitCode).toBe(0)
    expect(statuses).toContain('reconnecting')
  })

  it('stops with released when the output was removed with the sandbox volume (410)', async () => {
    const open = vi.fn(async (options: { onSseError?: (error: unknown) => void }) => {
      options.onSseError?.(new Error('SSE failed: 410 Gone'))
      return { stream: (async function* () {})() } as never
    })
    const result = await followExecution({
      sandboxId: 's',
      executionId: 'e',
      output: new ExecutionOutput(),
      signal: new AbortController().signal,
      onStatus: () => {},
      onOutput: () => {},
      open: open as never,
      sleep: async () => {},
    })
    expect(result).toBe('released')
    expect(open).toHaveBeenCalledTimes(1)
  })

  it('stops reading when the page stops it; the command keeps running server-side', async () => {
    const controller = new AbortController()
    const open = vi.fn(async () => {
      controller.abort()
      return streamOf([chunk(1, 'stdout', 0, b64('x'))]) as never
    })
    const result = await followExecution({
      sandboxId: 's',
      executionId: 'e',
      output: new ExecutionOutput(),
      signal: controller.signal,
      onStatus: () => {},
      onOutput: () => {},
      open: open as never,
      sleep: async () => {},
    })
    expect(result).toBe('stopped')
  })
})

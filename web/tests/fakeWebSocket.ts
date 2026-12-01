/**
 * Stand-in for the browser WebSocket: records the URL and protocol it was
 * opened with and lets a test close it the way the Gateway does.
 */
export class FakeWebSocket extends EventTarget {
  static readonly instances: FakeWebSocket[] = []
  static readonly OPEN = 1
  binaryType = 'blob'
  readyState = 0
  protocol = ''
  onmessage: unknown = null
  onopen: unknown = null
  onclose: unknown = null
  onerror: unknown = null

  constructor(readonly url: string, readonly protocols?: string | string[]) {
    super()
    FakeWebSocket.instances.push(this)
  }

  send(): void {}

  close(): void {
    this.readyState = 3
  }

  /** The Gateway closing the stream with `code` and `reason`. */
  serverClose(code: number, reason: string): void {
    this.readyState = 3
    this.dispatchEvent(new CloseEvent('close', { code, reason, wasClean: true }))
  }
}

declare module '@novnc/novnc/lib/rfb' {
  interface RfbOptions {
    wsProtocols?: string[]
    [key: string]: unknown
  }

  export default class RFB {
    /** A URL, or a WebSocket the caller opened (noVNC attaches to it). */
    constructor(target: HTMLElement, urlOrChannel: string | WebSocket, options?: RfbOptions)
    addEventListener(type: string, listener: (event: Event) => void): void
    disconnect(): void
  }
}

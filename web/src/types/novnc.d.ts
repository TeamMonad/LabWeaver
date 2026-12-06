declare module '@novnc/novnc/lib/rfb' {
  interface RfbOptions {
    wsProtocols?: string[]
    [key: string]: unknown
  }
  export default class RFB {
    constructor(target: HTMLElement, urlOrChannel: string | WebSocket, options?: RfbOptions)
    addEventListener(type: string, listener: (event: Event) => void): void
    disconnect(): void
  }
}

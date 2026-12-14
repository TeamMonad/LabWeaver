import { vi } from 'vitest'
import type { FakeWebSocket } from './fakeWebSocket'

const INSTANCES_KEY = Symbol.for('labweaver.test.fakeRfb.instances')
const globalStore = globalThis as Record<symbol, FakeRfb[]>
const sharedInstances: FakeRfb[] = (globalStore[INSTANCES_KEY] ??= [])

export class FakeRfb {
  static get instances(): FakeRfb[] {
    return sharedInstances
  }
  listeners = new Map<string, (event: CustomEvent) => void>()
  disconnect = vi.fn()
  scaleViewport = false
  resizeSession = false

  constructor(readonly target: Element, readonly channel: FakeWebSocket) {
    sharedInstances.push(this)
  }

  addEventListener(name: string, listener: (event: CustomEvent) => void) {
    this.listeners.set(name, listener)
  }

  dispatch(name: string, detail: object = {}) {
    this.listeners.get(name)?.(new CustomEvent(name, { detail }))
  }
}

import { readonly, ref } from 'vue'
const epoch = ref(0)
let epochEnded = new AbortController()
let epochActor: string | null | undefined
export const sessionEpoch = readonly(epoch)
export function advanceSessionEpoch(): void {
  epoch.value += 1
  epochEnded.abort()
  epochEnded = new AbortController()
}
export function sessionEpochSignal(): AbortSignal {
  return epochEnded.signal
}
export function recordSessionActor(actorId: string | null): void {
  const ended = actorId === null ? Boolean(epochActor) : epochActor !== undefined && epochActor !== actorId
  if (ended) advanceSessionEpoch()
  epochActor = actorId
}
export function sessionActor(): string | undefined {
  return epochActor ?? undefined
}
let rejections = 0
let confirmSession: (() => Promise<void>) | null = null
let confirming: Promise<void> | null = null
const actorInDoubt = ref(false)
const confirmingActor = ref(false)
let rejectionGeneration = 0
let answeredGeneration = 0
let answers = 0
export const sessionActorInDoubt = readonly(actorInDoubt)
export const sessionActorConfirming = readonly(confirmingActor)
export function resolveSessionActorDoubt(): void {
  actorInDoubt.value = false
  answeredGeneration = rejectionGeneration
  answers += 1
}
export function markSessionActorUnknown(): void {
  actorInDoubt.value = true
}
let identityRead: Promise<unknown> | null = null
const identityWaiters = new Set<() => void>()
export function trackIdentityRead(read: Promise<unknown>): void {
  identityRead = read
  const settled = () => {
    if (identityRead !== read) return
    identityRead = null
    for (const release of [...identityWaiters]) release()
  }
  read.then(settled, settled)
}
export function identityReadPending(): boolean {
  return identityRead !== null
}
export class IdentityWaitInterrupted extends Error {
  constructor(readonly reason: 'timeout' | 'cancelled') {
    super(reason === 'timeout' ? 'Timed out waiting for the identity read.' : 'Cancelled while waiting for the identity read.')
  }
}
interface IdentityWaitOptions {
  signal?: { aborted: boolean; addEventListener?: (type: 'abort', listener: () => void) => void; removeEventListener?: (type: 'abort', listener: () => void) => void }
  timeoutMs?: number
}
export function identityReadsSettled({ signal, timeoutMs }: IdentityWaitOptions = {}): Promise<void> {
  if (!identityRead) return Promise.resolve()
  if (signal?.aborted) return Promise.reject(new IdentityWaitInterrupted('cancelled'))
  return new Promise<void>((resolve, reject) => {
    let timer: ReturnType<typeof setTimeout> | undefined
    const finish = () => {
      identityWaiters.delete(release)
      signal?.removeEventListener?.('abort', cancel)
      clearTimeout(timer)
    }
    const release = () => {
      finish()
      resolve()
    }
    const cancel = () => {
      finish()
      reject(new IdentityWaitInterrupted('cancelled'))
    }
    identityWaiters.add(release)
    signal?.addEventListener?.('abort', cancel)
    if (timeoutMs !== undefined && timeoutMs > 0) {
      timer = setTimeout(() => {
        finish()
        reject(new IdentityWaitInterrupted('timeout'))
      }, timeoutMs)
    }
  })
}
export function registerSessionConfirmation(confirm: () => Promise<void>): void {
  confirmSession = confirm
}
function startConfirmation(confirm: () => Promise<void>): void {
  const answersBefore = answers
  confirmingActor.value = true
  confirming = confirm()
    .catch(() => undefined)
    .finally(() => {
      confirming = null
      if (answers !== answersBefore && rejectionGeneration !== answeredGeneration && confirmSession) {
        startConfirmation(confirmSession)
        return
      }
      confirmingActor.value = false
    })
}
export function reportSessionRejected(): void {
  rejections += 1
  if (!confirmSession) return
  rejectionGeneration += 1
  actorInDoubt.value = true
  if (!confirming) startConfirmation(confirmSession)
}
export function sessionCredentialVersion(): string {
  return `${epoch.value}:${rejections}`
}

const PREFIX = 'labweaver.pending-command:'
export interface PendingCommand<T = unknown> {
  fingerprint: string
  idempotencyKey: string
  data: T
}
export interface ListedPendingCommand<T> {
  scope: string
  command: PendingCommand<T>
  persisted: boolean
}
const unpersisted = new Map<string, PendingCommand<unknown>>()
function store(): Storage | null {
  try {
    return typeof window === 'undefined' ? null : window.sessionStorage
  } catch {
    return null
  }
}
function entryKey(actorId: string, scope: string): string {
  return `${PREFIX}${actorId}:${scope}`
}
function readStored<T>(key: string): PendingCommand<T> | null {
  try {
    const raw = store()?.getItem(key)
    if (!raw) return null
    const parsed = JSON.parse(raw) as Partial<PendingCommand<T>>
    if (typeof parsed.fingerprint !== 'string' || typeof parsed.idempotencyKey !== 'string' || !parsed.idempotencyKey) return null
    return parsed as PendingCommand<T>
  } catch {
    return null
  }
}
function storedKeys(prefix: string): string[] {
  const storage = store()
  if (!storage) return []
  const keys: string[] = []
  try {
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index)
      if (key?.startsWith(prefix)) keys.push(key)
    }
  } catch {
    // Unreadable or corrupt storage means "no pending commands".
  }
  return keys
}
function removeStored(keys: string[]) {
  try {
    for (const key of keys) store()?.removeItem(key)
  } catch {
    // Best-effort cleanup; the in-memory map is the source of truth.
  }
}
export function readPendingCommand<T>(actorId: string, scope: string): PendingCommand<T> | null {
  const key = entryKey(actorId, scope)
  return (unpersisted.get(key) as PendingCommand<T> | undefined) ?? readStored<T>(key)
}
export function writePendingCommand<T>(actorId: string, scope: string, command: PendingCommand<T>): boolean {
  const key = entryKey(actorId, scope)
  try {
    const storage = store()
    if (storage) {
      storage.setItem(key, JSON.stringify(command))
      unpersisted.delete(key)
      return true
    }
  } catch {
    // Write failed; fall through and reconcile against what is still stored.
  }
  const stored = readStored(key)
  if (stored?.idempotencyKey === command.idempotencyKey) {
    unpersisted.delete(key)
    return true
  }
  if (stored) removeStored([key])
  unpersisted.set(key, command)
  return false
}
export function clearPendingCommand(actorId: string, scope: string, idempotencyKey: string) {
  const key = entryKey(actorId, scope)
  if (readStored(key)?.idempotencyKey === idempotencyKey) removeStored([key])
  if (unpersisted.get(key)?.idempotencyKey === idempotencyKey) unpersisted.delete(key)
}
export function listPendingCommands<T>(actorId: string, scopePrefix: string): Array<ListedPendingCommand<T>> {
  const actorPrefix = entryKey(actorId, '')
  const prefix = entryKey(actorId, scopePrefix)
  const entries: Array<ListedPendingCommand<T>> = []
  const memoryKeys = new Set<string>()
  for (const [key, command] of unpersisted) {
    if (!key.startsWith(prefix)) continue
    memoryKeys.add(key)
    entries.push({ scope: key.slice(actorPrefix.length), command: command as PendingCommand<T>, persisted: false })
  }
  for (const key of storedKeys(prefix)) {
    if (memoryKeys.has(key)) continue
    const command = readStored<T>(key)
    if (command) entries.push({ scope: key.slice(actorPrefix.length), command, persisted: true })
  }
  return entries.sort((left, right) => left.scope.localeCompare(right.scope))
}
export function syncPendingCommandOwner(actorId: string | null) {
  const keep = actorId ? entryKey(actorId, '') : null
  const foreign = (key: string) => !keep || !key.startsWith(keep)
  removeStored(storedKeys(PREFIX).filter(foreign))
  for (const key of [...unpersisted.keys()]) if (foreign(key)) unpersisted.delete(key)
}

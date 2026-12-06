import type { CsvRowResult } from '@labweaver/client-sdk'

/**
 * Per-row outcome of an account command (create, import, reset, disable).
 * The synchronous CSV answer carries `CsvRowResult`; the finished operation's
 * `result.rows` adds how the password was delivered and, without SMTP, the
 * one-time temporary password, returned only to the initiating administrator.
 */
export interface AccountResultRow extends CsvRowResult {
  delivery?: 'email' | 'temporary_password' | null
  temporaryPassword?: string | null
}

function text(value: unknown): string | null {
  return typeof value === 'string' && value ? value : null
}

function row(value: unknown): AccountResultRow | null {
  if (!value || typeof value !== 'object') return null
  const entry: Record<string, unknown> = { ...value }
  const status = entry.status === 'accepted' || entry.status === 'rejected' ? entry.status : null
  const username = text(entry.username)
  if (!status || username === null) return null
  const delivery = entry.delivery === 'email' || entry.delivery === 'temporary_password' ? entry.delivery : null
  return {
    row: typeof entry.row === 'number' ? entry.row : 0,
    username,
    status,
    accountId: text(entry.accountId),
    diagnosticCode: text(entry.diagnosticCode),
    detail: text(entry.detail),
    delivery,
    temporaryPassword: text(entry.temporaryPassword),
  }
}

/** Rows of a finished account operation's `result` (`{rows: [...]}`); malformed entries are dropped. */
export function accountResultRows(result: unknown): AccountResultRow[] {
  if (!result || typeof result !== 'object' || !('rows' in result) || !Array.isArray(result.rows)) return []
  return result.rows.map(row).filter((entry): entry is AccountResultRow => entry !== null)
}

/**
 * The synchronous rows completed by the operation's final rows: a row the
 * worker finished replaces its validation result, matched by row number or,
 * for a single command without one, by username. The finished row keeps the
 * displayed row number.
 */
export function mergeAccountRows(sync: readonly AccountResultRow[], final: readonly AccountResultRow[]): AccountResultRow[] {
  const used = new Set<AccountResultRow>()
  const merged = sync.map((entry) => {
    const done = final.find((candidate) => !used.has(candidate)
      && ((candidate.row && candidate.row === entry.row) || (!candidate.row && candidate.username.toLowerCase() === entry.username.toLowerCase())))
    if (!done) return entry
    used.add(done)
    return { ...done, row: entry.row }
  })
  const extra = final.filter((done) => !used.has(done))
  return [...merged, ...extra].sort((a, b) => a.row - b.row)
}

export const DELIVERY_LABEL: Record<NonNullable<AccountResultRow['delivery']>, string> = {
  email: '已发送设置密码邮件',
  temporary_password: '临时密码',
}


import type { CsvRowResult } from '@labweaver/client-sdk'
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
export function accountResultRows(result: unknown): AccountResultRow[] {
  if (!result || typeof result !== 'object' || !('rows' in result) || !Array.isArray(result.rows)) return []
  return result.rows.map(row).filter((entry): entry is AccountResultRow => entry !== null)
}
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

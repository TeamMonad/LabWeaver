import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex, utf8ToBytes } from '@noble/hashes/utils.js'
export interface EnvRow {
  key: number
  name: string
  value: string
  secret: boolean
}
export interface EnvErrors {
  rows: Record<number, string>
  total?: string
}
const ENV_VALUE_BUDGET = 64 * 1024
const RESERVED_NAMES = ['PATH', 'HOME', 'USER']
const RESERVED_PREFIXES = ['LW_', 'LABWEAVER_', 'LD_']
let nextKey = 1
export function envRow(secret = false): EnvRow {
  return { key: nextKey++, name: '', value: '', secret }
}
export function envNameError(name: string): string | null {
  if (!/^[A-Za-z_][A-Za-z0-9_]{0,63}$/.test(name)) return '变量名以字母或下划线开头，只含字母、数字和下划线，最长 64 个字符。'
  if (RESERVED_NAMES.includes(name) || RESERVED_PREFIXES.some((prefix) => name.startsWith(prefix))) return '该变量名由平台保留（PATH、HOME、USER、LW_*、LABWEAVER_*、LD_*）。'
  return null
}
export function validateEnvRows(rows: readonly EnvRow[]): { env: Record<string, string>; secretEnv: Record<string, string> } | { errors: EnvErrors } {
  const errors: EnvErrors = { rows: {} }
  const env: Record<string, string> = {}
  const secretEnv: Record<string, string> = {}
  const seen = new Set<string>()
  let total = 0
  for (const row of rows) {
    const name = row.name.trim()
    if (!name && !row.value) continue
    const nameError = envNameError(name)
    if (nameError) errors.rows[row.key] = nameError
    else if (seen.has(name)) errors.rows[row.key] = `变量 ${name} 重复。`
    seen.add(name)
    total += new TextEncoder().encode(row.value).length
    if (row.secret) secretEnv[name] = row.value
    else env[name] = row.value
  }
  if (total > ENV_VALUE_BUDGET) errors.total = '所有变量值合计不能超过 64 KiB。'
  if (Object.keys(errors.rows).length > 0 || errors.total) return { errors }
  return { env, secretEnv }
}
export function secretFingerprint(secretEnv: Readonly<Record<string, string>>): Record<string, string> {
  return Object.fromEntries(Object.entries(secretEnv).map(([name, value]) => [name, `sha256:${bytesToHex(sha256(utf8ToBytes(value)))}`]))
}

import type { SandboxUsageGroup } from '@labweaver/client-sdk'

export const GROUP_LABEL: Record<SandboxUsageGroup, string> = {
  consumer: '应用（consumer）',
  project: '项目',
  subject: '用户',
  profile: '运行规格',
}

/** Same bound as sandbox-service `usage::MAX_WINDOW_DAYS`. */
const MAX_WINDOW_DAYS = 366
const DAY_MS = 24 * 60 * 60 * 1000

/** `YYYY-MM-DD` of a local calendar day. */
export function localDate(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
}

/**
 * `[from, to)` as UTC instants for whole local days: `to` is the start of the
 * day after the last selected day, matching the server's exclusive end.
 */
export function usageWindow(fromDay: string, toDay: string): { from: string; to: string } | { error: string } {
  const start = /^\d{4}-\d{2}-\d{2}$/.test(fromDay) ? new Date(`${fromDay}T00:00:00`) : null
  const last = /^\d{4}-\d{2}-\d{2}$/.test(toDay) ? new Date(`${toDay}T00:00:00`) : null
  if (!start || !last || Number.isNaN(start.getTime()) || Number.isNaN(last.getTime())) return { error: '请选择开始和结束日期。' }
  const end = new Date(last)
  end.setDate(end.getDate() + 1)
  if (end <= start) return { error: '结束日期不能早于开始日期。' }
  if (end.getTime() - start.getTime() > MAX_WINDOW_DAYS * DAY_MS + 2 * 60 * 60 * 1000) return { error: `时间范围最长 ${MAX_WINDOW_DAYS} 天。` }
  return { from: start.toISOString(), to: end.toISOString() }
}

export function formatDuration(seconds: number): string {
  const hours = Math.floor(seconds / 3600)
  const minutes = Math.floor((seconds % 3600) / 60)
  return hours > 0 ? `${hours} 小时 ${minutes} 分` : `${minutes} 分 ${seconds % 60} 秒`
}

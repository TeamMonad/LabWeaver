import type { AxiosResponseTransformer } from 'axios'
import { extractProblemDetails } from '@/types/async'
import { downloadBlob } from '@/utils/sandbox'

// Axios applies the requested responseType to error bodies too. Decode problems
// before the SDK's session interceptors run; never round-trip CSV through text.
const transformResponse: AxiosResponseTransformer = (body: unknown, headers, status) => {
  if (!(body instanceof ArrayBuffer) || !status || status < 400) return body
  if (/^application\/(?:problem\+)?json\b/i.test(String(headers.getContentType()))) {
    try {
      const problem = extractProblemDetails(JSON.parse(new TextDecoder().decode(body)))
      if (problem) return { ...problem, status }
    } catch (error) {
      if (!(error instanceof SyntaxError)) throw error
    }
  }
  // A gateway may return HTML or an empty body. Preserve the denial status
  // for course permission recovery without showing the response as text.
  return { status, detail: `导出 CSV 失败（HTTP ${status}）。` }
}
export const csvRequest = { responseType: 'arraybuffer', transformResponse } as const

export function downloadCsvBytes(body: unknown, contentType: unknown, name: string): boolean {
  if (!(body instanceof ArrayBuffer) || !/^text\/csv(?:\s*;|$)/i.test(String(contentType))) return false
  // Both exports begin with a multi-column header. Inspect only its prefix to
  // reject blank, HTML or JSON responses even if a proxy mislabels the body.
  const header = new TextDecoder().decode(new Uint8Array(body, 0, Math.min(body.byteLength, 128))).trimStart()
  if (!/^[^<[{,\r\n]+,/.test(header)) return false
  downloadBlob(new Blob([body], { type: 'text/csv;charset=utf-8' }), name)
  return true
}

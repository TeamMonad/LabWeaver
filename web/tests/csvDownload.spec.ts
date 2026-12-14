import { afterEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { AxiosError, type AxiosAdapter } from 'axios'
import { client } from '@labweaver/client-sdk/client.gen'
import GradebookPanel from '@/views/experiment/components/GradebookPanel.vue'
import UsageAdminView from '@/views/supervisor/UsageAdminView.vue'
import { downloadBlob } from '@/utils/sandbox'

vi.mock('@/utils/sandbox', () => ({ downloadBlob: vi.fn() }))
enableAutoUnmount(afterEach)
let interceptor: number
afterEach(() => {
  client.instance.interceptors.request.eject(interceptor)
  vi.mocked(downloadBlob).mockClear()
})

// Keep the generated SDK and Axios response/error transforms. Replace only
// the transport, which returns binary bodies on both success and failure.
function respond(raw: string, type: string, status = 200) {
  // The Node TextEncoder is from another realm; XHR yields a window ArrayBuffer.
  const bytes = new Uint8Array(new TextEncoder().encode(raw))
  const adapter: AxiosAdapter = async config => {
    const url = new URL(config.url!, 'https://portal.example')
    const csv = url.pathname.endsWith('/gradebook/export') || url.searchParams.get('format') === 'csv'
    if (!csv) return { config, status: 200, statusText: 'OK', headers: {}, data: { items: [] } }
    const data = config.responseType === 'arraybuffer' ? bytes.buffer : new TextDecoder().decode(bytes)
    const response = { config, status, statusText: '', headers: { 'content-type': type }, data }
    if (status >= 400) throw new AxiosError('Export refused', undefined, config, undefined, response)
    return response
  }
  interceptor = client.instance.interceptors.request.use(config => {
    config.adapter = adapter
    return config
  })
  return bytes
}

async function exportFile(kind: 'usage' | 'gradebook') {
  const view = kind === 'usage' ? mount(UsageAdminView) : mount(GradebookPanel, {
    props: { experimentId: 'lab-1', staff: true, teacher: true, archived: false, course: true, releases: [], state: { kind: 'empty' } },
  })
  await flushPromises()
  if (kind === 'usage') {
    await view.get('[data-testid="usage-from"]').setValue('2026-10-25')
    await view.get('[data-testid="usage-to"]').setValue('2026-11-12')
  }
  await view.get(kind === 'usage' ? '[data-testid="usage-csv"]' : '[data-testid="gradebook-export"]').trigger('click')
  await flushPromises()
  return view
}

describe.each(['usage', 'gradebook'] as const)('%s CSV download', kind => {
  it.each(['', '\uFEFF'])('preserves the exact response bytes and filename (BOM %j)', async bom => {
    const source = kind === 'usage' ? 'key,sessions,executions,sessionSeconds\n项目一,3,5,90\n' : '学号,姓名,总分\r\n1001,李同学,17\r\n'
    const bytes = respond(bom + source, 'text/csv; charset=utf-8')
    await exportFile(kind)
    expect(downloadBlob).toHaveBeenCalledTimes(1)
    const [file, filename] = vi.mocked(downloadBlob).mock.calls[0]
    expect(filename).toBe(kind === 'usage' ? 'sandbox-usage-consumer-2026-10-25-2026-11-12.csv' : 'gradebook-lab-1.csv')
    const reader = new FileReader()
    const { promise, resolve } = Promise.withResolvers<Uint8Array>()
    reader.onload = () => resolve(new Uint8Array(reader.result as ArrayBuffer))
    reader.readAsArrayBuffer(file)
    expect(await promise).toEqual(bytes)
  })

  it('recovers a binary 403 problem with its request ID instead of downloading it', async () => {
    respond(JSON.stringify({ diagnosticCode: 'forbidden', detail: '无权导出', requestId: 'req-denied', retryable: false }), 'application/problem+json; charset=utf-8', 403)
    const view = await exportFile(kind)
    expect(downloadBlob).not.toHaveBeenCalled()
    const error = view.get('[role="alert"]').text()
    expect(error).toContain('无权导出')
    expect(error).toContain('req-denied')
    expect(error).toContain('当前账号没有这项操作的权限')
  })

  it.each([
    [403, 'text/html', '<html>sign-in page</html>'],
    [403, 'application/problem+json', '{bad-json'],
    [200, 'text/html', '<html>sign-in page</html>'],
    [200, 'text/csv', '\uFEFF  <!doctype html><html>login,redirect</html>'],
    [200, 'text/csv', ''],
    [200, 'text/csv', '\uFEFF\r\n'],
  ] as const)('rejects HTTP %i %s (%s) without exposing the body', async (status, type, body) => {
    respond(body, type, status)
    const view = await exportFile(kind)
    expect(downloadBlob).not.toHaveBeenCalled()
    const error = view.get('[role="alert"]').text()
    expect(error).toContain(status === 403 ? 'HTTP 403' : '没有返回 CSV')
    expect(error).not.toMatch(/sign-in page|login,redirect|bad-json/)
  })
})

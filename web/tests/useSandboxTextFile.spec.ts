import { afterEach, describe, expect, it, vi } from 'vitest'
import { useSandboxTextFile } from '@/composables/useSandboxTextFile'

const getSandboxFiles = vi.hoisted(() => vi.fn())
const putSandboxFile = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@labweaver/client-sdk')>()
  return { ...actual, getSandboxFiles, putSandboxFile }
})

const problem = (status: number, diagnosticCode: string) => ({ status, diagnosticCode, detail: 'conflict: If-Match mismatch', requestId: 'req-1', retryable: false })

/** jsdom's Blob has no text(); FileReader reads the same bytes. Executor form: the ES2020 lib has no Promise.withResolvers. */
function readBlob(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result))
    reader.onerror = () => reject(reader.error)
    reader.readAsText(blob)
  })
}

afterEach(() => {
  getSandboxFiles.mockReset()
  putSandboxFile.mockReset()
})

describe('useSandboxTextFile', () => {
  it('saves with the hash it opened as If-Match', async () => {
    getSandboxFiles.mockResolvedValueOnce({ data: { path: 'a.txt', text: 'old', sha256: 'h1' }, error: undefined })
    putSandboxFile.mockResolvedValueOnce({ data: { path: 'a.txt', sha256: 'h2', size: 3 }, error: undefined })
    const file = useSandboxTextFile(() => 'sandbox-1')
    await file.open('a.txt')
    file.draft = 'new'
    expect(await file.save()).toBe(true)
    expect(putSandboxFile.mock.calls[0][0].headers['If-Match']).toBe('h1')
    expect(file.baseSha256).toBe('h2')
    expect(file.dirty).toBe(false)
  })

  it('keeps the draft exactly as typed when the file changed meanwhile, and offers reload or overwrite', async () => {
    getSandboxFiles.mockResolvedValueOnce({ data: { path: 'a.txt', text: 'old', sha256: 'h1' }, error: undefined })
    putSandboxFile.mockResolvedValueOnce({ data: undefined, error: problem(409, 'LW_CONFLICT') })
    const file = useSandboxTextFile(() => 'sandbox-1')
    await file.open('a.txt')
    file.draft = 'my edit'
    expect(await file.save()).toBe(false)
    expect(file.state.kind).toBe('conflict')
    expect(file.draft).toBe('my edit')
    expect(file.baseSha256).toBe('h1')

    // Overwrite reads the current version's hash and writes the draft over exactly that version.
    getSandboxFiles.mockResolvedValueOnce({ data: { path: 'a.txt', text: 'theirs', sha256: 'h3' }, error: undefined })
    putSandboxFile.mockResolvedValueOnce({ data: { path: 'a.txt', sha256: 'h4', size: 7 }, error: undefined })
    expect(await file.overwrite()).toBe(true)
    expect(putSandboxFile.mock.calls[1][0].headers['If-Match']).toBe('h3')
    expect(await readBlob(putSandboxFile.mock.calls[1][0].body as Blob)).toBe('my edit')
    expect(file.state.kind).toBe('editing')
  })

  it('treats 412 as the same conflict and only drops the draft when the user reloads', async () => {
    getSandboxFiles.mockResolvedValueOnce({ data: { path: 'a.txt', text: 'old', sha256: 'h1' }, error: undefined })
    putSandboxFile.mockResolvedValueOnce({ data: undefined, error: problem(412, 'LW_CONFLICT') })
    const file = useSandboxTextFile(() => 'sandbox-1')
    await file.open('a.txt')
    file.draft = 'draft'
    await file.save()
    expect(file.state.kind).toBe('conflict')
    expect(file.draft).toBe('draft')

    getSandboxFiles.mockResolvedValueOnce({ data: { path: 'a.txt', text: 'theirs', sha256: 'h3' }, error: undefined })
    await file.reload()
    expect(file.draft).toBe('theirs')
    expect(file.baseSha256).toBe('h3')
  })

  it('keeps the draft and its key when a save fails in transit, and reuses the key on retry', async () => {
    getSandboxFiles.mockResolvedValueOnce({ data: { path: 'a.txt', text: 'old', sha256: 'h1' }, error: undefined })
    putSandboxFile.mockResolvedValueOnce({ data: undefined, error: { isAxiosError: true } })
    putSandboxFile.mockResolvedValueOnce({ data: { path: 'a.txt', sha256: 'h2', size: 5 }, error: undefined })
    const file = useSandboxTextFile(() => 'sandbox-1')
    await file.open('a.txt')
    file.draft = 'draft'
    await file.save()
    expect(file.state.kind).toBe('error')
    expect(file.draft).toBe('draft')
    await file.save()
    expect(putSandboxFile.mock.calls[1][0].headers['Idempotency-Key']).toBe(putSandboxFile.mock.calls[0][0].headers['Idempotency-Key'])
  })

  it('creates a missing file without If-Match', async () => {
    getSandboxFiles.mockResolvedValueOnce({ data: undefined, error: problem(404, 'LW_NOT_FOUND') })
    putSandboxFile.mockResolvedValueOnce({ data: { path: 'new.md', sha256: 'h1', size: 2 }, error: undefined })
    const file = useSandboxTextFile(() => 'sandbox-1')
    await file.open('new.md')
    file.draft = 'hi'
    await file.save()
    expect(putSandboxFile.mock.calls[0][0].headers['If-Match']).toBeUndefined()
  })
})

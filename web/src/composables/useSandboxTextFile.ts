import { computed, reactive, ref } from 'vue'
import { getSandboxFiles, putSandboxFile } from '@labweaver/client-sdk'
import type { FileText } from '@labweaver/client-sdk'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'

export type TextFileState =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'editing' }
  | { kind: 'saving' }
  /** The file changed on the sandbox since it was opened; the draft is kept unchanged. */
  | { kind: 'conflict'; diagnostic: DiagnosticViewModel }
  | { kind: 'error'; diagnostic: DiagnosticViewModel }

function isFileText(value: unknown): value is FileText {
  const body = value as Partial<FileText> | null
  return Boolean(body) && typeof body?.text === 'string' && typeof body?.sha256 === 'string'
}

/**
 * Edit one UTF-8 text file (up to 1 MiB, the `view=text` limit). A save sends
 * the content hash read when the file was opened as `If-Match`; if the file
 * changed meanwhile the sandbox refuses the write, the draft stays exactly as
 * typed, and the user decides: reload the current file (dropping the draft)
 * or overwrite it with the draft.
 */
export function useSandboxTextFile(sandboxId: () => string) {
  const path = ref<string | null>(null)
  /** Hash of the version the draft is based on; null for a new file. */
  const baseSha256 = ref<string | null>(null)
  const original = ref('')
  const draft = ref('')
  const state = ref<TextFileState>({ kind: 'idle' })
  /** Key of the save attempt whose outcome is not known yet, reused when the same draft is saved again. */
  let pendingSave: { key: string; text: string; base: string | null } | null = null

  const dirty = computed(() => draft.value !== original.value)

  async function open(target: string) {
    path.value = target
    state.value = { kind: 'loading' }
    const result = await getSandboxFiles({ path: { id: sandboxId() }, query: { path: target, view: 'text' } })
    if (path.value !== target) return
    if (result.error) {
      const problem = extractProblemDetails(result.error)
      if (problem?.status === 404) {
        // A new file: the first save creates it without If-Match.
        baseSha256.value = null
        original.value = ''
        draft.value = ''
        state.value = { kind: 'editing' }
        return
      }
      state.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SANDBOX_FILE_READ_FAILED', '读取文件失败。') }
      return
    }
    if (!isFileText(result.data)) {
      state.value = { kind: 'error', diagnostic: makeDiagnostic('SANDBOX_FILE_NOT_TEXT', '该路径不是可编辑的文本文件。', false) }
      return
    }
    baseSha256.value = result.data.sha256
    original.value = result.data.text
    draft.value = result.data.text
    pendingSave = null
    state.value = { kind: 'editing' }
  }

  async function write(ifMatch: string | null) {
    const target = path.value
    if (!target || state.value.kind === 'saving') return false
    const text = draft.value
    const key = pendingSave && pendingSave.text === text && pendingSave.base === ifMatch ? pendingSave.key : idempotencyKey()
    pendingSave = { key, text, base: ifMatch }
    state.value = { kind: 'saving' }
    const result = await putSandboxFile({
      path: { id: sandboxId() },
      query: { path: target },
      headers: { 'Idempotency-Key': key, ...(ifMatch ? { 'If-Match': ifMatch } : {}) },
      body: new Blob([text], { type: 'text/plain;charset=utf-8' }),
    })
    if (path.value !== target) return false
    if (result.error) {
      const status = extractProblemDetails(result.error)?.status
      if (typeof status === 'number' && status < 500) pendingSave = null
      state.value = status === 409 || status === 412
        ? { kind: 'conflict', diagnostic: diagnosticFromError(result.error, 'SANDBOX_FILE_CHANGED', '文件已被其他操作修改。', false) }
        : { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SANDBOX_FILE_WRITE_FAILED', '保存文件失败。') }
      return false
    }
    pendingSave = null
    baseSha256.value = result.data.sha256
    original.value = text
    state.value = { kind: 'editing' }
    return true
  }

  /** Save the draft over the version it was opened from. */
  function save() {
    return write(baseSha256.value)
  }

  /**
   * After a conflict: read the current file's hash and save the draft over
   * it. Another change between the read and this write is refused again.
   */
  async function overwrite() {
    const target = path.value
    if (!target) return false
    const result = await getSandboxFiles({ path: { id: sandboxId() }, query: { path: target, view: 'text' } })
    if (path.value !== target) return false
    if (result.error || !isFileText(result.data)) {
      const status = extractProblemDetails(result.error)?.status
      if (status === 404) return write(null)
      state.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SANDBOX_FILE_READ_FAILED', '读取文件当前版本失败，草稿已保留。') }
      return false
    }
    return write(result.data.sha256)
  }

  /** Drop the draft and show the file as it is now. */
  function reload() {
    return path.value ? open(path.value) : Promise.resolve()
  }

  function close() {
    path.value = null
    baseSha256.value = null
    original.value = ''
    draft.value = ''
    pendingSave = null
    state.value = { kind: 'idle' }
  }

  return reactive({ path, baseSha256, original, draft, state, dirty, open, save, overwrite, reload, close })
}

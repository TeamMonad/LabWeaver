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
  | { kind: 'conflict'; diagnostic: DiagnosticViewModel }
  | { kind: 'error'; diagnostic: DiagnosticViewModel }
function isFileText(value: unknown): value is FileText {
  const body = value as Partial<FileText> | null
  return Boolean(body) && typeof body?.text === 'string' && typeof body?.sha256 === 'string'
}
export function useSandboxTextFile(sandboxId: () => string) {
  const path = ref<string | null>(null)
  const baseSha256 = ref<string | null>(null)
  const original = ref('')
  const draft = ref('')
  const state = ref<TextFileState>({ kind: 'idle' })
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
  function save() {
    return write(baseSha256.value)
  }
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

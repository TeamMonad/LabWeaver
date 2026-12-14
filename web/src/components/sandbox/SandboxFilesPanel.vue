<template>
  <section class="files-panel" aria-labelledby="sandbox-files-title">
    <header class="panel-header">
      <h2 id="sandbox-files-title">文件</h2>
      <nav class="breadcrumb" aria-label="当前目录">
        <button type="button" class="text-button small" @click="enter('')">/workspace</button>
        <template v-for="crumb in breadcrumbs" :key="crumb.path">
          <span aria-hidden="true">/</span>
          <button type="button" class="text-button small" @click="enter(crumb.path)">{{ crumb.name }}</button>
        </template>
      </nav>
    </header>
    <div class="file-actions">
      <template v-if="writable">
        <label class="tonal-button small upload-button" :aria-disabled="upload.kind === 'uploading'">
          <SvgIcon name="upload" size="sm" aria-hidden="true" />
          <span>上传文件</span>
          <input
            type="file"
            class="visually-hidden"
            :disabled="upload.kind === 'uploading'"
            data-testid="sandbox-upload-input"
            @change="onFileChosen"
          />
        </label>
        <form class="new-file" @submit.prevent="openNewFile">
          <input v-model.trim="newFileName" class="text-input" placeholder="新文本文件名，如 notes.md" aria-label="新文本文件名" />
          <button type="submit" class="outlined-button small" :disabled="!newFileName">新建文本文件</button>
        </form>
      </template>
      <button type="button" class="text-button small" :disabled="loading" @click="load()">刷新</button>
    </div>
    <div v-if="upload.kind !== 'idle'" class="upload-status" role="status" data-testid="sandbox-upload-status">
      <template v-if="upload.kind === 'uploading'">
        <span>正在上传 {{ upload.path }}</span>
        <progress v-if="upload.percent !== null" :value="upload.percent" max="100">{{ upload.percent }}%</progress>
        <span v-if="upload.percent !== null">{{ upload.percent }}%</span>
        <span v-else>已发送 {{ formatBytes(upload.loaded) }}</span>
        <button type="button" class="text-button small" @click="cancelUpload">取消</button>
      </template>
      <template v-else-if="upload.kind === 'done'">
        <span>已上传 {{ upload.path }}（{{ formatBytes(upload.size) }}，SHA-256 <code>{{ truncateSha256(upload.sha256) }}</code>）</span>
      </template>
      <DiagnosticBanner v-else :diagnostic="upload.diagnostic" />
    </div>
    <DiagnosticBanner v-if="refreshDiagnostic" :diagnostic="refreshDiagnostic" severity="warning" @retry="load(true)" />
    <AsyncStateView :state="listing" empty-text="目录为空。" @retry="load()">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" key-field="path" aria-label="目录内容">
          <template #name="{ row }">
            <button v-if="row.type === 'directory'" type="button" class="text-button small" @click="enter(row.path)">
              <SvgIcon name="folder" size="sm" aria-hidden="true" />
              <span>{{ row.name }}/</span>
            </button>
            <span v-else class="file-name">
              <SvgIcon name="description" size="sm" aria-hidden="true" />
              <span>{{ row.name }}</span>
            </span>
          </template>
          <template #size="{ row }">{{ row.type === 'directory' ? '—' : formatBytes(row.size) }}</template>
          <template #modifiedAt="{ row }">{{ formatTimestamp(row.modifiedAt) }}</template>
          <template #actions="{ row }">
            <span v-if="row.type !== 'directory'" class="row-actions">
              <button type="button" class="text-button small" @click="download(row)">下载</button>
              <button v-if="writable" type="button" class="text-button small" :disabled="row.size > TEXT_LIMIT" :title="row.size > TEXT_LIMIT ? '超过 1 MiB 的文件不能在页面中编辑' : undefined" @click="editor.open(row.path)">编辑</button>
              <button v-if="writable && canPublish" type="button" class="text-button small" @click="$emit('publish', row.path)">发布为产物</button>
            </span>
          </template>
        </DataTable>
        <div v-if="nextCursor" class="load-more">
          <button type="button" class="outlined-button small" :disabled="loadingMore || loading" @click="loadMore">加载更多</button>
        </div>
      </template>
    </AsyncStateView>
    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
    <section v-if="editor.path" class="editor md-card-filled" aria-labelledby="sandbox-editor-title">
      <header class="panel-header">
        <h3 id="sandbox-editor-title">编辑 {{ editor.path }}</h3>
        <span v-if="editor.dirty" class="editor-dirty">有未保存的修改</span>
      </header>
      <div v-if="editor.state.kind === 'loading'" role="status">读取文件…</div>
      <template v-else>
        <textarea
          v-model="editor.draft"
          class="text-input editor-text"
          rows="16"
          spellcheck="false"
          :readonly="!writable"
          aria-label="文件内容"
          data-testid="sandbox-editor-text"
          @keydown="onEditorKeydown"
        />
        <div v-if="editor.state.kind === 'conflict'" class="editor-conflict" role="alert" data-testid="sandbox-editor-conflict">
          <p>文件在打开后已被修改（可能来自命令或终端），这次保存没有写入。你的草稿仍保留在上面。</p>
          <div class="editor-buttons">
            <button type="button" class="filled-button small" @click="overwriteEditor">用我的草稿覆盖当前文件</button>
            <button type="button" class="outlined-button small" @click="editor.reload()">放弃草稿，载入当前文件</button>
          </div>
        </div>
        <DiagnosticBanner v-else-if="editor.state.kind === 'error'" :diagnostic="editor.state.diagnostic" @retry="saveEditor" />
        <div class="editor-buttons">
          <button type="button" class="filled-button small" :disabled="!writable || editor.state.kind === 'saving' || editor.state.kind === 'conflict'" data-testid="sandbox-editor-save" @click="saveEditor">
            {{ editor.state.kind === 'saving' ? '保存中…' : '保存' }}
          </button>
          <button type="button" class="text-button small" @click="closeEditor">关闭</button>
        </div>
      </template>
    </section>
    <ConfirmDialog
      :open="confirmClose"
      title="关闭编辑器？"
      description="草稿尚未保存，关闭将丢弃未保存的修改。"
      confirm-text="丢弃并关闭"
      severity="warning"
      @confirm="discardAndClose"
      @cancel="confirmClose = false"
    />
  </section>
</template>
<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { getSandboxFiles, putSandboxFile } from '@labweaver/client-sdk'
import type { FileEntry, FileList as SandboxFileList } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { useSandboxTextFile } from '@/composables/useSandboxTextFile'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatBytes, formatTimestamp, idempotencyKey, truncateSha256 } from '@/utils/format'
import { downloadBlob, joinWorkspacePath } from '@/utils/sandbox'
const props = defineProps<{
  sandboxId: string
  writable: boolean
  canPublish: boolean
  revision?: number
}>()
const emit = defineEmits<{ publish: [path: string]; activity: [] }>()
const TEXT_LIMIT = 1024 * 1024
type UploadState =
  | { kind: 'idle' }
  | { kind: 'uploading'; path: string; percent: number | null; loaded: number }
  | { kind: 'done'; path: string; size: number; sha256: string }
  | { kind: 'error'; diagnostic: DiagnosticViewModel }
const directory = ref('')
const listing = ref<AsyncState<FileEntry[]>>({ kind: 'idle' })
const loading = ref(false)
const refreshDiagnostic = ref<DiagnosticViewModel | null>(null)
const nextCursor = ref<string | null>(null)
const loadingMore = ref(false)
const upload = ref<UploadState>({ kind: 'idle' })
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const newFileName = ref('')
const confirmClose = ref(false)
let uploadAbort: AbortController | null = null
let listGeneration = 0
const editor = useSandboxTextFile(() => props.sandboxId)
const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'size', title: '大小', align: 'end' },
  { key: 'modifiedAt', title: '修改时间' },
  { key: 'actions', title: '操作' },
]
const breadcrumbs = computed(() => {
  const parts = directory.value ? directory.value.split('/') : []
  return parts.map((name, index) => ({ name, path: parts.slice(0, index + 1).join('/') }))
})
function isFileList(value: unknown): value is SandboxFileList {
  return Boolean(value) && Array.isArray((value as SandboxFileList).entries)
}
async function readPage(cursor: string | null) {
  return getSandboxFiles({
    path: { id: props.sandboxId },
    query: { path: directory.value || '.', view: 'list', limit: 200, ...(cursor ? { cursor } : {}) },
  })
}
async function load(background = false) {
  const generation = ++listGeneration
  const keepListing = background && (listing.value.kind === 'success' || listing.value.kind === 'empty')
  refreshDiagnostic.value = null
  loading.value = true
  if (!keepListing) {
    listing.value = { kind: 'loading', message: '读取目录…' }
    nextCursor.value = null
  }
  const result = await readPage(null)
  if (generation !== listGeneration) return
  loading.value = false
  if (result.error || !isFileList(result.data)) {
    const diagnostic = diagnosticFromError(result.error, 'SANDBOX_FILES_LIST_FAILED', '读取目录失败。')
    if (keepListing) refreshDiagnostic.value = { ...diagnostic, message: `目录刷新失败，仍显示上次读取的内容。${diagnostic.message}` }
    else listing.value = { kind: 'error', diagnostic }
    return
  }
  nextCursor.value = result.data.nextCursor ?? null
  listing.value = result.data.entries.length > 0 ? { kind: 'success', data: result.data.entries } : { kind: 'empty' }
}
async function loadMore() {
  const cursor = nextCursor.value
  const loaded = listing.value
  if (!cursor || loadingMore.value || loaded.kind !== 'success') return
  const generation = listGeneration
  loadingMore.value = true
  try {
    const result = await readPage(cursor)
    if (generation !== listGeneration) return
    if (result.error || !isFileList(result.data)) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_FILES_LIST_MORE_FAILED', '读取更多目录内容失败。')
      return
    }
    nextCursor.value = result.data.nextCursor ?? null
    listing.value = { kind: 'success', data: [...loaded.data, ...result.data.entries] }
  } finally {
    loadingMore.value = false
  }
}
function enter(path: string) {
  directory.value = path
}
async function onFileChosen(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file || !props.writable) return
  const path = joinWorkspacePath(directory.value, file.name)
  uploadAbort = new AbortController()
  upload.value = { kind: 'uploading', path, percent: null, loaded: 0 }
  const result = await putSandboxFile({
    path: { id: props.sandboxId },
    query: { path },
    headers: { 'Idempotency-Key': idempotencyKey() },
    body: file,
    signal: uploadAbort.signal,
    timeout: 0,
    onUploadProgress: (progress) => {
      if (upload.value.kind !== 'uploading') return
      upload.value = {
        kind: 'uploading',
        path,
        loaded: progress.loaded,
        percent: progress.total ? Math.min(100, Math.floor((progress.loaded / progress.total) * 100)) : null,
      }
    },
  })
  uploadAbort = null
  if (result.error) {
    upload.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SANDBOX_FILE_UPLOAD_FAILED', '上传失败；原文件未被覆盖。') }
    return
  }
  upload.value = { kind: 'done', path: result.data.path, size: result.data.size, sha256: result.data.sha256 }
  emit('activity')
  void load(true)
}
function cancelUpload() {
  uploadAbort?.abort()
}
async function download(entry: FileEntry) {
  actionDiagnostic.value = null
  const result = await getSandboxFiles({ path: { id: props.sandboxId }, query: { path: entry.path, view: 'content' }, timeout: 0 })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_FILE_DOWNLOAD_FAILED', '下载文件失败。')
    return
  }
  if (!(result.data instanceof Blob)) {
    actionDiagnostic.value = makeDiagnostic('SANDBOX_FILE_DOWNLOAD_INVALID', '平台返回的文件内容无效。', false)
    return
  }
  downloadBlob(result.data, entry.name)
}
function openNewFile() {
  if (!newFileName.value) return
  void editor.open(joinWorkspacePath(directory.value, newFileName.value))
  newFileName.value = ''
}
function afterWrite(saved: boolean) {
  if (!saved) return
  emit('activity')
  void load(true)
}
async function saveEditor() {
  afterWrite(await editor.save())
}
async function overwriteEditor() {
  afterWrite(await editor.overwrite())
}
function closeEditor() {
  if (editor.dirty) {
    confirmClose.value = true
    return
  }
  editor.close()
}
function discardAndClose() {
  confirmClose.value = false
  editor.close()
}
function onEditorKeydown(event: KeyboardEvent) {
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
    event.preventDefault()
    if (props.writable && editor.state.kind !== 'saving' && editor.state.kind !== 'conflict') {
      void saveEditor()
    }
    return
  }
  if (event.key === 'Tab' && props.writable) {
    event.preventDefault()
    const target = event.target as HTMLTextAreaElement
    const start = target.selectionStart
    const end = target.selectionEnd
    editor.draft = `${editor.draft.slice(0, start)}  ${editor.draft.slice(end)}`
    requestAnimationFrame(() => {
      target.selectionStart = target.selectionEnd = start + 2
    })
  }
}
watch([() => props.sandboxId, directory, () => props.revision], ([id, path], [oldId, oldPath]) => {
  void load(id === oldId && path === oldPath)
}, { immediate: true })
</script>
<style scoped>
.files-panel { display: grid; gap: var(--space-3); }
.panel-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
}
.panel-header h2, .panel-header h3 { font: var(--md-sys-title-medium); }
.breadcrumb, .file-actions, .new-file, .upload-status, .row-actions, .editor-buttons, .file-name {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.new-file .text-input { width: 240px; }
.upload-button { cursor: pointer; }
.upload-status { font: var(--md-sys-body-small); }
.load-more { display: flex; justify-content: center; margin-top: var(--space-2); }
.editor { display: grid; gap: var(--space-3); padding: var(--space-4); }
.editor-text { font-family: var(--md-sys-font-family-mono); font-size: 13px; }
.editor-dirty { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.editor-conflict {
  display: grid;
  gap: var(--space-2);
  padding: var(--space-3);
  border: 1px solid var(--md-sys-color-error);
  border-radius: var(--md-sys-shape-small);
  color: var(--md-sys-color-on-surface);
}
</style>

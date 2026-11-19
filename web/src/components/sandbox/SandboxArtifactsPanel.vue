<template>
  <section class="artifacts-panel" aria-labelledby="sandbox-artifacts-title">
    <h2 id="sandbox-artifacts-title">产物</h2>
    <p class="panel-note">发布会冻结所选文件的当前内容。产物独立于会话保留，会话删除后在保留期内仍可下载；到期后不可再下载。</p>

    <form v-if="canPublish" class="publish-form" @submit.prevent="publish">
      <label class="field">
        <span class="field-label">要发布的文件（相对 /workspace，每行一个）</span>
        <textarea v-model="pathsText" class="text-input mono" rows="3" placeholder="summary.csv&#10;chart.png" data-testid="sandbox-publish-paths" />
      </label>
      <label class="field retention">
        <span class="field-label">保留时间（秒，可选，默认 7 天）</span>
        <input v-model.trim="retentionText" class="text-input" inputmode="numeric" />
      </label>
      <p v-if="formError" class="form-error" role="alert">{{ formError }}</p>
      <div>
        <button type="submit" class="filled-button small" :disabled="publishing" data-testid="sandbox-publish">
          {{ publishing ? '发布中…' : '发布' }}
        </button>
      </div>
      <DiagnosticBanner v-if="publishDiagnostic" :diagnostic="publishDiagnostic" />
    </form>

    <AsyncStateView :state="artifacts" empty-text="还没有发布的产物。" @retry="load">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="已发布产物">
          <template #name="{ row }">{{ row.name }}</template>
          <template #size="{ row }">{{ formatBytes(row.size) }}</template>
          <template #sha256="{ row }"><code :title="row.sha256">{{ truncateSha256(row.sha256) }}</code></template>
          <template #expiresAt="{ row }">
            <span :class="{ expired: isExpired(row) }">{{ formatTimestamp(row.expiresAt) }}{{ isExpired(row) ? '（已到期）' : '' }}</span>
          </template>
          <template #actions="{ row }">
            <span class="row-actions">
              <button type="button" class="text-button small" :disabled="isExpired(row)" @click="download(row)">下载</button>
              <button v-if="previewable(row)" type="button" class="text-button small" :disabled="isExpired(row)" @click="openPreview(row)">预览</button>
              <button v-if="canDelete" type="button" class="text-button small error" :disabled="deleting" :data-testid="`sandbox-artifact-delete-${row.artifactId}`" @click="pendingDelete = row">删除</button>
            </span>
          </template>
        </DataTable>
        <div v-if="nextCursor" class="load-more">
          <button type="button" class="outlined-button small" @click="loadMore">加载更多</button>
        </div>
      </template>
    </AsyncStateView>
    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />

    <section v-if="preview" class="preview md-card-filled" aria-labelledby="artifact-preview-title">
      <header class="preview-header">
        <h3 id="artifact-preview-title">{{ preview.name }}</h3>
        <button type="button" class="text-button small" @click="closePreview">关闭预览</button>
      </header>
      <img v-if="preview.kind === 'image'" :src="preview.url" :alt="preview.name" class="preview-image" />
      <pre v-else class="preview-text">{{ preview.text }}</pre>
      <p v-if="preview.kind === 'text' && preview.truncated" class="panel-note">只预览前 256 KiB。</p>
    </section>

    <ConfirmDialog
      :open="pendingDelete !== null"
      :title="`删除产物 ${pendingDelete?.name ?? ''}？`"
      :description="ARTIFACT_DELETE_DESCRIPTION"
      confirm-text="删除"
      severity="error"
      @confirm="runDelete"
      @cancel="pendingDelete = null"
    />
  </section>
</template>

<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue'
import { downloadArtifact, listSandboxArtifacts, publishSandboxArtifacts } from '@labweaver/client-sdk'
import type { Artifact } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { ARTIFACT_DELETE_DESCRIPTION, removeArtifact } from '@/utils/artifacts'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatBytes, formatTimestamp, idempotencyKey, truncateSha256 } from '@/utils/format'
import { downloadBlob } from '@/utils/sandbox'

const props = defineProps<{
  sandboxId: string
  /** Publishing reads the live /workspace, so it needs a writer and a ready session. */
  canPublish: boolean
  /** Deleting is a Resource operation on the artifact; any writer may do it whatever the session status. */
  canDelete: boolean
}>()

/** `activity`: publishing went through the sandbox proxy and moved last activity; the page reloads it. Deletes do not. */
const emit = defineEmits<{ activity: [] }>()

const PREVIEW_TEXT_BYTES = 256 * 1024
const PREVIEW_IMAGE_BYTES = 20 * 1024 * 1024

type Preview =
  | { kind: 'image'; name: string; url: string }
  | { kind: 'text'; name: string; text: string; truncated: boolean }

const pathsText = ref('')
const retentionText = ref('')
const formError = ref('')
const publishing = ref(false)
const publishDiagnostic = ref<DiagnosticViewModel | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const artifacts = ref<AsyncState<Artifact[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const preview = ref<Preview | null>(null)
const pendingDelete = ref<Artifact | null>(null)
const deleting = ref(false)
let seen = new Set<string>()
let generation = 0

const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'mediaType', title: '类型' },
  { key: 'size', title: '大小', align: 'end' },
  { key: 'sha256', title: 'SHA-256' },
  { key: 'expiresAt', title: '到期' },
  { key: 'actions', title: '操作' },
]

function isExpired(artifact: Artifact) {
  return Date.parse(artifact.expiresAt) <= Date.now()
}

function previewable(artifact: Artifact) {
  if (artifact.mediaType.startsWith('image/')) return artifact.size <= PREVIEW_IMAGE_BYTES
  return artifact.mediaType.startsWith('text/') || ['application/json', 'text/csv', 'text/markdown'].includes(artifact.mediaType)
}

async function load() {
  const current = ++generation
  seen = new Set<string>()
  artifacts.value = { kind: 'loading', message: '加载产物…' }
  try {
    const page = await readCursorPage((cursor) => listSandboxArtifacts({ path: { id: props.sandboxId }, query: { limit: 50, ...(cursor ? { cursor } : {}) } }), undefined, seen)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    artifacts.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    if (current !== generation) return
    artifacts.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'SANDBOX_ARTIFACTS_LIST_FAILED', '加载产物失败。') }
  }
}

async function loadMore() {
  const cursor = nextCursor.value
  const loaded = artifacts.value
  if (!cursor || loaded.kind !== 'success') return
  const current = generation
  try {
    const page = await readCursorPage((next) => listSandboxArtifacts({ path: { id: props.sandboxId }, query: { limit: 50, ...(next ? { cursor: next } : {}) } }), cursor, seen)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    artifacts.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    if (current === generation) actionDiagnostic.value = diagnosticFromError(error, 'SANDBOX_ARTIFACTS_LIST_MORE_FAILED', '加载更多产物失败。')
  }
}

/** Publish the given paths; the files view hands single paths here. */
function addPath(path: string) {
  const lines = pathsText.value.split('\n').map((line) => line.trim()).filter(Boolean)
  if (!lines.includes(path)) lines.push(path)
  pathsText.value = lines.join('\n')
}

async function publish() {
  formError.value = ''
  publishDiagnostic.value = null
  const paths = pathsText.value.split('\n').map((line) => line.trim().replace(/^\/workspace\/?/, '')).filter(Boolean)
  if (paths.length === 0) {
    formError.value = '请至少填写一个文件路径。'
    return
  }
  let retentionSeconds: number | undefined
  if (retentionText.value) {
    if (!/^\d+$/.test(retentionText.value) || Number(retentionText.value) <= 0) {
      formError.value = '保留时间必须是正整数秒。'
      return
    }
    retentionSeconds = Number(retentionText.value)
  }
  publishing.value = true
  try {
    const result = await publishSandboxArtifacts({
      path: { id: props.sandboxId },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { paths, ...(retentionSeconds === undefined ? {} : { retentionSeconds }) },
    })
    if (result.error) {
      publishDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_ARTIFACT_PUBLISH_FAILED', '发布失败，未生成产物。')
      return
    }
    pathsText.value = ''
    emit('activity')
    await load()
  } finally {
    publishing.value = false
  }
}

/** Each download asks the stable download path again; it re-authorizes and follows a fresh short-lived link. */
async function fetchArtifact(artifact: Artifact): Promise<Blob | null> {
  actionDiagnostic.value = null
  // The SDK reads the download (after the authenticated redirect) as Blob.
  const result = await downloadArtifact({ path: { artifactId: artifact.artifactId }, timeout: 0 })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_ARTIFACT_DOWNLOAD_FAILED', '下载产物失败。')
    return null
  }
  if (!(result.data instanceof Blob)) {
    actionDiagnostic.value = makeDiagnostic('SANDBOX_ARTIFACT_DOWNLOAD_INVALID', '平台返回的产物内容无效。', false)
    return null
  }
  return result.data
}

async function download(artifact: Artifact) {
  const blob = await fetchArtifact(artifact)
  if (blob) downloadBlob(blob, artifact.name)
}

async function openPreview(artifact: Artifact) {
  const blob = await fetchArtifact(artifact)
  if (!blob) return
  closePreview()
  if (artifact.mediaType.startsWith('image/')) {
    preview.value = { kind: 'image', name: artifact.name, url: URL.createObjectURL(blob) }
    return
  }
  const text = await blob.slice(0, PREVIEW_TEXT_BYTES).text()
  preview.value = { kind: 'text', name: artifact.name, text, truncated: blob.size > PREVIEW_TEXT_BYTES }
}

function closePreview() {
  if (preview.value?.kind === 'image') URL.revokeObjectURL(preview.value.url)
  preview.value = null
}

async function runDelete() {
  const artifact = pendingDelete.value
  pendingDelete.value = null
  if (!artifact) return
  actionDiagnostic.value = null
  deleting.value = true
  try {
    const failure = await removeArtifact(artifact.artifactId)
    if (failure) {
      actionDiagnostic.value = failure
      return
    }
    if (preview.value?.name === artifact.name) closePreview()
    await load()
  } finally {
    deleting.value = false
  }
}

watch(() => props.sandboxId, () => { void load() }, { immediate: true })
onBeforeUnmount(closePreview)

defineExpose({ addPath })
</script>

<style scoped>
.artifacts-panel {
  display: grid;
  gap: var(--space-3);
}

.artifacts-panel h2 {
  font: var(--md-sys-title-medium);
}

.panel-note {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.publish-form {
  display: grid;
  gap: var(--space-3);
  max-width: 640px;
}

.field {
  display: grid;
  gap: var(--space-1);
}

.field-label {
  font: var(--md-sys-label-large);
}

.retention {
  max-width: 280px;
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}

.form-error {
  color: var(--md-sys-color-error);
}

.row-actions {
  display: flex;
  gap: var(--space-1);
}

.expired {
  color: var(--md-sys-color-on-surface-variant);
}

.load-more {
  display: flex;
  justify-content: center;
  margin-top: var(--space-2);
}

.preview {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-4);
}

.preview-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.preview-header h3 {
  font: var(--md-sys-title-small);
}

.preview-image {
  max-height: 480px;
  object-fit: contain;
  background: var(--md-sys-color-surface);
}

.preview-text {
  max-height: 480px;
  overflow: auto;
  padding: var(--space-3);
  background: var(--md-sys-color-surface);
  font-size: 12px;
  white-space: pre-wrap;
}
</style>

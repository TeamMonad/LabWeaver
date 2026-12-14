<template>
  <section
    class="lw-form"
    aria-label="导出产物"
  >
    <div class="lw-actions">
      <button
        type="button"
        class="text-button small"
        :disabled="loading || !!downloading"
        @click="loadHistory"
      >
        {{ history ? '刷新历史导出' : '查看历史导出' }}
      </button>
      <span class="lw-hint">仅显示保留期内的产物。</span>
    </div>
    <DiagnosticBanner
      v-if="failure"
      :diagnostic="failure"
      :retryable="false"
    />
    <p v-if="loading">
      正在核对产物…
    </p>
    <p v-else-if="history && !files.length && !failure">
      暂无可下载的导出。
    </p>
    <ul
      v-if="files.length"
      class="files"
    >
      <li
        v-for="file in files"
        :key="file.artifactId"
      >
        <div class="lw-actions">
          <strong>{{ file.name }}</strong>
          <span>{{ formatBytes(file.size) }}</span>
          <button
            type="button"
            class="tonal-button small"
            :disabled="!!downloading || expired(file)"
            :aria-label="`下载 ${file.name}，产物 ${file.artifactId}`"
            @click="download(file)"
          >
            {{ expired(file) ? '已过期' : '下载' }}
          </button>
        </div>
        <p class="lw-hint">
          {{ formatTimestamp(file.createdAt) }} 创建 · {{ formatTimestamp(file.expiresAt) }} 到期
        </p>
        <details>
          <summary>核对产物 ID 与 SHA-256</summary>
          <p>产物 ID：<code>{{ file.artifactId }}</code></p>
          <p>SHA-256：<code>{{ file.sha256 }}</code></p>
        </details>
      </li>
    </ul>
    <div
      v-if="downloading"
      class="lw-actions"
    >
      <progress
        :value="loaded"
        :max="downloading.size"
        aria-label="下载进度"
      />
      <span>已接收 {{ formatBytes(loaded) }}</span>
      <button
        type="button"
        class="text-button small"
        @click="transfer?.abort()"
      >
        取消下载
      </button>
    </div>
    <p
      v-if="notice"
      role="status"
    >
      {{ notice }}
    </p>
  </section>
</template>
<script setup lang="ts">
import { onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { downloadArtifact, getArtifact, listResourceArtifacts, type Artifact, type Resource } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatBytes, formatTimestamp } from '@/utils/format'
import { downloadBlob } from '@/utils/sandbox'

const props = defineProps<{ resource: Resource; filename: string; artifactId: string }>()
const emit = defineEmits<{ transferring: [busy: boolean] }>()
const files = shallowRef<Artifact[]>([])
const history = ref(false)
const failure = shallowRef<DiagnosticViewModel>()
const loading = ref(false)
const downloading = shallowRef<Artifact>()
const loaded = ref(0)
const notice = ref('')
let transfer: AbortController | undefined
let lookup: AbortController | undefined
function matches(file: Artifact) {
  return file.resourceId === props.resource.resourceId && file.projectId === props.resource.projectId && file.name === props.filename
}
function expired(file: Artifact) {
  return !(Date.parse(file.expiresAt) > Date.now())
}
async function loadHistory() {
  history.value = true
  await load('')
}
async function load(artifactId: string) {
  lookup?.abort()
  lookup = new AbortController()
  const { signal } = lookup
  loading.value = true
  failure.value = undefined
  notice.value = ''
  try {
    if (!artifactId) {
      const page = await collectCursorPages((cursor) => listResourceArtifacts({
        path: { id: props.resource.resourceId }, query: { limit: 50, ...(cursor ? { cursor } : {}) }, signal,
      }))
      if (!signal.aborted) files.value = page.items.filter((file) => matches(file) && !expired(file))
      return
    }
    const result = await getArtifact({ path: { artifactId }, signal })
    if (signal.aborted) return
    if (result.error) throw result.error
    if (result.data.artifactId !== artifactId || !matches(result.data)) {
      failure.value = makeDiagnostic('EXPORT_ARTIFACT_MISMATCH', '产物与当前项目、资源或导出格式不符，已阻止下载。')
      return
    }
    files.value = [result.data, ...files.value.filter((file) => file.artifactId !== artifactId)]
  } catch (error) {
    if (!signal.aborted) failure.value = diagnosticFromError(error, 'EXPORT_ARTIFACT_READ_FAILED', '核对产物失败，请刷新历史导出。')
  } finally {
    if (!signal.aborted) loading.value = false
  }
}
async function download(file: Artifact) {
  if (downloading.value || !matches(file)) return
  if (expired(file)) {
    failure.value = makeDiagnostic('EXPORT_EXPIRED', '产物已过期，请重新导出。')
    return
  }
  failure.value = undefined
  notice.value = ''
  loaded.value = 0
  downloading.value = file
  transfer = new AbortController()
  const { signal } = transfer
  emit('transferring', true)
  try {
    const result = await downloadArtifact({
      path: { artifactId: file.artifactId }, timeout: 0, signal,
      onDownloadProgress: (event) => { if (!signal.aborted) loaded.value = event.loaded },
    })
    if (signal.aborted) return
    if (result.error !== undefined) {
      const status = result.response?.status ?? result.status
      const message = status === 403 ? '没有下载该产物的权限。' : status === 404 || status === 410
        ? '产物已删除或过期，请刷新历史导出。' : '下载失败，请检查网络后重新下载。'
      failure.value = diagnosticFromError(result.error, 'EXPORT_DOWNLOAD_FAILED', message)
      return
    }
    if (!(result.data instanceof Blob) || result.data.size !== file.size) {
      failure.value = makeDiagnostic('EXPORT_DOWNLOAD_INCOMPLETE', '文件大小与产物记录不一致，未保存。请重新下载。')
      return
    }
    downloadBlob(result.data, file.name)
    notice.value = '已交给浏览器保存。请核对下载记录和 SHA-256。'
  } catch (error) {
    if (!signal.aborted) failure.value = diagnosticFromError(error, 'EXPORT_DOWNLOAD_FAILED', '下载失败，请重新下载。')
  } finally {
    if (signal.aborted) notice.value = '已取消下载。'
    downloading.value = undefined
    emit('transferring', false)
  }
}
watch(() => props.artifactId, (id) => { if (id) void load(id) }, { immediate: true })
onBeforeUnmount(() => {
  lookup?.abort()
  transfer?.abort()
})
</script>
<style scoped>
.files { display: grid; gap: var(--space-3); list-style: none; }
li { display: grid; gap: var(--space-1); }
summary { cursor: pointer; color: var(--md-sys-color-primary); }
progress { accent-color: var(--md-sys-color-primary); }
</style>

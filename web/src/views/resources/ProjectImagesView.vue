<template>
  <div class="project-images-view">
    <header class="page-header">
      <h1>项目镜像</h1>
      <p>上传和管理本项目的容器镜像与 VM 磁盘。平台镜像只读，不可删除或修改。</p>
    </header>
    <section class="md-card form-card" aria-labelledby="upload-title">
      <h2 id="upload-title">上传镜像</h2>
      <form class="wizard" novalidate @submit.prevent="submit">
        <fieldset class="field">
          <legend class="field-label">类型</legend>
          <div class="checks">
            <label class="checkbox">
              <input v-model="form.kind" type="radio" value="container" name="image-kind" data-testid="kind-container" />
              <span>容器镜像</span>
            </label>
            <label class="checkbox">
              <input v-model="form.kind" type="radio" value="vm_disk" name="image-kind" data-testid="kind-vm-disk" />
              <span>VM 磁盘</span>
            </label>
          </div>
        </fieldset>
        <label class="field">
          <span class="field-label">名称</span>
          <input v-model="form.name" class="text-input" data-testid="image-name" />
          <span v-if="errors.name" class="field-error">{{ errors.name }}</span>
        </label>
        <label class="field">
          <span class="field-label">格式</span>
          <AppSelect v-model="form.uploadFormat" aria-label="上传格式">
            <option v-for="format in UPLOAD_FORMATS[form.kind]" :key="format.value" :value="format.value">{{ format.label }}</option>
          </AppSelect>
        </label>
        <label class="field">
          <span class="field-label">文件</span>
          <input type="file" class="file-input" data-testid="image-file" @change="onFile" />
          <span v-if="form.file" class="field-hint">{{ formatBytes(form.file.size) }}。浏览器会先计算 SHA-256，再直接上传到对象存储。</span>
          <span v-if="errors.file" class="field-error">{{ errors.file }}</span>
        </label>
        <div v-if="progress" class="progress" role="status" data-testid="upload-progress">
          <span>{{ progress.label }} {{ progress.percent }}%</span>
          <progress max="100" :value="progress.percent" />
          <button type="button" class="text-button small" @click="cancelUpload">取消</button>
        </div>
        <div class="actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="upload-submit">上传</button>
        </div>
        <DiagnosticBanner v-if="submitFailure" :diagnostic="submitFailure" />
      </form>
    </section>
    <section class="list-section" aria-labelledby="images-title">
      <div class="list-header">
        <h2 id="images-title">镜像列表</h2>
        <button type="button" class="text-button small" @click="load()">刷新</button>
      </div>
      <AsyncStateView :state="images" :empty-text="emptyText" @retry="load()">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="镜像列表">
            <template #name="{ row }">
              <strong>{{ row.name }}</strong>
              <div class="hint">{{ sourceLabel(row.source) }}</div>
              <div v-if="row.projectId" class="hint">项目 <code>{{ shortId(row.projectId) }}</code></div>
            </template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="STATUS_LABEL[row.status as Image['status']]" :tone="statusTone(row.status)" size="sm" />
              <div v-if="row.failure" class="field-error">{{ row.failure.detail }}（{{ row.failure.code }}）</div>
            </template>
            <template #scan="{ row }">
              <span v-if="!row.scan" class="hint">—</span>
              <span v-else-if="row.scan.status === 'unsupported'" class="hint">不支持扫描</span>
              <span v-else-if="row.scan.status === 'unscanned'" class="hint" :title="row.scan.summary || undefined">未扫描</span>
              <span v-else :title="row.scan.summary || undefined">{{ row.scan.findings ?? 0 }} 个发现</span>
            </template>
            <template #sizeBytes="{ row }">{{ row.sizeBytes == null ? '—' : formatBytes(row.sizeBytes) }}</template>
            <template #actions="{ row }">
              <button
                v-if="row.projectId"
                type="button"
                class="text-button small error"
                :disabled="'builtin' in row.source"
                @click="pendingDelete = row"
              >
                删除
              </button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <div v-if="deleteFailure" class="failure" data-testid="delete-failure">
        <DiagnosticBanner :diagnostic="deleteFailure" />
      </div>
    </section>
    <ConfirmDialog
      :open="pendingDelete !== null"
      title="删除镜像？"
      :description="`删除 ${pendingDelete?.name ?? ''} 后不能再用它创建资源；仍在使用它的资源会让删除失败并列出这些资源。`"
      confirm-text="删除"
      severity="error"
      @confirm="runDelete"
      @cancel="pendingDelete = null"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import { completeProjectImageUpload, createProjectImage, deleteProjectImage, listImages } from '@labweaver/client-sdk'
import type { CreateImage, Image, ImageKind, UploadFormat } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatBytes, idempotencyKey, shortId } from '@/utils/format'
import {
  STATUS_LABEL,
  UPLOAD_FORMATS,
  sha256File,
  sourceLabel,
  statusTone,
} from '@/utils/images'
import { putFileWithProgress } from '@/utils/upload'

const MAX_UPLOAD_SIZE = 50 * 1024 * 1024 * 1024 // 50 GiB

interface UploadForm {
  kind: ImageKind
  name: string
  uploadFormat: UploadFormat
  file: Blob | null
}

interface UploadErrors {
  name?: string
  file?: string
}

function emptyForm(kind: ImageKind): UploadForm {
  return { kind, name: '', uploadFormat: UPLOAD_FORMATS[kind][0].value, file: null }
}

const form = ref<UploadForm>(emptyForm('container'))
const errors = ref<UploadErrors>({})
const submitting = ref(false)
const submitFailure = ref<DiagnosticViewModel | null>(null)
const progress = ref<{ label: string; percent: number } | null>(null)
const images = ref<AsyncState<Image[]>>({ kind: 'idle' })
const pendingDelete = shallowRef<Image | null>(null)
const deleteFailure = ref<DiagnosticViewModel | null>(null)
let uploadAbort: AbortController | null = null

const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'status', title: '状态' },
  { key: 'scan', title: '扫描' },
  { key: 'sizeBytes', title: '大小', align: 'end' },
  { key: 'actions', title: '操作' },
]

const emptyText = computed(() => {
  if (images.value.kind === 'empty') {
    return '本项目还没有镜像，也没有权限查看平台镜像。'
  }
  return '加载中…'
})

const importing = computed(() => images.value.kind === 'success' && images.value.data.some((image) => image.status === 'importing' || image.status === 'verifying'))
useVisiblePolling(() => load(true), importing)

async function load(quiet = false) {
  if (!quiet) images.value = { kind: 'loading', message: '加载镜像…' }
  const result = await listImages()
  if (result.error) {
    images.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'IMAGES_LIST_FAILED', '加载镜像失败。') }
    return
  }
  images.value = result.data.items.length > 0 ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}

function onFile(event: Event) {
  const file = (event.target as HTMLInputElement).files?.[0] ?? null
  form.value.file = file
  if (file && !form.value.name.trim()) {
    form.value.name = (file as File).name ?? ''
  }
}

function cancelUpload() {
  uploadAbort?.abort()
}

function validateForm(): UploadErrors {
  const errs: UploadErrors = {}
  const name = form.value.name.trim()
  // eslint-disable-next-line no-control-regex
  if (!name || [...name].length > 128 || /[\u0000-\u001f\u007f]/.test(name)) {
    errs.name = '名称为 1–128 个可打印字符。'
  }
  if (!form.value.file) {
    errs.file = '请选择要上传的文件。'
  } else if (form.value.file.size === 0) {
    errs.file = '文件为空。'
  } else if (form.value.file.size > MAX_UPLOAD_SIZE) {
    errs.file = `文件超过 50 GiB 限制（当前 ${formatBytes(form.value.file.size)}）。`
  }
  return errs
}

async function submit() {
  submitFailure.value = null
  errors.value = validateForm()
  if (Object.keys(errors.value).length > 0) return

  const value = form.value
  submitting.value = true
  uploadAbort = new AbortController()
  const signal = uploadAbort.signal

  try {
    const file = value.file as Blob
    progress.value = { label: '计算 SHA-256', percent: 0 }
    const digest = await sha256File(file, (percent) => { progress.value = { label: '计算 SHA-256', percent } }, signal)

    const body: CreateImage = {
      kind: value.kind,
      name: value.name.trim(),
      source: { upload: { format: value.uploadFormat, sha256: digest, sizeBytes: file.size } },
    }

    const created = await createProjectImage({ headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (created.error) {
      submitFailure.value = adminFailure(created.error, 'IMAGE_CREATE_FAILED', '上传镜像失败；表单内容已保留。').diagnostic
      return
    }

    const target = created.data.upload
    if (!target) {
      submitFailure.value = makeDiagnostic('IMAGE_UPLOAD_TARGET_MISSING', '平台没有返回上传地址，镜像停留在等待上传状态；可删除后重试。')
      return
    }

    progress.value = { label: '上传', percent: 0 }
    await putFileWithProgress(file, target.url, target.requiredHeaders, (percent) => { progress.value = { label: '上传', percent } }, signal)

    const completed = await completeProjectImageUpload({ path: { id: created.data.image.imageId } })
    if (completed.error) {
      submitFailure.value = adminFailure(completed.error, 'IMAGE_COMPLETE_FAILED', '文件已上传，但通知平台开始导入失败。').diagnostic
      return
    }

    form.value = emptyForm(value.kind)
    await load()
  } catch (error) {
    if (error instanceof Error && error.message === '上传已取消。') {
      return
    }
    submitFailure.value = makeDiagnostic('IMAGE_UPLOAD_FAILED', error instanceof Error ? error.message : '上传失败。', true)
  } finally {
    submitting.value = false
    progress.value = null
    uploadAbort = null
  }
}

async function runDelete() {
  const image = pendingDelete.value
  pendingDelete.value = null
  if (!image) return

  deleteFailure.value = null
  const result = await deleteProjectImage({ path: { id: image.imageId } })
  if (result.error) {
    deleteFailure.value = adminFailure(result.error, 'IMAGE_DELETE_FAILED', '删除镜像失败。').diagnostic
    return
  }
  await load()
}

watch(() => form.value.kind, (kind) => {
  form.value.uploadFormat = UPLOAD_FORMATS[kind][0].value
})

void load()
</script>
<style scoped>
.project-images-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.page-header h1 { font: var(--md-sys-headline-small); }
.page-header p, .hint, .field-hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.form-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.form-card h2, .list-header h2 { font: var(--md-sys-title-medium); }
.wizard { display: grid; gap: var(--space-3); max-width: 880px; }
.field { display: grid; gap: var(--space-1); border: none; }
.field-label { font: var(--md-sys-label-medium); }
.field-error { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.checks, .checkbox, .actions, .progress {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.progress progress { flex: 1; min-width: 160px; }
.list-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: var(--space-3);
}
.failure { display: grid; gap: var(--space-1); margin-top: var(--space-2); }
.mono { font-family: var(--md-sys-font-family-mono); }
</style>
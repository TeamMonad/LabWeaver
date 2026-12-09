<template>
  <div class="images-admin-view">
    <header class="page-header">
      <h1>镜像</h1>
      <p>运行规格、VM 和任务只能使用这里登记且状态为"可用"的镜像。容器镜像导入后会运行一次自检，结果显示为能力标签（sudo、Docker 等）；VM 磁盘以 CDI 导入成功为准。正在被资源使用的镜像不能删除。</p>
    </header>
    <div class="tabs" role="tablist" aria-label="镜像类型">
      <button
        v-for="kind in KINDS"
        :key="kind"
        type="button"
        role="tab"
        class="tab"
        :class="{ active: tab === kind }"
        :aria-selected="tab === kind"
        :data-testid="`images-tab-${kind}`"
        @click="selectTab(kind)"
      >
        {{ KIND_LABEL[kind] }}
      </button>
    </div>
    <section class="md-card form-card" aria-labelledby="image-wizard-title">
      <h2 id="image-wizard-title">添加{{ KIND_LABEL[tab] }}</h2>
      <form class="wizard" novalidate @submit.prevent="submit">
        <fieldset class="field">
          <legend class="field-label">来源</legend>
          <div class="checks">
            <label v-if="tab === 'container'" class="checkbox">
              <input v-model="form.source" type="radio" value="harbor" name="image-source" data-testid="source-harbor" />
              <span>Harbor 引用</span>
            </label>
            <label class="checkbox">
              <input v-model="form.source" type="radio" value="upload" name="image-source" data-testid="source-upload" />
              <span>上传文件</span>
            </label>
            <label class="checkbox">
              <input v-model="form.source" type="radio" value="lxc" name="image-source" data-testid="source-lxc" />
              <span>lxc-images 目录</span>
            </label>
          </div>
          <span v-if="errors.source" class="field-error">{{ errors.source }}</span>
        </fieldset>
        <label class="field">
          <span class="field-label">名称</span>
          <input v-model="form.name" class="text-input" data-testid="image-name" />
          <span v-if="errors.name" class="field-error">{{ errors.name }}</span>
        </label>
        <label v-if="form.source === 'harbor'" class="field">
          <span class="field-label">镜像引用（固定摘要）</span>
          <input v-model.trim="form.harborReference" class="text-input mono" placeholder="harbor.example/team/app@sha256:…" data-testid="image-harbor" />
          <span class="field-hint">只接受本平台 Harbor 中的镜像，必须带 @sha256 摘要，平台只取 linux/amd64。</span>
          <span v-if="errors.harborReference" class="field-error">{{ errors.harborReference }}</span>
        </label>
        <template v-if="form.source === 'upload'">
          <label class="field">
            <span class="field-label">格式</span>
            <AppSelect v-model="form.uploadFormat" aria-label="上传格式">
              <option v-for="format in UPLOAD_FORMATS[tab]" :key="format.value" :value="format.value">{{ format.label }}</option>
            </AppSelect>
          </label>
          <label class="field">
            <span class="field-label">文件</span>
            <input type="file" class="file-input" data-testid="image-file" @change="onFile" />
            <span v-if="form.file" class="field-hint">{{ formatBytes(form.file.size) }}。浏览器会先计算 SHA-256，再直接上传到对象存储；导入时平台按该摘要校验。</span>
            <span v-if="errors.file" class="field-error">{{ errors.file }}</span>
          </label>
        </template>
        <div v-if="form.source === 'lxc'" class="field">
          <span class="field-label">lxc-images 目录（amd64{{ tab === 'vm_disk' ? '，含 disk.qcow2 的版本' : '' }}）</span>
          <DiagnosticBanner v-if="form.kind === 'vm_disk'" :diagnostic="LXC_VM_DISK_WARNING" severity="warning" data-testid="lxc-vm-disk-warning" />
          <input v-model.trim="catalogFilter" class="text-input" placeholder="按系统、版本或变体筛选" aria-label="筛选目录" />
          <AsyncStateView :state="catalog" empty-text="目录中没有该类型的镜像。" @retry="loadCatalog">
            <template #success="{ data }">
              <ul class="catalog" aria-label="lxc-images 目录">
                <li v-for="entry in filteredCatalog(data)" :key="entry.product">
                  <label class="checkbox catalog-entry">
                    <input
                      type="radio"
                      name="lxc-product"
                      :checked="form.lxcProduct?.product === entry.product"
                      :data-testid="`lxc-${entry.product}`"
                      @change="pickProduct(entry)"
                    />
                    <span><code>{{ entry.product }}</code> · {{ entry.os }} {{ entry.release }} {{ entry.variant }} · {{ entry.latestVersion }} · {{ formatBytes(entry.size) }}</span>
                  </label>
                </li>
              </ul>
            </template>
          </AsyncStateView>
          <span v-if="errors.lxcProduct" class="field-error">{{ errors.lxcProduct }}</span>
        </div>
        <div v-if="progress" class="progress" role="status" data-testid="image-progress">
          <span>{{ progress.label }} {{ progress.percent }}%</span>
          <progress max="100" :value="progress.percent" />
          <button type="button" class="text-button small" @click="cancelUpload">取消</button>
        </div>
        <div class="actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="image-submit">添加</button>
        </div>
        <DiagnosticBanner v-if="submitFailure" :diagnostic="submitFailure" />
      </form>
    </section>
    <section class="list-section" aria-labelledby="images-title">
      <div class="list-header">
        <h2 id="images-title">{{ KIND_LABEL[tab] }}</h2>
        <button type="button" class="text-button small" @click="load()">刷新</button>
      </div>
      <AsyncStateView :state="images" :empty-text="`还没有${KIND_LABEL[tab]}。`" @retry="load()">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" :aria-label="KIND_LABEL[tab]">
            <template #name="{ row }">
              <strong>{{ row.name }}</strong>
              <div class="hint">{{ sourceLabel(row.source) }}</div>
              <div v-if="lxcVmDisk(row)" class="hint" data-testid="image-lxc-vm-disk">不能用于创建 VM：{{ LXC_VM_DISK_REASON }}。</div>
              <div v-if="row.projectId" class="hint">项目 <code>{{ shortId(row.projectId) }}</code></div>
            </template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="STATUS_LABEL[row.status as Image['status']]" :tone="statusTone(row.status)" size="sm" />
              <div v-if="row.failure" class="field-error">{{ row.failure.detail }}（{{ row.failure.code }}）</div>
            </template>
            <template #capabilities="{ row }">
              <span v-for="badge in capabilityBadges(row)" :key="badge.label" class="badge" :class="{ 'badge--off': !badge.ok }">{{ badge.label }}</span>
              <span v-if="capabilityBadges(row).length === 0" class="hint">{{ row.kind === 'container' ? '尚未自检' : '—' }}</span>
            </template>
            <template #scan="{ row }">
              <span v-if="!row.scan" class="hint">—</span>
              <span v-else-if="row.scan.status === 'unsupported'" class="hint">不支持扫描</span>
              <span v-else-if="row.scan.status === 'unscanned'" class="hint" :title="row.scan.summary || undefined">未扫描</span>
              <span v-else :title="row.scan.summary || undefined">{{ row.scan.findings ?? 0 }} 个发现</span>
            </template>
            <template #sizeBytes="{ row }">{{ row.sizeBytes == null ? '—' : formatBytes(row.sizeBytes) }}</template>
            <template #references="{ row }">{{ row.references }}</template>
            <template #actions="{ row }">
              <button type="button" class="text-button small error" :disabled="'builtin' in row.source" @click="pendingDelete = row">删除</button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <div v-if="deleteFailure" class="failure" data-testid="image-delete-failure">
        <DiagnosticBanner :diagnostic="deleteFailure.diagnostic" />
        <ul v-if="deleteFailure.references.length" class="references">
          <li v-for="reference in deleteFailure.references" :key="`${reference.field}:${reference.message}`"><code>{{ referenceLabel(reference) }}</code></li>
        </ul>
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
import { completeImageUpload, createImage, deleteImage, getLxcCatalog, listAdminImages } from '@labweaver/client-sdk'
import type { CreateImage, Image, ImageKind, LxcCatalogEntry } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure, referenceLabel, type AdminFailure } from '@/utils/adminDiagnostics'
import { formatBytes, idempotencyKey, shortId } from '@/utils/format'
import {
  KIND_LABEL,
  STATUS_LABEL,
  UPLOAD_FORMATS,
  capabilityBadges,
  sha256File,
  sourceLabel,
  statusTone,
  validateImageWizard,
  type ImageWizardErrors,
  type ImageWizardForm,
} from '@/utils/images'
import { putFileWithProgress } from '@/utils/upload'
import { lxcVmDisk, LXC_VM_DISK_REASON } from '@/utils/vms'
const KINDS: ImageKind[] = ['container', 'vm_disk']
const LXC_VM_DISK_WARNING = makeDiagnostic('LXC_VM_DISK_UNUSABLE', `${LXC_VM_DISK_REASON}。从这里导入的 VM 磁盘不能用来创建 VM。`, false)
function emptyForm(kind: ImageKind): ImageWizardForm {
  return { kind, source: kind === 'container' ? 'harbor' : 'upload', name: '', harborReference: '', uploadFormat: UPLOAD_FORMATS[kind][0].value, file: null, lxcProduct: null }
}
const tab = ref<ImageKind>('container')
const images = ref<AsyncState<Image[]>>({ kind: 'idle' })
const form = ref<ImageWizardForm>(emptyForm('container'))
const errors = ref<ImageWizardErrors>({})
const submitting = ref(false)
const submitFailure = ref<DiagnosticViewModel | null>(null)
const progress = ref<{ label: string; percent: number } | null>(null)
const catalog = ref<AsyncState<LxcCatalogEntry[]>>({ kind: 'idle' })
const catalogFilter = ref('')
const pendingDelete = shallowRef<Image | null>(null)
const deleteFailure = shallowRef<AdminFailure | null>(null)
let uploadAbort: AbortController | null = null
const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'status', title: '状态' },
  { key: 'capabilities', title: '能力' },
  { key: 'scan', title: '扫描' },
  { key: 'sizeBytes', title: '大小', align: 'end' },
  { key: 'references', title: '引用数', align: 'end' },
  { key: 'actions', title: '操作' },
]
const importing = computed(() => images.value.kind === 'success' && images.value.data.some((image) => image.status === 'importing' || image.status === 'verifying'))
useVisiblePolling(() => load(true), importing)
async function load(quiet = false) {
  const kind = tab.value
  if (!quiet) images.value = { kind: 'loading', message: '加载镜像…' }
  const result = await listAdminImages({ query: { kind } })
  if (kind !== tab.value) return
  if (result.error) {
    if (!quiet) images.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'IMAGES_LIST_FAILED', '加载镜像失败。') }
    return
  }
  images.value = result.data.items.length > 0 ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}
async function loadCatalog() {
  const kind = tab.value
  catalog.value = { kind: 'loading', message: '读取 lxc-images 目录…' }
  const result = await getLxcCatalog({ query: { kind } })
  if (kind !== tab.value) return
  if (result.error) {
    catalog.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'LXC_CATALOG_FAILED', '读取 lxc-images 目录失败。') }
    return
  }
  catalog.value = result.data.items.length > 0 ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}
function filteredCatalog(entries: LxcCatalogEntry[]) {
  const needle = catalogFilter.value.toLowerCase()
  return needle ? entries.filter((entry) => `${entry.product} ${entry.os} ${entry.release} ${entry.variant}`.toLowerCase().includes(needle)) : entries
}
function selectTab(kind: ImageKind) {
  if (submitting.value) return
  tab.value = kind
}
watch(tab, (kind) => {
  form.value = emptyForm(kind)
  errors.value = {}
  submitFailure.value = null
  deleteFailure.value = null
  catalog.value = { kind: 'idle' }
  void load()
}, { immediate: true })
watch(() => form.value.source, (source) => {
  if (source === 'lxc' && catalog.value.kind === 'idle') void loadCatalog()
})
function onFile(event: Event) {
  form.value.file = (event.target as HTMLInputElement).files?.[0] ?? null
  if (form.value.file && !form.value.name.trim()) form.value.name = (form.value.file as File).name ?? ''
}
function pickProduct(entry: LxcCatalogEntry) {
  form.value.lxcProduct = entry
  if (!form.value.name.trim()) form.value.name = `${entry.os} ${entry.release} ${entry.variant}`
}
function cancelUpload() {
  uploadAbort?.abort()
}
async function submit() {
  submitFailure.value = null
  errors.value = validateImageWizard(form.value)
  if (Object.keys(errors.value).length > 0) return
  const value = form.value
  submitting.value = true
  uploadAbort = new AbortController()
  const signal = uploadAbort.signal
  try {
    let body: CreateImage
    if (value.source === 'harbor') {
      body = { kind: value.kind, name: value.name.trim(), source: { harbor: { reference: value.harborReference.trim() } } }
    } else if (value.source === 'lxc') {
      const entry = value.lxcProduct as LxcCatalogEntry
      body = { kind: value.kind, name: value.name.trim(), source: { lxc: { product: entry.product, version: entry.latestVersion } } }
    } else {
      const file = value.file as Blob
      progress.value = { label: '计算 SHA-256', percent: 0 }
      const digest = await sha256File(file, (percent) => { progress.value = { label: '计算 SHA-256', percent } }, signal)
      body = { kind: value.kind, name: value.name.trim(), source: { upload: { format: value.uploadFormat, sha256: digest, sizeBytes: file.size } } }
    }
    const created = await createImage({ headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (created.error) {
      submitFailure.value = adminFailure(created.error, 'IMAGE_CREATE_FAILED', '添加镜像失败；表单内容已保留。').diagnostic
      return
    }
    if (value.source === 'upload') {
      const target = created.data.upload
      if (!target) {
        submitFailure.value = makeDiagnostic('IMAGE_UPLOAD_TARGET_MISSING', '平台没有返回上传地址，镜像停留在等待上传状态；可删除后重试。')
        return
      }
      progress.value = { label: '上传', percent: 0 }
      await putFileWithProgress(value.file as Blob, target.url, target.requiredHeaders, (percent) => { progress.value = { label: '上传', percent } }, signal)
      const completed = await completeImageUpload({ path: { id: created.data.image.imageId } })
      if (completed.error) {
        submitFailure.value = adminFailure(completed.error, 'IMAGE_COMPLETE_FAILED', '文件已上传，但通知平台开始导入失败。').diagnostic
        return
      }
    }
    form.value = emptyForm(value.kind)
    await load()
  } catch (error) {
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
  const result = await deleteImage({ path: { id: image.imageId } })
  if (result.error) {
    deleteFailure.value = adminFailure(result.error, 'IMAGE_DELETE_FAILED', '删除镜像失败。')
    return
  }
  await load()
}
</script>
<style scoped>
.images-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.page-header h1 { font: var(--md-sys-headline-small); }
.page-header p, .hint, .field-hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.tabs { display: flex; gap: var(--space-1); border-bottom: 1px solid var(--md-sys-color-outline-variant); }
.tab {
  padding: var(--space-2) var(--space-4);
  border: none;
  border-bottom: 2px solid transparent;
  background: none;
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-title-small);
  cursor: pointer;
}
.tab.active { border-bottom-color: var(--md-sys-color-primary); color: var(--md-sys-color-primary); }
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
.catalog {
  display: grid;
  gap: var(--space-1);
  max-height: 280px;
  overflow-y: auto;
  padding: var(--space-2);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
  list-style: none;
  font: var(--md-sys-body-small);
}
.progress progress { flex: 1; min-width: 160px; }
.list-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: var(--space-3);
}
.badge {
  display: inline-block;
  margin: 0 var(--space-1) var(--space-1) 0;
  padding: 0 var(--space-2);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-secondary-container);
  color: var(--md-sys-color-on-secondary-container);
  font: var(--md-sys-label-small);
}
.badge--off { background: var(--md-sys-color-surface-container-highest); color: var(--md-sys-color-on-surface-variant); }
.failure, .references { display: grid; gap: var(--space-1); margin-top: var(--space-2); }
.references { padding-left: var(--space-4); font: var(--md-sys-body-small); }
.mono { font-family: var(--md-sys-font-family-mono); }
</style>

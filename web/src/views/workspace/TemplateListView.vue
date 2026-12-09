<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>模板</h1>
      <p>模板定义工作区的机器清单、依赖启动顺序、参数和共享目录，由平台管理员发布维护。创建工作区和升级工作区时选择模板版本。</p>
    </header>

    <section class="md-card lw-card list-header-card" aria-labelledby="tpl-list-title">
      <div class="list-header">
        <h2 id="tpl-list-title">模板与版本</h2>
        <div class="list-actions">
          <label class="filter-field">
            <span class="hint">可见性</span>
            <AppSelect v-model="visibility" aria-label="按可见性筛选" data-testid="tpl-visibility">
              <option value="">全部</option>
              <option value="platform">平台模板</option>
              <option value="project">项目模板</option>
              <option value="course">课程模板</option>
            </AppSelect>
          </label>
          <label class="filter-field">
            <span class="hint">名称</span>
            <input v-model.trim="search" class="text-input" placeholder="搜索模板名称" data-testid="tpl-search" />
          </label>
          <button type="button" class="text-button small" :disabled="loading" @click="load()">刷新</button>
          <button v-if="isAdmin" type="button" class="filled-button small" data-testid="tpl-new" @click="openEditor(null)">新建模板</button>
        </div>
      </div>
      <AsyncStateView :state="templates" empty-text="平台还没有登记任何模板。" @retry="load()">
        <template #success="{ data: groups }">
          <DataTable :columns="columns" :rows="filtered(groups)" aria-label="模板列表">
            <template #name="{ row }">
              <button type="button" class="link-button" data-testid="tpl-view" @click="openGroup(row)">{{ row.name }}</button>
            </template>
            <template #latest="{ row }"><code>{{ row.latest.version }}</code></template>
            <template #visibility="{ row }">{{ templateVisibilityLabel(row.latest.visibility) }}</template>
            <template #versions="{ row }">{{ row.versions.length }}</template>
            <template #resources="{ row }">{{ row.latest.resources.length }}</template>
            <template #sharedDirectory="{ row }">{{ sharedDirectoryLabel(row.latest) }}</template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.latest.createdAt) }}</template>
            <template v-if="isAdmin" #actions="{ row }">
              <button type="button" class="text-button small" data-testid="tpl-new-version" @click="openEditor(row)">发布新版本</button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <p v-if="!isAdmin" class="hint" data-testid="tpl-admin-only">模板的新版本目前只能由平台管理员发布；需要项目或课程模板请联系平台管理员。</p>
    </section>

    <FormDialog :open="detailOpen" :title="detailGroup ? `模板「${detailGroup.name}」` : ''" data-testid="tpl-detail-dialog" @close="detailOpen = false">
      <template v-if="detailGroup">
        <label class="tpl-field">
          <span class="tpl-field-label">版本</span>
          <AppSelect v-model="detailVersionId" aria-label="选择版本" data-testid="tpl-version">
            <option v-for="version in detailGroup.versions" :key="version.id" :value="version.id">{{ version.version }}（{{ formatTimestamp(version.createdAt) }}）</option>
          </AppSelect>
        </label>
        <p v-if="detailVersion?.visibility === 'platform'" class="hint" data-testid="tpl-platform-readonly">平台模板只读，由平台管理员维护；你可以基于它创建工作区，但不能在这里修改。</p>
        <dl v-if="detailVersion" class="facts">
          <div><dt>可见性</dt><dd>{{ templateVisibilityLabel(detailVersion.visibility) }}</dd></div>
          <div><dt>共享目录</dt><dd>{{ sharedDirectoryLabel(detailVersion) }}</dd></div>
          <div><dt>版本 ID</dt><dd><code>{{ detailVersion.id }}</code></dd></div>
        </dl>
        <section v-if="detailVersion" class="tpl-resources" aria-label="模板机器">
          <h3>机器（{{ detailVersion.resources.length }}）</h3>
          <ul v-if="detailVersion.resources.length > 0">
            <li v-for="resource in detailVersion.resources" :key="resource.name" :data-testid="`tpl-resource-${resource.name}`">
              <code>{{ resource.name }}</code> · {{ resourceKindLabel(resource.kind) }}
              <span v-if="resource.dependsOn && resource.dependsOn.length > 0" class="hint">依赖 {{ resource.dependsOn.join('、') }}</span>
              <span class="hint">{{ resource.deletePolicy === 'delete' ? '随工作区删除' : '保留' }}</span>
              <details>
                <summary class="hint">规格 JSON</summary>
                <pre class="tpl-spec">{{ JSON.stringify(resource.spec, null, 2) }}</pre>
              </details>
            </li>
          </ul>
          <p v-else class="hint">这个模板还没有定义机器。</p>
        </section>
        <section v-if="detailVersion && Object.keys(detailVersion.parameters ?? {}).length > 0" class="tpl-resources" aria-label="模板参数">
          <h3>参数</h3>
          <ul>
            <li v-for="(parameter, key) in detailVersion.parameters" :key="key">
              <code>{{ key }}</code>
              <span v-if="parameter.default !== null && parameter.default !== undefined" class="hint">默认 {{ JSON.stringify(parameter.default) }}</span>
            </li>
          </ul>
        </section>
      </template>
    </FormDialog>

    <TemplateEditorDialog :open="editorOpen" :family="editorFamily" @close="editorOpen = false" @published="onPublished" />
  </div>
</template>
<script setup lang="ts">
import { computed, ref } from 'vue'
import { listTemplates } from '@labweaver/client-sdk'
import type { TemplateVersion } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useAuth } from '@/composables/useAuth'
import { diagnosticFromError, type AsyncState } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp } from '@/utils/format'
import { isPlatformAdmin } from '@/utils/navigation'
import { groupTemplates, resourceKindLabel, templateVisibilityLabel, type TemplateGroup } from '@/utils/workspace'
import TemplateEditorDialog from './TemplateEditorDialog.vue'
const templates = ref<AsyncState<TemplateGroup[]>>({ kind: 'idle' })
const visibility = ref('')
const search = ref('')
const detailOpen = ref(false)
const detailGroup = ref<TemplateGroup | null>(null)
const detailVersionId = ref('')
const editorOpen = ref(false)
const editorFamily = ref<TemplateVersion | null>(null)
const auth = useAuth()
const isAdmin = computed(() => isPlatformAdmin(auth.user.value?.profile))
const baseColumns: DataTableColumn[] = [
  { key: 'name', title: '模板' },
  { key: 'latest', title: '最新版本' },
  { key: 'visibility', title: '可见性' },
  { key: 'versions', title: '版本数' },
  { key: 'resources', title: '机器数' },
  { key: 'sharedDirectory', title: '共享目录' },
  { key: 'createdAt', title: '创建时间' },
]
const columns = computed<DataTableColumn[]>(() => (isAdmin.value ? [...baseColumns, { key: 'actions', title: '操作' }] : baseColumns))
const loading = computed(() => templates.value.kind === 'loading')

const detailVersion = computed(() => detailGroup.value?.versions.find((version) => version.id === detailVersionId.value) ?? null)
function sharedDirectoryLabel(version: Pick<TemplateVersion, 'sharedDirectory'>): string {
  const directory = version.sharedDirectory
  if (!directory) return '无'
  const backing = directory.backing === 'network' ? '网络存储' : '本地存储'
  return `${directory.sizeGiB} GiB · ${backing}`
}
function filtered(groups: readonly TemplateGroup[]): TemplateGroup[] {
  return groups.filter((group) => {
    if (visibility.value && group.latest.visibility !== visibility.value) return false
    if (search.value && !group.name.toLowerCase().includes(search.value.toLowerCase())) return false
    return true
  })
}
async function load(quiet = false) {
  if (!quiet) templates.value = { kind: 'loading', message: '加载模板…' }
  try {
    const result = await collectCursorPages((cursor) => listTemplates({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    templates.value = result.items.length > 0 ? { kind: 'success', data: groupTemplates(result.items) } : { kind: 'empty' }
  } catch (error) {
    if (!quiet) templates.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'TEMPLATE_LIST_FAILED', '加载模板失败。') }
  }
}
function openGroup(group: TemplateGroup) {
  detailGroup.value = group
  detailVersionId.value = group.latest.id
  detailOpen.value = true
}
function openEditor(family: TemplateGroup | null) {
  editorFamily.value = family ? family.latest : null
  editorOpen.value = true
}
function onPublished() {
  editorOpen.value = false
  void load()
}
void load()
</script>
<style scoped>
.lw-page { display: grid; gap: var(--space-5); }
.list-header-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.list-header { display: flex; flex-wrap: wrap; align-items: flex-end; justify-content: space-between; gap: var(--space-3); }
.list-header h2 { font: var(--md-sys-title-medium); }
.list-actions { display: flex; flex-wrap: wrap; align-items: flex-end; gap: var(--space-2); }
.filter-field { display: grid; gap: var(--space-1); }
.hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.link-button { border: none; background: none; padding: 0; color: var(--md-sys-color-primary); font: inherit; cursor: pointer; text-align: start; }
.tpl-field { display: grid; gap: var(--space-1); }
.tpl-field-label { font: var(--md-sys-label-medium); }
.facts { display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: var(--space-3); font: var(--md-sys-body-medium); }
.facts dt { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-label-medium); }
.tpl-resources { display: grid; gap: var(--space-2); }
.tpl-resources h3 { font: var(--md-sys-title-small); }
.tpl-resources ul { display: grid; gap: var(--space-2); }
.tpl-resources li { display: grid; gap: var(--space-1); font: var(--md-sys-body-small); }
.tpl-spec { overflow-x: auto; padding: var(--space-2); border-radius: var(--md-sys-shape-small); background: var(--md-sys-color-surface-container-low); font-family: var(--md-sys-font-family-mono); }
</style>
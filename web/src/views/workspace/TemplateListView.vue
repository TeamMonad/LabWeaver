<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>模板</h1>
      <p>保存开发环境的镜像、规格、依赖顺序和共享目录。项目模板供本项目使用，平台模板可跨项目使用，课程模板供实验使用。<RouterLink to="/help/research#workspace-templates">查看操作指南</RouterLink></p>
    </header>

    <div v-if="published" class="md-card lw-card published" data-testid="tpl-published">
      <p role="status">已发布「{{ templateVersionLabel(published) }}」 · {{ scopeLabel(published) }}</p>
      <RouterLink v-if="targetProject(published)" class="filled-button" :to="createLink(published)" data-testid="tpl-create-workspace">用此版本创建工作区</RouterLink>
      <RouterLink
        v-else-if="published.visibility === 'course'"
        :to="{ path: '/experiments/experiments', query: { courseId: published.ownerId } }"
      >前往本课程实验</RouterLink>
      <span v-else class="hint">请先选择一个有编辑权限的项目。</span>
    </div>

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
          <label class="filter-checkbox">
            <input v-model="hideTestTemplates" type="checkbox" data-testid="tpl-hide-test" />
            <span class="hint">隐藏测试残留</span>
          </label>
          <button
            type="button"
            class="text-button small"
            :disabled="loading"
            data-testid="tpl-refresh"
            @click="refresh"
          >
            刷新
          </button>
          <button v-if="canPublish" type="button" class="filled-button small" data-testid="tpl-new" @click="openEditor(null)">新建模板</button>
        </div>
      </div>
      <AsyncStateView :state="templates" empty-text="平台还没有登记任何模板。" @retry="load()">
        <template #success="{ data: groups }">
          <DataTable :columns="columns" :rows="filtered(groups)" aria-label="模板列表">
            <template #name="{ row }">
              <button type="button" class="link-button" data-testid="tpl-view" @click="openGroup(row)">{{ row.name }}</button>
            </template>
            <template #latest="{ row }"><code>{{ row.latest.version }}</code></template>
            <template #visibility="{ row }">{{ scopeLabel(row.latest) }}</template>
            <template #versions="{ row }">{{ row.versions.length }}</template>
            <template #resources="{ row }">{{ row.latest.resources.length }}</template>
            <template #sharedDirectory="{ row }">{{ sharedDirectoryLabel(row.latest) }}</template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.latest.createdAt) }}</template>
            <template #actions="{ row }">
              <span class="tpl-actions">
                <RouterLink v-if="targetProject(row.latest)" class="nowrap" :to="createLink(row.latest)" :aria-label="`用${templateVersionLabel(row.latest)}创建工作区`">创建工作区</RouterLink>
                <button v-if="canEdit(row.latest)" type="button" class="text-button small nowrap" data-testid="tpl-new-version" @click="openEditor(row)">发布新版本</button>
              </span>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <p
        v-if="checkingCourses"
        class="hint"
        role="status"
      >
        正在核实可发布课程，请稍候…
      </p>
      <p
        v-else-if="!canPublish"
        class="hint"
        data-testid="tpl-readonly"
      >
        发布项目模板需要项目 owner 或 editor 权限。课程模板仅限未归档课程的任课教师或平台管理员发布。平台模板由平台管理员维护。
      </p>
      <p
        v-if="accessNotice"
        role="status"
      >
        {{ accessNotice }}
      </p>
      <button v-if="projects.hasMore" type="button" class="text-button small" :disabled="projects.loadingMore" @click="projects.loadMore()">加载更多项目</button>
      <DiagnosticBanner v-if="projects.loadMoreError" :diagnostic="projects.loadMoreError" @retry="projects.loadMore()" />
      <DiagnosticBanner v-if="projects.projects.kind === 'error'" :diagnostic="projects.projects.diagnostic" @retry="projects.load()" />
      <DiagnosticBanner
        v-if="courseError"
        :diagnostic="courseError"
        @retry="refresh"
      />
    </section>

    <FormDialog :open="detailOpen" :title="detailGroup ? `模板「${detailGroup.name}」` : ''" data-testid="tpl-detail-dialog" @close="detailOpen = false">
      <template v-if="detailGroup">
        <label class="tpl-field">
          <span class="tpl-field-label">版本</span>
          <select v-model="detailVersionId" name="version" class="text-input" aria-label="选择版本" data-testid="tpl-version">
            <option v-for="version in detailGroup.versions" :key="version.id" :value="version.id">{{ version.version }}（{{ formatTimestamp(version.createdAt) }}）</option>
          </select>
        </label>
        <p v-if="detailVersion && (detailVersion.visibility ?? 'platform') === 'platform' && !isAdmin" class="hint" data-testid="tpl-platform-readonly">平台模板只读，由平台管理员维护；你可以基于它创建工作区。</p>
        <RouterLink v-if="detailVersion && targetProject(detailVersion)" class="filled-button" :to="createLink(detailVersion)" data-testid="tpl-use-version">用此版本创建工作区</RouterLink>
        <dl v-if="detailVersion" class="facts">
          <div><dt>可见性</dt><dd>{{ scopeLabel(detailVersion) }}</dd></div>
          <div><dt>共享目录</dt><dd>{{ sharedDirectoryLabel(detailVersion) }}</dd></div>
          <div><dt>版本 ID</dt><dd><code>{{ detailVersion.id }}</code></dd></div>
        </dl>
        <section v-if="detailVersion" class="tpl-resources" aria-label="模板机器">
          <h3>{{ detailMachines.length && detailNetworks.length ? `机器（${detailMachines.length}）· 网络（${detailNetworks.length}）` : `成员（${detailVersion.resources.length}）` }}</h3>
          <ul v-if="detailVersion.resources.length > 0">
            <li v-for="resource in detailVersion.resources" :key="resource.name" :data-testid="`tpl-resource-${resource.name}`">
              <code>{{ resource.name }}</code> · {{ resourceKindLabel(resource.kind) }}
              <span
                v-if="memberProfile(resource)"
                class="hint"
              >{{ templateMemberSummary(resource) }}</span>
              <span v-if="resource.dependsOn && resource.dependsOn.length > 0" class="hint">依赖 {{ resource.dependsOn.join('、') }}</span>
              <span class="hint">{{ resource.deletePolicy === 'delete' ? '随工作区删除' : '保留' }}</span>
              <details>
                <summary class="hint">规格 JSON</summary>
                <pre class="tpl-spec" tabindex="0" role="region" :aria-label="`${resource.name} 规格`"><code>{{ JSON.stringify(resource.spec, null, 2) }}</code></pre>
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
      <template #actions>
        <button type="button" class="text-button" @click="detailOpen = false">关闭</button>
      </template>
    </FormDialog>

    <TemplateEditorDialog
      v-if="editorOpen"
      :family="editorFamily"
      :groups="templates.kind === 'success' ? templates.data : []"
      :projects="writable"
      :selected-project="projects.selectedProjectId"
      :more-projects="projects.hasMore"
      :loading-more="projects.loadingMore"
      :more-error="projects.loadMoreError"
      :courses="writableCourses"
      :admin="isAdmin"
      :checking-courses="checkingCourses"
      :course-error="courseError"
      :verify-course="verify"
      @reload-courses="refreshCourses()"
      @denied="revoke"
      @more="projects.loadMore()"
      @close="editorOpen = false"
      @published="onPublished"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, onScopeDispose, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { listTemplates, type TemplateVersion } from '@labweaver/client-sdk'
import { sessionEpoch } from '@/api/session'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useProjects } from '@/composables/useProjects'
import { useTeachingCourses } from '@/composables/useTeachingCourses'
import { diagnosticFromError, type AsyncState } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp } from '@/utils/format'
import { canMutate } from '@/utils/projectAccess'
import { groupTemplates, memberProfile, resourceKindLabel, sharedDirectoryLabel, templateMemberSummary, templateVersionLabel, templateVisibilityLabel, type TemplateGroup } from '@/utils/workspace'
import TemplateEditorDialog from './TemplateEditorDialog.vue'
const templates = ref<AsyncState<TemplateGroup[]>>({ kind: 'idle' })
const visibility = ref('')
const search = ref('')
const hideTestTemplates = ref(true)
const TEST_TEMPLATE_PATTERN = /^(partial|upgrade|managed-network)-[0-9a-f]{8}/i
const detailOpen = ref(false)
const detailGroup = ref<TemplateGroup | null>(null)
const detailVersionId = ref('')
const editorOpen = ref(false)
const editorFamily = ref<TemplateVersion | null>(null)
const projects = useProjects()
const published = ref<TemplateVersion | null>(null)
const accessNotice = ref('')
const {
  admin: isAdmin, courses, taught, writableCourses, busy: checkingCourses,
  error: courseError, refresh: refreshCourses, verify, revoke,
} = useTeachingCourses()
const allProjects = computed(() => projects.projects.kind === 'success' ? projects.projects.data : [])
const writable = computed(() => allProjects.value.filter((item) => canMutate(item.effectiveRole)))
const canPublish = computed(() => writable.value.length > 0 || (!checkingCourses.value && (isAdmin.value || writableCourses.value.length > 0)))
function canEdit(version: TemplateVersion) {
  if (version.visibility === 'project') return writable.value.some((item) => item.id === version.ownerId)
  if (checkingCourses.value) return false
  if (version.visibility === 'course') return writableCourses.value.some(item => item.id === version.ownerId)
  return isAdmin.value
}
function scopeLabel(version: TemplateVersion) {
  const owner = version.visibility === 'project' ? allProjects.value.find((item) => item.id === version.ownerId)
    : version.visibility === 'course' ? courses.value.find((item) => item.id === version.ownerId) : undefined
  return [templateVisibilityLabel(version.visibility), owner?.name].filter(Boolean).join(' · ')
}
function targetProject(version: TemplateVersion) {
  if (version.visibility === 'course') return null
  const target = version.visibility === 'project' ? version.ownerId : projects.selectedProjectId
  return writable.value.find((item) => item.id === target)
}
function createLink(version: TemplateVersion) {
  return { path: '/workspaces', query: { projectId: targetProject(version)?.id, templateVersionId: version.id } }
}
function refresh() {
  accessNotice.value = ''
  void refreshCourses()
  void load()
}
const baseColumns: DataTableColumn[] = [
  { key: 'name', title: '模板' },
  { key: 'latest', title: '最新版本' },
  { key: 'visibility', title: '可见性' },
  { key: 'versions', title: '版本数' },
  { key: 'resources', title: '机器数' },
  { key: 'sharedDirectory', title: '共享目录' },
  { key: 'createdAt', title: '创建时间' },
]
const columns = computed<DataTableColumn[]>(() => (canPublish.value ? [...baseColumns, { key: 'actions', title: '操作' }] : baseColumns))
const loading = computed(() => templates.value.kind === 'loading')

const detailVersion = computed(() => detailGroup.value?.versions.find((version) => version.id === detailVersionId.value) ?? null)
const detailMachines = computed(() => (detailVersion.value?.resources ?? []).filter((r) => r.kind !== 'network'))
const detailNetworks = computed(() => (detailVersion.value?.resources ?? []).filter((r) => r.kind === 'network'))
function filtered(groups: readonly TemplateGroup[]): TemplateGroup[] {
  return groups.filter((group) => {
    if (group.latest.visibility === 'course' && !taught.value.has(group.latest.ownerId ?? '')) return false
    if (visibility.value && (group.latest.visibility ?? 'platform') !== visibility.value) return false
    if (hideTestTemplates.value && !search.value && TEST_TEMPLATE_PATTERN.test(group.name)) return false
    if (search.value && !group.name.toLowerCase().includes(search.value.toLowerCase())) return false
    return true
  })
}
let generation = 0
onScopeDispose(() => { generation++ })
async function load() {
  const current = ++generation
  templates.value = { kind: 'loading', message: '加载模板…' }
  try {
    const result = await collectCursorPages((cursor) => listTemplates({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    if (generation !== current) return
    templates.value = result.items.length > 0 ? { kind: 'success', data: groupTemplates(result.items) } : { kind: 'empty' }
  } catch (error) {
    if (generation === current) templates.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'TEMPLATE_LIST_FAILED', '加载模板失败。') }
  }
}
function openGroup(group: TemplateGroup) {
  detailGroup.value = group
  detailVersionId.value = group.latest.id
  detailOpen.value = true
}
function openEditor(family: TemplateGroup | null) {
  if (!canPublish.value || (family && !canEdit(family.latest))) return
  editorFamily.value = family ? family.latest : null
  editorOpen.value = true
}
function onPublished(version: TemplateVersion) {
  editorOpen.value = false
  published.value = version
  void load()
}
watch([writableCourses, isAdmin, checkingCourses], () => {
  if (checkingCourses.value) return
  if (detailGroup.value?.latest.visibility === 'course' && !taught.value.has(detailGroup.value.latest.ownerId ?? '')) {
    detailGroup.value = null
    detailOpen.value = false
  }
  if (published.value && !canEdit(published.value)) published.value = null
  if (editorOpen.value && (!canPublish.value || (editorFamily.value && !canEdit(editorFamily.value)))) {
    editorOpen.value = false
    accessNotice.value = '发布权限已变化。请刷新并重新选择有权限的范围。'
  }
})
watch(sessionEpoch, (_, previous) => {
  published.value = editorFamily.value = null
  detailGroup.value = null
  editorOpen.value = detailOpen.value = false
  if (previous !== undefined) accessNotice.value = '登录账号已变化，已关闭原账号的编辑窗口。请核对当前课程和项目。'
  void load()
}, { immediate: true })
</script>
<style scoped>
.lw-page { display: grid; gap: var(--space-5); }
.list-header-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.list-header { display: flex; flex-wrap: wrap; align-items: flex-end; justify-content: space-between; gap: var(--space-3); }
.published { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); padding: var(--space-4); overflow-wrap: anywhere; }
.tpl-resources, .tpl-resources ul, .tpl-resources li, .facts dd, .tpl-field { min-inline-size: 0; overflow-wrap: anywhere; }
.list-actions { display: flex; flex-wrap: wrap; align-items: flex-end; gap: var(--space-2); }
.filter-field { display: grid; gap: var(--space-1); }
.filter-checkbox { display: inline-flex; align-items: center; gap: var(--space-1); padding-bottom: 6px; white-space: nowrap; }
.tpl-actions { display: inline-flex; flex-wrap: nowrap; align-items: center; gap: var(--space-2); }
.nowrap { white-space: nowrap; }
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
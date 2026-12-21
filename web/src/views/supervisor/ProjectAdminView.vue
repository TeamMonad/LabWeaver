<template>
  <div class="project-admin-view">
    <header class="page-header">
      <h1>{{ adminPage ? '项目与成员' : '我的项目' }}</h1>
      <p>项目角色：owner 管理成员与项目设置；editor 可以创建、修改、执行和发布产物；viewer 只能查看和下载有权访问的文件。组织管理员可以查看本组织的项目、停止资源和打开终端/VNC/文件，不能修改成员或删除项目。成员变更在成员的下一次请求时生效。</p>
    </header>
    <div v-if="projects.outcome" class="outcome" data-testid="project-outcome">
      <DiagnosticBanner
        :diagnostic="projects.outcome.diagnostic"
        :severity="projects.outcome.kind === 'success' ? 'info' : 'error'"
      />
      <ul v-if="references.length" class="references" data-testid="project-references">
        <li v-for="row in references" :key="`${row.reference.service}:${row.reference.kind}:${row.reference.objectId}`" :data-testid="`project-reference-${row.reference.kind}`">
          <RouterLink v-if="row.link" :to="row.link">{{ row.label }}</RouterLink>
          <span v-else>{{ row.label }}</span>
          <code>{{ shortId(row.reference.objectId) }}</code>
          <CopyButton :text="row.reference.objectId" label="复制 ID" />
        </li>
      </ul>
    </div>
    <div class="layout">
      <section class="md-card list-card" aria-labelledby="admin-projects-title">
        <h2 id="admin-projects-title">项目</h2>
        <form class="create-form" @submit.prevent="createProject">
          <input v-model.trim="newProject.name" class="text-input" maxlength="120" placeholder="项目名称" aria-label="项目名称" data-testid="project-new-name" />
          <input v-model.trim="newProject.description" class="text-input" maxlength="2000" placeholder="说明（可选）" aria-label="项目说明" />
          <AppSelect v-model="newProject.organizationId" aria-label="所属组织" data-testid="project-new-organization">
            <option value="">不属于组织（平台直属）</option>
            <option v-for="organization in myOrganizations" :key="organization.id" :value="organization.id">{{ organization.name }}</option>
          </AppSelect>
          <button type="submit" class="filled-button small" :disabled="!newProject.name || Boolean(projects.acting)">创建项目</button>
        </form>
        <AsyncStateView :state="projects.projects" empty-text="还没有项目。" @retry="projects.load()">
          <template #success="{ data }">
            <ul class="project-list">
              <li v-for="project in data" :key="project.id">
                <button type="button" class="project-item" :class="{ active: selectedId === project.id }" @click="select(project)">
                  <strong>{{ project.name }}</strong>
                  <span><code>{{ shortId(project.id) }}</code> · 你的角色 {{ EFFECTIVE_ROLE_LABEL[project.effectiveRole] }} · 计费项目 {{ project.billingProjectId === project.id ? '本项目' : shortId(project.billingProjectId) }}</span>
                  <span v-if="project.access?.viaOrganizationAdmin" class="via-org" data-testid="project-via-org-admin">经组织管理员授权</span>
                </button>
              </li>
            </ul>
            <button v-if="projects.hasMore" type="button" class="outlined-button small" :disabled="projects.loadingMore" @click="projects.loadMore()">加载更多项目</button>
          </template>
        </AsyncStateView>
        <DiagnosticBanner v-if="projects.loadMoreError" :diagnostic="projects.loadMoreError" @retry="projects.loadMore()" />
      </section>
      <section v-if="selected" class="md-card detail-card" aria-labelledby="admin-project-title">
        <h2 id="admin-project-title">{{ selected.name }}</h2>
        <p v-if="selected.access?.viaOrganizationAdmin" class="hint" data-testid="project-detail-via-org-admin">你是该项目所属组织的管理员。</p>
        <form v-if="canManage" class="edit-form" @submit.prevent="saveProject">
          <label class="field">
            <span class="field-label">名称</span>
            <input v-model.trim="edit.name" class="text-input" maxlength="120" />
          </label>
          <label class="field">
            <span class="field-label">说明</span>
            <input v-model.trim="edit.description" class="text-input" maxlength="2000" />
          </label>
          <div class="actions">
            <button type="submit" class="tonal-button small" :disabled="!edit.name || Boolean(projects.acting)">保存</button>
            <button type="button" class="outlined-button small danger-button" :disabled="Boolean(projects.acting)" data-testid="project-delete" @click="confirmDelete = true">删除项目</button>
          </div>
        </form>
        <p v-else-if="selected.description" class="hint">{{ selected.description }}</p>
        <div class="tabs" role="tablist" aria-label="项目设置">
          <button type="button" role="tab" class="tab" :class="{ active: detailTab === 'members' }" :aria-selected="detailTab === 'members'" @click="detailTab = 'members'">成员</button>
          <button v-if="canAudit" type="button" role="tab" class="tab" :class="{ active: detailTab === 'audit' }" :aria-selected="detailTab === 'audit'" data-testid="project-tab-audit" @click="detailTab = 'audit'">审计</button>
          <button v-if="selected.effectiveRole === 'platform_admin'" type="button" role="tab" class="tab" :class="{ active: detailTab === 'limits' }" :aria-selected="detailTab === 'limits'" data-testid="project-tab-limits" @click="detailTab = 'limits'">配额</button>
          <button v-if="canManage" type="button" role="tab" class="tab" :class="{ active: detailTab === 'billing' }" :aria-selected="detailTab === 'billing'" data-testid="project-tab-billing" @click="detailTab = 'billing'">计费</button>
        </div>
        <ProjectBillingPanel v-if="detailTab === 'billing' && canManage" :key="`billing:${selected.id}`" :project-id="selected.id" />
        <ProjectLimitsPanel v-else-if="detailTab === 'limits' && selected.effectiveRole === 'platform_admin'" :project-id="selected.id" />
        <AuditEventsTable
          v-else-if="detailTab === 'audit' && canAudit"
          :key="`audit:${selected.id}`"
          :fetch-page="(query) => listProjectAuditEvents({ path: { id: selected!.id }, query })"
        />
        <template v-else>
        <h3>成员</h3>
        <template v-if="canManage">
        <form class="member-search" role="search" @submit.prevent="directory.load(searchText)">
          <input v-model.trim="searchText" class="text-input" placeholder="按用户名、姓名或邮箱搜索组织账号" aria-label="搜索组织账号" data-testid="member-search" />
          <AppSelect v-model="newMemberRole" aria-label="新成员角色">
            <option v-for="role in ROLES" :key="role" :value="role">{{ ROLE_LABEL[role] }}</option>
          </AppSelect>
          <button type="submit" class="tonal-button small" :disabled="searchText.length < 2">搜索</button>
        </form>
        <p class="hint">至少输入 2 个字符。最多显示 50 个结果，结果过多时请输入更精确的关键词。</p>
        <AsyncStateView v-if="directory.users.kind !== 'idle'" :state="directory.users" empty-text="没有找到匹配的账号。" @retry="directory.load(searchText)">
          <template #success="{ data }">
            <ul class="directory-results" aria-label="搜索结果">
              <li v-for="user in data" :key="`${user.issuer}\u0000${user.subjectId}`" class="directory-user">
                <span class="directory-user__name">
                  <strong>{{ user.displayName || user.username }}</strong>
                  <span>{{ user.username }}{{ user.email ? ` · ${user.email}` : '' }}</span>
                </span>
                <button
                  type="button"
                  class="filled-button small"
                  :disabled="Boolean(members.acting) || isMember(user)"
                  :data-testid="`member-add-${user.username}`"
                  @click="addMember(user)"
                >
                  {{ isMember(user) ? '已是成员' : `添加为 ${newMemberRole}` }}
                </button>
              </li>
            </ul>
          </template>
        </AsyncStateView>
        </template>
        <AsyncStateView :state="members.memberships" empty-text="没有成员。" @retry="members.load()">
          <template #success="{ data }">
            <DataTable :columns="memberColumns" :rows="data" aria-label="项目成员">
              <template #subjectId="{ row }"><code>{{ row.subjectId }}</code></template>
              <template #issuer="{ row }"><code class="issuer">{{ row.issuer }}</code></template>
              <template #role="{ row }">
                <AppSelect v-if="canManage" :model-value="row.role" :aria-label="`${row.subjectId} 的角色`" :disabled="Boolean(members.acting)" @update:model-value="(role) => members.changeRole(row, role as ProjectRole)">
                  <option v-for="role in ROLES" :key="role" :value="role">{{ ROLE_LABEL[role] }}</option>
                </AppSelect>
                <span v-else>{{ ROLE_LABEL[row.role as ProjectRole] }}</span>
              </template>
              <template #actions="{ row }">
                <button type="button" class="text-button small error" :disabled="Boolean(members.acting)" :data-testid="`member-remove-${row.subjectId}`" @click="members.remove(row)">移除</button>
              </template>
            </DataTable>
            <button v-if="members.hasMore" type="button" class="outlined-button small" :disabled="members.loadingMore" @click="members.loadMore()">加载更多成员</button>
          </template>
        </AsyncStateView>
        <DiagnosticBanner
          v-if="members.outcome"
          :diagnostic="members.outcome.diagnostic"
          :severity="members.outcome.kind === 'success' ? 'info' : 'error'"
        />
        </template>
      </section>
    </div>
    <ConfirmDialog
      :open="confirmDelete"
      title="删除项目？"
      description="项目仍有会话、资源或其他引用时不会删除，页面会列出这些引用。删除不可撤销。"
      confirm-text="删除"
      severity="error"
      @confirm="removeProject"
      @cancel="confirmDelete = false"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { listProjectAuditEvents } from '@labweaver/client-sdk'
import type { DirectoryUser, EffectiveProjectRole, PlatformProject, ProjectRole } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import AuditEventsTable from '@/components/supervisor/AuditEventsTable.vue'
import ProjectBillingPanel from '@/components/supervisor/ProjectBillingPanel.vue'
import ProjectLimitsPanel from '@/components/supervisor/ProjectLimitsPanel.vue'
import { useMe } from '@/composables/useAccount'
import { useDirectoryUsers, useProjectMemberships, useProjects } from '@/composables/useProjects'
import { shortId } from '@/utils/format'
import { projectReferenceLabel, projectReferenceLink } from '@/utils/projectReferences'
const ROLES: ProjectRole[] = ['owner', 'editor', 'viewer']
const ROLE_LABEL: Record<ProjectRole, string> = { owner: 'owner（所有者）', editor: 'editor（编辑者）', viewer: 'viewer（查看者）' }
const EFFECTIVE_ROLE_LABEL: Record<EffectiveProjectRole, string> = { owner: 'owner', editor: 'editor', viewer: 'viewer', org_admin: '组织管理员', platform_admin: '平台管理员' }
const route = useRoute()
const adminPage = computed(() => Boolean(route?.path.startsWith('/supervisor/')))
const { me, load: loadMe } = useMe()
const projects = useProjects()
const selectedId = ref<string | null>(null)
const members = useProjectMemberships(selectedId)
const newProject = reactive({ name: '', description: '', organizationId: '' })
const edit = reactive({ name: '', description: '' })
const directory = useDirectoryUsers()
const searchText = ref('')
const newMemberRole = ref<ProjectRole>('viewer')
const confirmDelete = ref(false)
const detailTab = ref<'members' | 'limits' | 'audit' | 'billing'>('members')
const myOrganizations = computed(() => (me.value.kind === 'success' ? me.value.data.organizations : []))
const selected = computed<PlatformProject | null>(() => projects.projects.kind === 'success'
  ? projects.projects.data.find((project) => project.id === selectedId.value) ?? null
  : null)
const canManage = computed(() => selected.value?.effectiveRole === 'owner' || selected.value?.effectiveRole === 'platform_admin')
const canAudit = canManage
const memberColumns = computed<DataTableColumn[]>(() => [
  { key: 'subjectId', title: '用户标识' },
  { key: 'issuer', title: '签发方', truncate: true },
  { key: 'role', title: '角色' },
  ...(canManage.value ? [{ key: 'actions', title: '操作' }] : []),
])
onMounted(() => void loadMe())
const references = computed(() => (projects.outcome?.references ?? []).map((reference) => ({
  reference,
  label: projectReferenceLabel(reference),
  link: selectedId.value ? projectReferenceLink(reference, selectedId.value) : null,
})))
function select(project: PlatformProject) {
  if (selectedId.value !== project.id) projects.outcome = null
  selectedId.value = project.id
  directory.clear()
}
function isMember(user: DirectoryUser): boolean {
  return members.memberships.kind === 'success'
    && members.memberships.data.some((member) => member.issuer === user.issuer && member.subjectId === user.subjectId)
}
watch(selected, (project) => {
  edit.name = project?.name ?? ''
  edit.description = project?.description ?? ''
}, { immediate: true })
async function createProject() {
  const created = await projects.create(newProject.name, newProject.description, newProject.organizationId || null)
  if (!created) return
  newProject.name = ''
  newProject.description = ''
  newProject.organizationId = ''
  selectedId.value = created.id
}
async function saveProject() {
  if (!selected.value) return
  await projects.update(selected.value, { name: edit.name, description: edit.description || null })
}
async function removeProject() {
  confirmDelete.value = false
  const project = selected.value
  if (!project) return
  if (await projects.remove(project)) selectedId.value = null
}
async function addMember(user: DirectoryUser) {
  await members.add({ issuer: user.issuer, subjectId: user.subjectId, role: newMemberRole.value })
}
</script>
<style scoped>
.project-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.page-header p, .hint, .project-item span { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.layout {
  display: grid;
  grid-template-columns: minmax(260px, 340px) 1fr;
  gap: var(--space-4);
  align-items: start;
}
@media (max-width: 900px) {
.layout { grid-template-columns: 1fr; }
}
.list-card, .detail-card { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-3); padding: var(--space-4); min-width: 0; overflow: hidden; }
.list-card h2, .detail-card h2 { font: var(--md-sys-title-medium); }
.detail-card h3 { font: var(--md-sys-title-small); }
.create-form, .edit-form { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-2); min-width: 0; }
.create-form :deep(.text-input), .edit-form :deep(.text-input), .create-form :deep(button) { width: 100%; min-width: 0; max-width: 100%; box-sizing: border-box; }
.member-search {
  display: grid;
  grid-template-columns: 1fr 180px auto;
  gap: var(--space-2);
  align-items: center;
}
@media (max-width: 900px) {
.member-search { grid-template-columns: 1fr; }
}
.directory-results {
  display: grid;
  gap: var(--space-1);
  max-height: 320px;
  overflow-y: auto;
  list-style: none;
}
.directory-user {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  padding: var(--space-2) var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
}
.directory-user__name { display: grid; gap: 2px; }
.directory-user__name span { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.project-list { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-1); list-style: none; min-width: 0; }
.project-item {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  width: 100%;
  min-width: 0;
  gap: 2px;
  padding: var(--space-2) var(--space-3);
  border: 1px solid transparent;
  border-radius: var(--md-sys-shape-small);
  background: transparent;
  text-align: start;
  overflow-wrap: anywhere;
}
.project-item.active, .project-item:hover {
  border-color: var(--md-sys-color-outline-variant);
  background: var(--md-sys-color-surface-container-low);
}
.field { display: grid; gap: var(--space-1); }
.actions { display: flex; gap: var(--space-2); }
.mono, .issuer { font-family: var(--md-sys-font-family-mono); }
.project-item .via-org {
  width: fit-content;
  padding: 0 var(--space-2);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-secondary-container);
  color: var(--md-sys-color-on-secondary-container);
  font: var(--md-sys-label-small);
}
.references { padding-left: var(--space-5); font: var(--md-sys-body-small); }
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
</style>

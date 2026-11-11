<template>
  <div class="project-admin-view">
    <header class="page-header">
      <h1>项目与成员</h1>
      <p>项目角色：owner 管理成员与项目设置；editor 可以创建、修改、执行和发布产物；viewer 只能查看和下载有权访问的文件。成员变更在成员的下一次请求时生效。</p>
    </header>

    <div class="layout">
      <section class="md-card list-card" aria-labelledby="admin-projects-title">
        <h2 id="admin-projects-title">项目</h2>
        <form class="create-form" @submit.prevent="createProject">
          <input v-model.trim="newProject.name" class="text-input" placeholder="项目名称" aria-label="项目名称" data-testid="project-new-name" />
          <input v-model.trim="newProject.description" class="text-input" placeholder="说明（可选）" aria-label="项目说明" />
          <button type="submit" class="filled-button small" :disabled="!newProject.name || Boolean(projects.acting)">创建项目</button>
        </form>
        <AsyncStateView :state="projects.projects" empty-text="还没有项目。" @retry="projects.load()">
          <template #success="{ data }">
            <ul class="project-list">
              <li v-for="project in data" :key="project.id">
                <button type="button" class="project-item" :class="{ active: selectedId === project.id }" @click="select(project)">
                  <strong>{{ project.name }}</strong>
                  <span><code>{{ shortId(project.id) }}</code> · 计费项目 {{ project.billingProjectId === project.id ? '本项目' : shortId(project.billingProjectId) }}</span>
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
        <form class="edit-form" @submit.prevent="saveProject">
          <label class="field">
            <span class="field-label">名称</span>
            <input v-model.trim="edit.name" class="text-input" />
          </label>
          <label class="field">
            <span class="field-label">说明</span>
            <input v-model.trim="edit.description" class="text-input" />
          </label>
          <div class="actions">
            <button type="submit" class="tonal-button small" :disabled="!edit.name || Boolean(projects.acting)">保存</button>
            <button type="button" class="outlined-button small danger-button" :disabled="Boolean(projects.acting)" @click="confirmDelete = true">删除项目</button>
          </div>
        </form>
        <div v-if="projects.outcome" class="outcome">
          <DiagnosticBanner
            :diagnostic="projects.outcome.diagnostic"
            :severity="projects.outcome.kind === 'success' ? 'info' : 'error'"
          />
          <ul v-if="projects.outcome.references?.length" class="references" data-testid="project-references">
            <li v-for="reference in projects.outcome.references" :key="`${reference.service}:${reference.objectId}`">
              {{ reference.service }} · {{ reference.kind }} · <code>{{ reference.objectId }}</code>
            </li>
          </ul>
        </div>

        <h3>成员</h3>
        <form class="member-form" @submit.prevent="addMember">
          <input v-model.trim="newMember.issuer" class="text-input mono" placeholder="身份签发方（issuer）" aria-label="身份签发方" />
          <input v-model.trim="newMember.subjectId" class="text-input mono" placeholder="用户标识（subject）" aria-label="用户标识" data-testid="member-subject" />
          <AppSelect v-model="newMember.role" aria-label="角色">
            <option v-for="role in ROLES" :key="role" :value="role">{{ ROLE_LABEL[role] }}</option>
          </AppSelect>
          <button type="submit" class="filled-button small" :disabled="!newMember.issuer || !newMember.subjectId || Boolean(members.acting)">添加成员</button>
        </form>
        <p class="hint">输入成员在身份系统中的签发方和用户标识（OIDC 的 iss 与 sub）。</p>
        <AsyncStateView :state="members.memberships" empty-text="没有成员。" @retry="members.load()">
          <template #success="{ data }">
            <DataTable :columns="memberColumns" :rows="data" aria-label="项目成员">
              <template #subjectId="{ row }"><code>{{ row.subjectId }}</code></template>
              <template #issuer="{ row }"><code class="issuer">{{ row.issuer }}</code></template>
              <template #role="{ row }">
                <AppSelect :model-value="row.role" :aria-label="`${row.subjectId} 的角色`" :disabled="Boolean(members.acting)" @update:model-value="(role) => members.changeRole(row, role as ProjectRole)">
                  <option v-for="role in ROLES" :key="role" :value="role">{{ ROLE_LABEL[role] }}</option>
                </AppSelect>
              </template>
              <template #actions="{ row }">
                <button type="button" class="text-button small error" :disabled="Boolean(members.acting)" @click="members.remove(row)">移除</button>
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
import { computed, reactive, ref, watch } from 'vue'
import type { PlatformProject, ProjectRole } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useProjectMemberships, useProjects } from '@/composables/useProjects'
import { shortId } from '@/utils/format'

const ROLES: ProjectRole[] = ['owner', 'editor', 'viewer']
const ROLE_LABEL: Record<ProjectRole, string> = { owner: 'owner（所有者）', editor: 'editor（编辑者）', viewer: 'viewer（查看者）' }

const projects = useProjects()
const selectedId = ref<string | null>(null)
const members = useProjectMemberships(selectedId)
const newProject = reactive({ name: '', description: '' })
const edit = reactive({ name: '', description: '' })
const newMember = reactive<{ issuer: string; subjectId: string; role: ProjectRole }>({ issuer: '', subjectId: '', role: 'viewer' })
const confirmDelete = ref(false)

const memberColumns: DataTableColumn[] = [
  { key: 'subjectId', title: '用户标识' },
  { key: 'issuer', title: '签发方', truncate: true },
  { key: 'role', title: '角色' },
  { key: 'actions', title: '操作' },
]

const selected = computed<PlatformProject | null>(() => projects.projects.kind === 'success'
  ? projects.projects.data.find((project) => project.id === selectedId.value) ?? null
  : null)

function select(project: PlatformProject) {
  selectedId.value = project.id
}

watch(selected, (project) => {
  edit.name = project?.name ?? ''
  edit.description = project?.description ?? ''
}, { immediate: true })

// Members of one realm share an issuer; prefill it from the members already listed.
watch(() => members.memberships, (state) => {
  if (state.kind === 'success' && !newMember.issuer) newMember.issuer = state.data[0]?.issuer ?? ''
})

async function createProject() {
  const created = await projects.create(newProject.name, newProject.description)
  if (!created) return
  newProject.name = ''
  newProject.description = ''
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

async function addMember() {
  const added = await members.add({ issuer: newMember.issuer, subjectId: newMember.subjectId, role: newMember.role })
  if (added) newMember.subjectId = ''
}
</script>

<style scoped>
.project-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p,
.hint,
.project-item span {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.layout {
  display: grid;
  grid-template-columns: minmax(260px, 340px) 1fr;
  gap: var(--space-4);
  align-items: start;
}

@media (max-width: 900px) {
  .layout {
    grid-template-columns: 1fr;
  }
}

.list-card,
.detail-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-4);
}

.list-card h2,
.detail-card h2 {
  font: var(--md-sys-title-medium);
}

.detail-card h3 {
  font: var(--md-sys-title-small);
}

.create-form,
.edit-form {
  display: grid;
  gap: var(--space-2);
}

.member-form {
  display: grid;
  grid-template-columns: 1fr 1fr 180px auto;
  gap: var(--space-2);
  align-items: center;
}

@media (max-width: 900px) {
  .member-form {
    grid-template-columns: 1fr;
  }
}

.project-list {
  display: grid;
  gap: var(--space-1);
  list-style: none;
}

.project-item {
  display: grid;
  width: 100%;
  gap: 2px;
  padding: var(--space-2) var(--space-3);
  border: 1px solid transparent;
  border-radius: var(--md-sys-shape-small);
  background: transparent;
  text-align: start;
}

.project-item.active,
.project-item:hover {
  border-color: var(--md-sys-color-outline-variant);
  background: var(--md-sys-color-surface-container-low);
}

.field {
  display: grid;
  gap: var(--space-1);
}

.field-label {
  font: var(--md-sys-label-medium);
}

.actions {
  display: flex;
  gap: var(--space-2);
}

.mono,
.issuer {
  font-family: var(--md-sys-font-family-mono);
}

.references {
  padding-left: var(--space-5);
  font: var(--md-sys-body-small);
}
</style>

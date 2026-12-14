<template>
  <div class="org-subjects">
    <form class="lw-form-row" role="search" @submit.prevent="directory.load(searchText)">
      <label class="lw-field lw-field--wide">
        <span class="lw-field-label">{{ kind === 'admins' ? '添加组织管理员' : '添加成员' }}</span>
        <input v-model.trim="searchText" class="text-input" placeholder="按用户名、姓名或邮箱搜索账号（至少 2 个字符）" :data-testid="`org-${kind}-search`" />
      </label>
      <button type="submit" class="tonal-button small" :disabled="searchText.length < 2">搜索</button>
    </form>
    <AsyncStateView v-if="directory.users.kind !== 'idle'" :state="directory.users" empty-text="没有找到匹配的账号。" @retry="directory.load(searchText)">
      <template #success="{ data }">
        <ul class="org-subjects__results" aria-label="搜索结果">
          <li v-for="user in data" :key="`${user.issuer}\u0000${user.subjectId}`">
            <span><strong>{{ user.displayName || user.username }}</strong> <span class="lw-hint">{{ user.username }}</span></span>
            <button type="button" class="filled-button small" :disabled="acting || listed(user)" @click="add(user)">
              {{ listed(user) ? '已在列表中' : '添加' }}
            </button>
          </li>
        </ul>
      </template>
    </AsyncStateView>
    <AsyncStateView :state="subjects" :empty-text="kind === 'admins' ? '还没有组织管理员。' : '还没有成员。'" @retry="load">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" :aria-label="kind === 'admins' ? '组织管理员' : '组织成员'">
          <template #username="{ row }">{{ row.username || '—' }}</template>
          <template #displayName="{ row }">{{ row.displayName || '—' }}</template>
          <template #subjectId="{ row }"><code class="lw-mono">{{ row.subjectId }}</code></template>
          <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
          <template #actions="{ row }">
            <button type="button" class="text-button small error" :disabled="acting" @click="remove(row)">移除</button>
          </template>
        </DataTable>
        <div v-if="nextCursor" class="lw-load-more">
          <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">{{ loadingMore ? '加载中…' : '加载更多' }}</button>
        </div>
      </template>
    </AsyncStateView>
    <DiagnosticBanner v-if="failure" :diagnostic="failure" />
  </div>
</template>
<script setup lang="ts">
import { onMounted, ref } from 'vue'
import {
  addOrganizationAdmin,
  addOrganizationMember,
  deleteOrganizationAdmin,
  deleteOrganizationMember,
  listOrganizationAdmins,
  listOrganizationMembers,
} from '@labweaver/client-sdk'
import type { DirectoryUser, OrganizationSubject } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useCursorList } from '@/composables/useCursorList'
import { useDirectoryUsers } from '@/composables/useProjects'
import type { DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
const props = defineProps<{ organizationId: string; kind: 'members' | 'admins' }>()
const columns: DataTableColumn[] = [
  { key: 'username', title: '用户名' },
  { key: 'displayName', title: '姓名' },
  { key: 'subjectId', title: '用户标识', truncate: true },
  { key: 'createdAt', title: '加入时间' },
  { key: 'actions', title: '操作' },
]
const directory = useDirectoryUsers()
const searchText = ref('')
const acting = ref(false)
const failure = ref<DiagnosticViewModel | null>(null)
const { state: subjects, nextCursor, loadingMore, load, loadMore } = useCursorList({
  fetchPage: (cursor) => {
    const list = props.kind === 'admins' ? listOrganizationAdmins : listOrganizationMembers
    return list({ path: { id: props.organizationId }, query: { limit: 50, ...(cursor ? { cursor } : {}) } })
  },
  loadErrorCode: 'ORG_SUBJECTS_LOAD_FAILED',
  loadErrorMessage: '加载列表失败。',
  moreErrorCode: 'ORG_SUBJECTS_MORE_FAILED',
  moreErrorMessage: '加载更多失败。',
  onMoreError: (diagnostic) => { failure.value = diagnostic },
})
function listed(user: DirectoryUser): boolean {
  return subjects.value.kind === 'success' && subjects.value.data.some((subject) => subject.issuer === user.issuer && subject.subjectId === user.subjectId)
}
async function add(user: DirectoryUser) {
  acting.value = true
  failure.value = null
  try {
    const send = props.kind === 'admins' ? addOrganizationAdmin : addOrganizationMember
    const result = await send({ path: { id: props.organizationId }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { issuer: user.issuer, subjectId: user.subjectId } })
    if (result.error) {
      failure.value = adminFailure(result.error, 'ORG_SUBJECT_ADD_FAILED', '添加失败。').diagnostic
      return
    }
    await load()
  } finally {
    acting.value = false
  }
}
async function remove(subject: OrganizationSubject) {
  acting.value = true
  failure.value = null
  try {
    const send = props.kind === 'admins' ? deleteOrganizationAdmin : deleteOrganizationMember
    const result = await send({
      path: { id: props.organizationId, subjectId: subject.subjectId },
      query: { issuer: subject.issuer },
      headers: { 'Idempotency-Key': idempotencyKey() },
    })
    if (result.error) {
      failure.value = adminFailure(result.error, 'ORG_SUBJECT_REMOVE_FAILED', '移除失败。').diagnostic
      return
    }
    await load()
  } finally {
    acting.value = false
  }
}
onMounted(load)
</script>
<style scoped>
.org-subjects { display: grid; gap: var(--space-3); }
.org-subjects__results {
  display: grid;
  gap: var(--space-1);
  max-height: 280px;
  overflow-y: auto;
  list-style: none;
}
.org-subjects__results li {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  padding: var(--space-2) var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
}
</style>

<template>
  <section class="md-card lw-card" aria-labelledby="course-members-title">
    <div class="lw-actions">
      <h2 id="course-members-title">{{ assistant ? '我负责的学生' : '课程成员' }}</h2>
      <label v-if="sections.kind === 'success'" class="filter" :for="id">
        筛选班级
        <select :id="id" v-model="filter" class="text-input" data-testid="members-filter">
          <option value="">全部可见成员</option>
          <option v-if="!assistant" value="unassigned">未分班</option>
          <option v-for="section in sections.data" :key="section.id" :value="section.id">{{ section.name }}</option>
        </select>
      </label>
      <button v-if="manage" type="button" class="filled-button small" :disabled="busy" data-testid="member-add" @click="edit(null)">添加成员</button>
    </div>
    <p v-if="manage" class="lw-hint">学生最多加入一个班，助教可负责多个班。先在「分班」中创建班级，再编辑成员。课程至少保留一名教师。</p>
    <DiagnosticBanner v-if="sections.kind === 'error'" :diagnostic="sections.diagnostic" :retryable="true" @retry="emit('retrySections')" />
    <DiagnosticBanner v-if="error" :diagnostic="error" :retryable="false" />
    <p v-if="busy" role="status">正在移除课程成员…</p>
    <DataTable :columns="columns" :rows="visible" aria-label="课程成员" empty-text="当前范围内没有成员。">
      <template #subjectId="{ row }">
        <strong>{{ memberName(row) }}</strong>
        <details v-if="!assistant"><summary>账号标识</summary><code class="lw-mono">{{ row.issuer }} · {{ row.subjectId }}</code></details>
      </template>
      <template #role="{ row }">{{ COURSE_ROLE_LABEL[row.role] }}</template>
      <template #sections="{ row }">{{ sectionNames(row) }}</template>
      <template #actions="{ row }">
        <div v-if="manage" class="lw-actions">
          <span v-if="lastTeacher(row)" class="lw-hint">最后一名教师</span>
          <template v-else>
            <button type="button" class="text-button small" :disabled="busy" :aria-label="`编辑 ${memberName(row)}`" :data-testid="`member-edit-${row.id}`" @click="edit(row)">编辑</button>
            <button type="button" class="danger-button small" :disabled="busy" :aria-label="`移除 ${memberName(row)}`" :data-testid="`member-remove-${row.id}`" @click="target = row">移除</button>
          </template>
        </div>
      </template>
    </DataTable>
    <CourseMemberDialog v-if="editing && manage" :course-id="courseId" :member="editing.member" :members="members" :own-id="ownId" :sections="sections" @close="editing = null" @saved="emit('changed', '成员已保存。')" @denied="emit('denied', $event)" @retry-sections="emit('retrySections')" />
    <ConfirmDialog :open="!!target" title="从课程中移除成员？" :description="removalMessage" confirm-text="确认移除" severity="error" @confirm="remove" @cancel="target = null" />
  </section>
</template>
<script setup lang="ts">
import { computed, ref, shallowRef, useId } from 'vue'
import { experimentRemoveMember, type CourseMember, type Section } from '@labweaver/client-sdk'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { COURSE_ROLE_LABEL, memberName } from '../labels'
import CourseMemberDialog from './CourseMemberDialog.vue'
const props = defineProps<{ courseId: string; ownId?: string; members: CourseMember[]; sections: AsyncState<Section[]>; manage: boolean; assistant: boolean }>()
const emit = defineEmits<{ changed: [notice: string]; retrySections: []; denied: [diagnostic: DiagnosticViewModel]; left: [] }>()
const id = useId()
const filter = ref('')
const busy = ref(false)
const error = ref<DiagnosticViewModel | null>(null)
const editing = shallowRef<{ member: CourseMember | null } | null>(null)
const target = shallowRef<CourseMember | null>(null)
const columns = computed(() => [
  { key: 'subjectId', title: '成员' }, { key: 'role', title: '角色' }, { key: 'sections', title: '班级' },
  ...(props.manage ? [{ key: 'actions', title: '操作' }] : []),
])
const teachers = computed(() => props.members.filter(m => m.role === 'teacher').length)
const names = computed(() => new Map(props.sections.kind === 'success' ? props.sections.data.map(s => [s.id, s.name]) : []))
const visible = computed(() => !filter.value ? props.members : props.members.filter(m => filter.value === 'unassigned'
  ? m.role !== 'teacher' && !m.sectionIds?.length : m.sectionIds?.includes(filter.value)))
const removalMessage = computed(() => {
  const member = target.value
  if (!member) return ''
  const effect = member.id === props.ownId ? '你将失去该课程的成员权限并返回课程列表。' : member.role === 'student'
    ? '该学生也将移出小组，重新入课时可保留个人历史，但不会自动回组。' : '该成员将失去课程管理权限。'
  return `移除${COURSE_ROLE_LABEL[member.role]} ${memberName(member)}？${effect}`
})
function lastTeacher(member: CourseMember) { return member.role === 'teacher' && teachers.value === 1 }
function sectionNames(member: CourseMember) {
  if (member.role === 'teacher') return '全课程'
  if (!member.sectionIds?.length) return '未分班'
  return member.sectionIds.map(id => names.value.get(id) ?? '班级信息不可用').join('、')
}
function edit(member: CourseMember | null) {
  error.value = null
  editing.value = { member }
}
async function remove() {
  const member = target.value
  if (!member || busy.value || !props.manage || lastTeacher(member)) return
  target.value = null
  busy.value = true
  error.value = null
  try {
    const result = await experimentRemoveMember({ path: { id: props.courseId }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { issuer: member.issuer, subjectId: member.subjectId } })
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'COURSE_REMOVE_FAILED', '移除成员失败，请刷新成员后重试。')
      if (diagnostic.status === 403 || diagnostic.status === 404) emit('denied', diagnostic)
      else {
        if (diagnostic.status === 409) diagnostic.nextStep = '课程必须保留至少一名教师。请刷新课程，必要时先指定另一位教师。'
        error.value = diagnostic
      }
      return
    }
    if (member.id === props.ownId) emit('left')
    else emit('changed', '成员已移除。')
  } finally { busy.value = false }
}
</script>
<style scoped>
h2 { margin-inline-end: auto; }
.filter { display: flex; align-items: center; gap: var(--space-2); min-inline-size: 0; white-space: nowrap; }
.filter select { min-inline-size: 0; }
summary { cursor: pointer; color: var(--md-sys-color-primary); }
</style>

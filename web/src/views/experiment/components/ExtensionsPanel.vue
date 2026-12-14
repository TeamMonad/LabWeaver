<template>
  <section class="md-card lw-card" aria-labelledby="extensions-title">
    <div class="lw-actions">
      <h2 id="extensions-title">延期</h2>
      <button v-if="!archived && releases.length" type="button" class="filled-button" data-testid="extension-grant-open" @click="open = true">登记延期</button>
    </div>
    <p role="status">{{ notice }}</p>
    <AsyncStateView :state="extensions" empty-text="还没有延期。" @retry="load">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="延期列表">
          <template #subjectId="{ row }">{{ row.subjectId ?? groupName(row.groupId) }}</template>
          <template #dueAt="{ row }">{{ formatTimestamp(row.dueAt) }}</template>
        </DataTable>
      </template>
    </AsyncStateView>
    <FormDialog :open="open" title="登记延期" :busy="busy" @close="open = false">
      <label class="lw-field">
        <span class="lw-field-label">实验版本</span>
        <select v-model="releaseId" class="text-input" data-testid="extension-release">
          <option v-for="release in releases" :key="release.id" :value="release.id">v{{ release.version }} · {{ release.snapshot.title }}</option>
        </select>
      </label>
      <DiagnosticBanner v-if="groups.kind === 'error'" :diagnostic="groups.diagnostic" @retry="loadGroups" />
      <label v-if="groupMode" class="lw-field">
        <span class="lw-field-label">小组</span>
        <select v-model="targetId" class="text-input" data-testid="extension-group">
          <option value="" disabled>请选择小组</option>
          <option v-for="group in groupList" :key="group.id" :value="group.id">{{ group.name }}</option>
        </select>
      </label>
      <label v-else class="lw-field">
        <span class="lw-field-label">学生</span>
        <select v-model="targetId" class="text-input" data-testid="extension-subject">
          <option value="" disabled>请选择学生</option>
          <option v-for="student in students" :key="student.id" :value="student.id">{{ memberName(student) }} · {{ student.issuer }}</option>
        </select>
      </label>
      <label class="lw-field"><span class="lw-field-label">新截止时间（{{ localZone }}）</span><AppDateTimePicker v-model="due" data-testid="extension-due" /></label>
      <label class="lw-field"><span class="lw-field-label">原因</span><input v-model.trim="reason" class="text-input" data-testid="extension-reason" /></label>
      <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
      <template #actions>
        <button type="button" class="text-button" :disabled="busy" @click="open = false">取消</button>
        <button type="button" class="filled-button" :disabled="busy" data-testid="extension-submit" @click="grant">登记</button>
      </template>
    </FormDialog>
  </section>
</template>
<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { experimentGrantExtension, experimentListExtensions, experimentListGroups, type CourseMember, type Release } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { localZone, toInstant, useCollection, watchCourseDenial } from '../teaching'
import { memberName } from '../labels'
const props = defineProps<{ experimentId: string; courseId: string; releases: Release[]; students: CourseMember[]; archived: boolean }>()
const { state: extensions, load } = useCollection(cursor => experimentListExtensions({ path: { id: props.experimentId }, query: { limit: 100, cursor } }), 'EXPERIMENT_EXTENSIONS_FAILED', '延期')
const { state: groups, items: groupList, load: loadGroups } = useCollection(cursor => experimentListGroups({ path: { id: props.courseId }, query: { limit: 100, cursor } }), 'COURSE_GROUPS_FAILED', '课程小组')
const columns = [{ key: 'subjectId', title: '学生或小组' }, { key: 'dueAt', title: '新截止时间' }, { key: 'reason', title: '原因' }, { key: 'grantedBy', title: '登记人' }]
const releaseId = ref(props.releases[0]?.id)
const groupMode = computed(() => props.releases.find(r => r.id === releaseId.value)?.snapshot.assignmentMode === 'group')
const open = ref(false)
const busy = ref(false)
const targetId = ref('')
const due = ref('')
const reason = ref('')
const notice = ref('')
const diagnostic = ref<DiagnosticViewModel | null>(null)
watchCourseDenial(() => diagnostic.value, () => extensions.value.kind === 'error' ? extensions.value.diagnostic : null)
function groupName(id: string) { return groupList.value.find(g => g.id === id)?.name ?? shortId(id) }
async function grant() {
  const dueAt = toInstant(due.value)
  const student = props.students.find(s => s.id === targetId.value)
  const group = groupList.value.find(g => g.id === targetId.value)
  if (!dueAt || !reason.value || (groupMode.value ? !group : !student)) {
    diagnostic.value = makeDiagnostic('EXTENSION_INVALID', '请选定延期对象，填写有效的新截止时间和延期原因。')
    return
  }
  busy.value = true
  try {
    const result = await experimentGrantExtension({
      path: { id: props.experimentId }, headers: { 'Idempotency-Key': idempotencyKey() },
      body: { releaseId: releaseId.value, issuer: student?.issuer, subjectId: student?.subjectId, groupId: group?.id, dueAt, reason: reason.value },
    })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_EXTENSION_FAILED', '登记延期失败。')
      return
    }
    open.value = false
    targetId.value = due.value = reason.value = ''
    diagnostic.value = null
    notice.value = '延期已登记。'
    await load()
  } finally { busy.value = false }
}
watch(releaseId, () => { targetId.value = '' })
onMounted(() => {
  void load()
  if (props.releases.some(r => r.snapshot.assignmentMode === 'group')) void loadGroups()
})
</script>

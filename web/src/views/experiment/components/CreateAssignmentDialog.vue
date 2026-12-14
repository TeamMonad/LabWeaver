<template>
  <FormDialog open :title="staff ? '创建作业' : '开始作业'" :busy="busy" @close="emit('close')">
    <form :id="id" class="lw-form" method="post" @submit.prevent="submit">
      <label v-if="staff" class="lw-field">
        <span class="lw-field-label">实验版本</span>
        <select v-model="releaseId" class="text-input" name="release" data-testid="assignment-release">
          <option v-for="release in releases" :key="release.id" :value="release.id">v{{ release.version }} · {{ release.snapshot.title }}</option>
        </select>
      </label>
      <p v-else>v{{ current.version }} · {{ current.snapshot.title }}。创建后请在作业工作区编写并保存文件。</p>
      <AsyncStateView :state="clusterState" empty-text="暂无可用集群，请联系管理员。" @retry="loadClusters">
        <template #success>
          <label v-if="clusters.length" class="lw-field">
            <span class="lw-field-label">运行集群</span>
            <select v-model="clusterId" class="text-input" name="cluster" required data-testid="assignment-cluster">
              <option v-for="cluster in clusters" :key="cluster.id" :value="cluster.id">{{ cluster.name }}</option>
            </select>
          </label>
          <p v-else class="lw-form-error">没有就绪的集群，请联系管理员。</p>
        </template>
      </AsyncStateView>
      <template v-if="groupMode">
        <AsyncStateView :state="groups" empty-text="请先由教师分配课程小组。" @retry="loadGroups">
          <template #success>
            <p v-if="!groupList.length" class="lw-hint">当前负责的班级中没有可管理的小组。</p>
            <label v-else class="lw-field">
              <span class="lw-field-label">小组</span>
              <select v-model="groupId" class="text-input" name="group" required data-testid="assignment-group">
                <option value="" disabled>请选择小组</option>
                <option v-for="group in groupList" :key="group.id" :value="group.id">{{ group.name }}</option>
              </select>
            </label>
          </template>
        </AsyncStateView>
      </template>
      <template v-else-if="staff && experiment.courseId">
        <label v-if="students.length" class="lw-field">
          <span class="lw-field-label">课程学生</span>
          <select v-model="memberId" class="text-input" name="member" required data-testid="assignment-subject">
            <option value="" disabled>请选择学生</option>
            <option v-for="student in students" :key="student.id" :value="student.id">{{ memberName(student) }} · {{ student.issuer }}</option>
          </select>
        </label>
        <p v-else>{{ assistant ? '当前负责班级中尚无学生，请联系教师核对分班。' : '请先邀请学生加入课程。' }}</p>
        <details v-if="!assistant"><summary>指定已绑定课程付款的项目</summary><ProjectPicker v-model="projectId" optional label="作业项目" test-id="assignment-project" /></details>
      </template>
      <DiagnosticBanner v-if="templateState.kind === 'error'" :diagnostic="templateState.diagnostic" @retry="loadTemplates" />
      <p v-else-if="templateState.kind === 'loading'" class="lw-hint">读取工作区参数…</p>
      <p v-else-if="!template" class="lw-hint">无法查看模板参数。若教师要求指定参数，可在高级设置填写。</p>
      <p v-else class="lw-hint">工作区：{{ templateVersionLabel(template) }}</p>
      <details :open="!!required.length">
        <summary>高级设置 · 模板参数</summary>
        <p v-if="required.length" class="lw-hint">必填参数：{{ required.join('、') }}。请按实验说明填写。</p>
        <label class="lw-field">
          <span class="lw-field-label">参数（JSON 对象）</span>
          <textarea v-model="parameters" class="text-input lw-mono" name="parameters" rows="3" data-testid="assignment-parameters"></textarea>
        </label>
      </details>
      <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
    </form>
    <template #actions>
      <button type="button" class="text-button" :disabled="busy" @click="emit('close')">取消</button>
      <button type="submit" :form="id" class="filled-button" :disabled="busy || !clusters.length || (groupMode && !groupList.length) || (staff && !!experiment.courseId && !groupMode && !students.length)" data-testid="assignment-submit">{{ busy ? '创建中…' : '创建作业' }}</button>
    </template>
  </FormDialog>
</template>
<script setup lang="ts">
import { computed, onMounted, ref, useId, watch } from 'vue'
import { experimentCreateAssignment, experimentListGroups, listClusters, listTemplates, type CourseMember, type Experiment, type ExperimentAccepted, type Release } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { templateVersionLabel } from '@/utils/workspace'
import { useCollection, watchCourseDenial } from '../teaching'
import { memberName, studentDirectory } from '../labels'
import ProjectPicker from './ProjectPicker.vue'
const props = defineProps<{ experiment: Experiment; releases: Release[]; initial: Release; staff: boolean; assistant: boolean; students: CourseMember[] }>()
const emit = defineEmits<{ close: []; created: [result: ExperimentAccepted] }>()
const id = useId()
const busy = ref(false)
const diagnostic = ref<DiagnosticViewModel | null>(null)
watchCourseDenial(() => diagnostic.value)
const releaseId = ref(props.initial.id)
const current = computed(() => props.releases.find(r => r.id === releaseId.value) ?? props.initial)
const groupMode = computed(() => current.value.snapshot.assignmentMode === 'group')
const clusterId = ref('')
const memberId = ref('')
const groupId = ref('')
const projectId = ref('')
const parameters = ref('{}')
const { state: clusterState, items: clusterList, load: loadClusters } = useCollection(cursor => listClusters({ query: { limit: 100, cursor } }), 'CLUSTER_LIST_FAILED', '集群')
const clusters = computed(() => clusterList.value.filter(cluster => cluster.status === 'ready'))
const { state: groups, items: allGroups, load: loadGroups } = useCollection(cursor => experimentListGroups({ path: { id: props.experiment.courseId! }, query: { limit: 100, cursor } }), 'COURSE_GROUPS_FAILED', '课程小组')
const groupList = computed(() => props.assistant ? allGroups.value.filter(studentDirectory(props.students).includesGroup) : allGroups.value)
const { state: templateState, items: templates, load: loadTemplates } = useCollection(cursor => listTemplates({ query: { limit: 200, cursor } }), 'ASSIGNMENT_TEMPLATE_FAILED', '模板参数')
const template = computed(() => templates.value.find(t => t.id === current.value.snapshot.templateVersionId))
const required = computed(() => Object.entries(template.value?.parameters ?? {}).filter(([, param]) => param.default == null).map(([name]) => name))
watch(clusters, list => { clusterId.value = list[0]?.id ?? '' })
watch(groupMode, group => { if (group && props.experiment.courseId) void loadGroups() }, { immediate: true })
watch(releaseId, () => { parameters.value = '{}'; diagnostic.value = null })
onMounted(() => { void loadClusters(); void loadTemplates() })
async function submit() {
  if (busy.value || !clusterId.value) return
  const student = props.students.find(s => s.id === memberId.value)
  const group = groupMode.value ? groupList.value.find(g => g.id === groupId.value) : null
  if (groupMode.value ? !group : props.staff && props.experiment.courseId && !student) {
    diagnostic.value = makeDiagnostic('ASSIGNMENT_TARGET_REQUIRED', '请选择学生或小组。')
    return
  }
  let values: Record<string, unknown>
  try {
    values = JSON.parse(parameters.value)
  } catch {
    diagnostic.value = makeDiagnostic('ASSIGNMENT_PARAMETERS_INVALID', '模板参数格式有误。请填写 JSON 对象，无参数时填写 {}。')
    return
  }
  if (!values || typeof values !== 'object' || Array.isArray(values) || required.value.some(name => values[name] == null)) {
    diagnostic.value = makeDiagnostic('ASSIGNMENT_PARAMETERS_INVALID', '请填写 JSON 对象，确保所有必填参数都有值。')
    return
  }
  busy.value = true
  diagnostic.value = null
  try {
    const result = await experimentCreateAssignment({
      path: { id: props.experiment.id }, headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        releaseId: current.value.id, clusterId: clusterId.value, parameters: values,
        projectId: group ? group.projectId : props.experiment.courseId ? projectId.value || null : props.experiment.projectId,
        ...(group ? { groupId: group.id } : student ? { subject: { issuer: student.issuer, subjectId: student.subjectId } } : {}),
      },
    })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_ASSIGNMENT_CREATE_FAILED', '创建作业失败，请核对课程成员、模板参数和运行集群。')
      return
    }
    emit('created', result.data)
  } finally {
    busy.value = false
  }
}
</script>
<style scoped>
.lw-field, .lw-form { min-inline-size: 0; grid-template-columns: minmax(0, 1fr); }
summary { cursor: pointer; color: var(--md-sys-color-primary); padding-block: var(--space-2); }
</style>

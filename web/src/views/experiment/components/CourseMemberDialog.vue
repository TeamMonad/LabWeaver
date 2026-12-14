<template>
  <FormDialog open :title="member ? '编辑课程成员' : '添加成员'" :busy="busy" @close="emit('close')">
    <template v-if="!member">
      <form v-if="!manual" class="lw-form-row" role="search" aria-label="查找账号" @submit.prevent="directory.load(query)">
        <label class="lw-field lw-field--wide" :for="`${id}-query`">
          <span class="lw-field-label">用户名、姓名或邮箱（至少 2 个字符）</span>
          <input :id="`${id}-query`" v-model.trim="query" type="search" name="query" class="text-input" autofocus required minlength="2" :disabled="busy" data-testid="member-search" @input="clearUser" />
        </label>
        <button class="tonal-button" type="submit" :disabled="busy || directory.users.kind === 'loading'" data-testid="member-search-submit">搜索</button>
      </form>
      <AsyncStateView v-if="!manual && directory.users.kind !== 'idle'" :state="directory.users" empty-text="未找到该账号。可请学生通过邀请加入，或使用名单导入。" @retry="directory.load(query)">
        <template #success="{ data }">
          <fieldset class="options">
            <legend>选择账号</legend>
            <label v-for="user in data" :key="`${user.issuer}:${user.subjectId}`">
              <input v-model="chosen" type="radio" name="account" :value="user" :disabled="busy || listed(user)" />
              {{ user.displayName }} · {{ user.username }}{{ listed(user) ? '（已在课程中）' : '' }}
            </label>
          </fieldset>
        </template>
      </AsyncStateView>
      <p v-if="directory.users.kind === 'error'" class="lw-hint">没有目录搜索权限时，可邀请学生入课后再编辑其角色，或使用已知的账号标识。</p>
      <button type="button" class="text-button small" :disabled="busy" data-testid="member-mode" @click="manual = !manual; clearUser()">{{ manual ? '改为搜索账号' : '使用已知的账号标识' }}</button>
    </template>
    <form :id="id" class="lw-form" method="post" aria-label="成员角色和分班" @submit.prevent="save">
      <p v-if="member" class="identity">{{ memberName(member) }} · {{ member.issuer }}<br />{{ member.subjectId }}</p>
      <template v-else-if="manual">
        <label class="lw-field">身份来源（Issuer）<input v-model.trim="issuer" class="text-input" name="issuer" required :disabled="busy" data-testid="member-issuer" /></label>
        <label class="lw-field">账号标识（Subject ID）<input v-model.trim="subjectId" class="text-input lw-mono" name="subject" required :disabled="busy" data-testid="member-subject" /></label>
      </template>
      <label class="lw-field" :for="`${id}-role`">
        <span class="lw-field-label">课程角色</span>
        <select :id="`${id}-role`" v-model="role" class="text-input" name="role" :disabled="busy" data-testid="member-role" @change="sectionIds = []; error = null">
          <option v-for="(label, key) in COURSE_ROLE_LABEL" :key="key" :value="key">{{ label }}</option>
        </select>
      </label>
      <p v-if="role === 'teacher'" class="lw-hint">教师可管理全课程，不需要分班。</p>
      <template v-else>
        <DiagnosticBanner v-if="sections.kind === 'error'" :diagnostic="sections.diagnostic" :retryable="true" @retry="emit('retrySections')" />
        <p v-else-if="sections.kind === 'loading'" class="lw-hint">正在读取班级…</p>
        <p v-else-if="sections.kind === 'empty'" class="lw-hint">尚未建班，可先保存成员，再到「分班」新建班级。</p>
        <template v-else-if="sections.kind === 'success'">
          <label v-if="role === 'student'" class="lw-field" :for="`${id}-section`">
            <span class="lw-field-label">学生班级（最多一个）</span>
            <select :id="`${id}-section`" v-model="studentSection" name="section" class="text-input" :disabled="busy" data-testid="member-section">
              <option value="">未分班</option>
              <option v-for="section in sections.data" :key="section.id" :value="section.id">{{ section.name }}</option>
            </select>
          </label>
          <fieldset v-else class="options" :disabled="busy" :aria-describedby="`${id}-scope`">
            <legend>助教负责的班级（可多选）</legend>
            <label v-for="section in sections.data" :key="section.id">
              <input v-model="sectionIds" name="sections" type="checkbox" :value="section.id" :data-testid="`member-section-${section.id}`" />{{ section.name }}
            </label>
          </fieldset>
        </template>
        <p v-if="role === 'assistant'" :id="`${id}-scope`" class="lw-hint">{{ sectionIds.length ? '助教只能管理所选班级的学生，以及全部组员均在其负责班级的小组。' : '未分班的助教不能查看学生作业、评分或导出成绩。' }}</p>
      </template>
      <p v-if="member?.role === 'student' && role !== 'student'" class="lw-form-error">更改角色会同时移出学生所在的小组，转回学生不会自动恢复分组。</p>
      <DiagnosticBanner v-if="error" :diagnostic="error" :retryable="false" />
    </form>
    <template #actions>
      <button type="button" class="text-button" :disabled="busy" @click="emit('close')">取消</button>
      <button type="submit" :form="id" class="filled-button" :disabled="busy || (role !== 'teacher' && !sectionsReady)" data-testid="member-submit">{{ busy ? '保存中…' : member ? '保存修改' : '添加成员' }}</button>
    </template>
  </FormDialog>
  <ConfirmDialog :open="confirm" title="确认更改课程角色？" :description="changeDescription" confirm-text="更改角色" severity="warning" @cancel="confirm = false" @confirm="persist" />
</template>
<script setup lang="ts">
import { computed, ref, useId } from 'vue'
import { experimentSetMember, type CourseMember, type CourseRole, type DirectoryUser, type Section } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useDirectoryUsers } from '@/composables/useProjects'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { COURSE_ROLE_LABEL, memberName } from '../labels'

const props = defineProps<{ courseId: string; member: CourseMember | null; members: CourseMember[]; sections: AsyncState<Section[]>; ownId?: string }>()
const emit = defineEmits<{ close: []; saved: []; retrySections: []; denied: [diagnostic: DiagnosticViewModel] }>()
const id = useId()
const directory = useDirectoryUsers()
const query = ref('')
const chosen = ref<DirectoryUser>()
const manual = ref(false)
const issuer = ref('')
const subjectId = ref('')
const role = ref<CourseRole>(props.member?.role ?? 'student')
const sectionIds = ref([...(props.member?.sectionIds ?? [])])
const sectionsReady = computed(() => props.sections.kind === 'success' || props.sections.kind === 'empty')
const studentSection = computed({ get: () => sectionIds.value[0] ?? '', set: value => { sectionIds.value = value ? [value] : [] } })
const busy = ref(false)
const confirm = ref(false)
const error = ref<DiagnosticViewModel | null>(null)
const changeDescription = computed(() => {
  const member = props.member
  if (!member) return ''
  const impact = member.id === props.ownId ? '你会失去原有的课程权限。' : member.role === 'student' ? '该学生将移出所在小组。' : ''
  return `将 ${memberName(member)} 从${COURSE_ROLE_LABEL[member.role]}改为${COURSE_ROLE_LABEL[role.value]}。${impact}`
})
function listed(user: Pick<DirectoryUser, 'issuer' | 'subjectId'>) {
  return props.members.some(m => m.issuer === user.issuer && m.subjectId === user.subjectId)
}
function clearUser() {
  directory.clear()
  chosen.value = undefined
  error.value = null
}
function save() {
  if (props.member && role.value !== props.member.role) confirm.value = true
  else void persist()
}
async function persist() {
  confirm.value = false
  if (busy.value) return
  const account = props.member ?? (manual.value ? { issuer: issuer.value, subjectId: subjectId.value } : chosen.value)
  if (!account?.issuer || !account.subjectId) {
    error.value = makeDiagnostic('MEMBER_IDENTITY_REQUIRED', '请选择账号，或填写完整的身份来源与账号标识。')
    return
  }
  if (!props.member && listed(account)) {
    error.value = makeDiagnostic('MEMBER_ALREADY_EXISTS', '该账号已经在课程中，请从成员列表编辑其角色和班级。')
    return
  }
  busy.value = true
  error.value = null
  try {
    const result = await experimentSetMember({
      path: { id: props.courseId }, headers: { 'Idempotency-Key': idempotencyKey() },
      body: { issuer: account.issuer, subjectId: account.subjectId, role: role.value, sectionIds: role.value === 'teacher' ? [] : sectionIds.value },
    })
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'COURSE_MEMBER_FAILED', '保存失败，请核对成员身份与班级后重试。')
      if (diagnostic.status === 403 || diagnostic.status === 404) emit('denied', diagnostic)
      else error.value = diagnostic
      return
    }
    emit('saved')
  } finally { busy.value = false }
}
</script>
<style scoped>
.lw-form, .lw-field, .options { min-inline-size: 0; grid-template-columns: minmax(0, 1fr); }
.options { display: grid; border: 1px solid var(--md-sys-color-outline-variant); padding-inline: var(--space-3); border-radius: var(--md-sys-shape-medium); }
.options label { display: flex; align-items: center; gap: var(--space-2); min-block-size: 44px; cursor: pointer; }
.identity, .options label { overflow-wrap: anywhere; }
.options input { inline-size: 1.15em; block-size: 1.15em; flex: none; accent-color: var(--md-sys-color-primary); }
.options label:has(:disabled) { cursor: not-allowed; color: var(--md-sys-color-on-surface-variant); }
</style>

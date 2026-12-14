<template>
  <div class="lw-form private-cases">
    <p class="lw-hint">只可选实验项目中的非空 cases.json（不超过 2 MiB）。请先在仅教师可访问的项目中发布产物，保留到最后一次评测结束。不要把用例或答案写入实验说明。</p>
    <div class="lw-actions">
      <a :href="`/sandboxes?projectId=${encodeURIComponent(projectId)}`" target="_blank" rel="noopener">打开实验项目的 Sandbox</a>
      <button type="button" class="text-button small" :disabled="resources.kind === 'loading'" data-testid="cases-refresh" @click="loadResources">刷新资源与产物</button>
    </div>
    <DiagnosticBanner v-if="resources.kind === 'error'" :diagnostic="resources.diagnostic" @retry="loadResources" />
    <p v-else-if="resources.kind === 'loading'" class="lw-hint">正在读取实验项目的资源…</p>
    <p v-else-if="!sources.length" class="lw-hint" role="status">还没有可用的资源。请先在实验项目中创建 Sandbox 会话并发布 cases.json，再刷新。</p>
    <div v-else class="lw-field">
      <label class="lw-field-label" :for="`${id}-resource`">产物来源（必选）</label>
      <select :id="`${id}-resource`" ref="resourceSelect" v-model="resourceId" name="casesResource" required class="text-input" data-testid="cases-resource"
        :aria-invalid="!!error && !resourceId" :aria-describedby="error && !resourceId ? `${id}-error` : undefined">
        <option value="" disabled>选择发布产物的资源</option>
        <option v-for="source in sources" :key="source.resourceId" :value="source.resourceId">{{ resourceLabel(source) }}</option>
      </select>
    </div>
    <template v-if="resourceId">
      <DiagnosticBanner v-if="files.kind === 'error'" :diagnostic="files.diagnostic" @retry="loadFiles" />
      <p v-else-if="files.kind === 'loading'" class="lw-hint">正在读取产物…</p>
      <p v-else-if="!candidates.length" role="status" class="lw-hint">该资源没有名为 cases.json 的有效产物。请使用这个文件名在根目录发布，或切换来源。</p>
      <div v-else class="lw-field">
        <label class="lw-field-label" :for="`${id}-artifact`">cases.json 版本（必选）</label>
        <select :id="`${id}-artifact`" ref="artifactSelect" v-model="artifactId" class="text-input" name="casesArtifact" required data-testid="cases-artifact"
          :aria-invalid="!!error" :aria-describedby="error ? `${id}-error` : undefined" @change="error = ''">
          <option value="" disabled>按发布时间与摘要选择</option>
          <option v-for="file in candidates" :key="file.artifactId" :value="file.artifactId" :disabled="!!reason(file)">
            {{ formatTimestamp(file.createdAt) }} · {{ formatBytes(file.size) }} · {{ truncateSha256(file.sha256) }} {{ reason(file) }}
          </option>
        </select>
        <p v-if="selected" class="lw-hint">产物保留至 {{ formatTimestamp(selected.expiresAt) }}。{{ reason(selected) }}</p>
        <p v-else-if="candidates.every(file => !!reason(file))" class="lw-hint" role="status">没有可选版本。请重新发布不超过 2 MiB 的非空文件，保留期限须晚于截止或迟交截止时间。</p>
      </div>
    </template>
    <p v-if="error" :id="`${id}-error`" ref="message" tabindex="-1" role="alert" class="lw-form-error" data-testid="cases-error">{{ error }}</p>
  </div>
</template>
<script setup lang="ts">
import { computed, onMounted, onScopeDispose, ref, useId, watch } from 'vue'
import { getArtifact, listResourceArtifacts, listResources, type Artifact, type Resource } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { formatBytes, formatTimestamp, shortId, truncateSha256 } from '@/utils/format'
import { resourceKindLabel } from '@/utils/workspace'
import { useCollection } from '../teaching'

const props = defineProps<{ projectId: string; expiresAfter: string | null }>()
const id = useId()
const resourceId = ref('')
const artifactId = ref('')
const resourceSelect = ref<HTMLSelectElement>()
const artifactSelect = ref<HTMLSelectElement>()
const message = ref<HTMLElement>()
const error = ref('')
const { state: resources, items, load: loadResources } = useCollection(cursor => listResources({ query: { projectId: props.projectId, limit: 100, cursor } }), 'CASES_RESOURCES_FAILED', '实验项目资源')
const sources = computed(() => items.value.filter(r => r.projectId === props.projectId && (r.kind === 'container' || r.kind === 'task') && r.owner.ownerService !== 'experiment'))
const { state: files, items: artifacts, load: loadFiles, reset } = useCollection(cursor => listResourceArtifacts({ path: { id: resourceId.value }, query: { limit: 100, cursor } }), 'CASES_ARTIFACTS_FAILED', '评分用例产物')
const candidates = computed(() => artifacts.value.filter(file => file.projectId === props.projectId && file.resourceId === resourceId.value && file.name === 'cases.json'))
const selected = computed(() => candidates.value.find(file => file.artifactId === artifactId.value))
const controller = new AbortController()
onScopeDispose(() => controller.abort())
function resourceLabel(resource: Resource) {
  const owner = resource.owner.ownerService
  const kind = owner === 'sandbox' ? 'Sandbox' : owner === 'workspace' ? '工作区容器' : resourceKindLabel(resource.kind)
  const identifier = owner === 'sandbox' ? resource.owner.ownerId : resource.resourceId
  return `${kind} · ${formatTimestamp(resource.createdAt)} · ${shortId(identifier)}`
}
function reason(file: Artifact) {
  if (!(file.size > 0)) return '空文件，无法评分。'
  if (file.size > 2 * 1024 * 1024) return '超过 2 MiB，请缩小文件后重新发布。'
  const expires = Date.parse(file.expiresAt)
  if (!(expires > Date.now())) return '产物已过期。'
  if (props.expiresAfter && expires <= Date.parse(props.expiresAfter)) return '保留期限不足，请延长至迟交截止或截止时间之后。'
  return ''
}
watch(sources, rows => { resourceId.value = rows.length === 1 ? rows[0].resourceId : '' })
watch(resourceId, value => {
  artifactId.value = error.value = ''
  reset()
  if (value) void loadFiles()
})
watch(() => props.expiresAfter, () => { error.value = '' })
onMounted(loadResources)
function invalid(text: string) {
  error.value = text
  return null
}
function focusError() {
  if (error.value) ((resourceId.value ? artifactSelect.value : resourceSelect.value) ?? message.value)?.focus()
}
// Only read metadata here. The service validates the private test document;
// its contents and signed download links must never become release data.
async function verify() {
  const file = selected.value
  if (!resourceId.value) return invalid('请选择实验项目的产物来源，或切换到内置用例。')
  if (!file) return invalid('请选择一个非空、保留期限足够的 cases.json 产物。')
  const issue = reason(file)
  if (issue) return invalid(issue)
  const result = await getArtifact({ path: { artifactId: file.artifactId }, signal: controller.signal })
  if (controller.signal.aborted) return null
  if (result.error) return invalid('无法核验用例产物。请确认你仍有权限、产物未被删除或过期，再刷新资源与产物。')
  const verified = result.data
  if (selected.value !== file || verified.artifactId !== file.artifactId || verified.projectId !== props.projectId || verified.resourceId !== file.resourceId || verified.name !== 'cases.json' || verified.sha256 !== file.sha256) {
    return invalid('产物与所选版本或实验项目不符，请刷新资源与产物后重新选择。')
  }
  const problem = reason(verified)
  return problem ? invalid(problem) : verified.artifactId
}
defineExpose({ verify, focusError })
</script>
<style scoped>
.private-cases, .lw-field { min-inline-size: 0; grid-template-columns: minmax(0, 1fr); }
select { min-inline-size: 0; max-inline-size: 100%; }
select[aria-invalid='true'] { border-color: var(--md-sys-color-error); }
</style>

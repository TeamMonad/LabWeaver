<template>
  <div class="machine-form">
    <div class="fields">
      <label :for="`${id}-name`">
        模板名称
        <input v-bind="field('name')" v-model="draft.name" class="text-input" required :readonly="!!family" placeholder="例如：数据分析环境" data-testid="tpl-name">
      </label>
      <label :for="`${id}-version`">
        版本
        <input v-bind="field('version')" v-model="draft.version" class="text-input" required spellcheck="false" autocapitalize="none" data-testid="tpl-version-input">
      </label>
    </div>
    <label :for="`${id}-size`">
      项目共享目录 /workspace（GiB）
      <input v-bind="field('size')" v-model.number="size" class="text-input" required type="number" min="1" step="1" inputmode="numeric" data-testid="tpl-size">
    </label>
    <p class="hint">使用本地存储。同项目、同集群复用已有目录，不会自动扩容。所有容器需能放在同一节点。</p>
    <p v-if="loading" class="hint">正在读取可用镜像和运行规格…</p>
    <DiagnosticBanner v-else-if="catalogError" :diagnostic="catalogError" :retryable="true" @retry="loadCatalog" />
    <fieldset v-for="({ resource, key }, index) in draft.resources" :key="key" class="machine">
      <legend>容器 {{ index + 1 }}</legend>
      <div class="member-line">
        <label :for="`${id}-member-${key}`">
          成员名称
          <input v-bind="field(`member-${key}`)" v-model="resource.name" class="text-input" required spellcheck="false" autocapitalize="none" :data-testid="`tpl-member-${index}`">
        </label>
        <button v-if="draft.resources.length > 1" class="text-button small" type="button" :aria-label="`移除容器 ${index + 1}`" :data-testid="`tpl-remove-${index}`" @click="remove(index)">移除</button>
      </div>
      <label :for="`${id}-profile-${key}`">
        运行规格
        <select v-bind="field(`profile-${key}`)" class="text-input" required :value="profileChoice(resource.spec.profile)" :disabled="loading || !profiles.length" :data-testid="`tpl-profile-${index}`" @change="chooseProfile(resource, $event)">
          <option disabled value="">请选择启用的运行规格</option>
          <option v-if="resource.spec.profile && !matchesCatalog(resource.spec.profile)" disabled value="snapshot:">原规格快照 · {{ resource.spec.profile.name }}</option>
          <option v-for="profile in profiles" :key="profile.name" :value="profile.name">{{ profileSummary(profile) }}</option>
        </select>
      </label>
      <template v-if="resource.spec.profile">
        <p class="hint">
          <span v-if="!matchesCatalog(resource.spec.profile) || resource.spec.profile.gpu" class="summary">{{ profileSummary(resource.spec.profile) }}</span>
          <span v-else class="compact-summary">{{ profileSummary(resource.spec.profile) }}</span>
          出网：{{ resource.spec.profile.egressPolicy }} · 节点：{{ resource.spec.profile.nodeGroup || '自动' }} · {{ resource.spec.profile.sudo ? '允许 sudo' : '无 sudo' }} · {{ DOCKER_MODE_LABEL[resource.spec.profile.dockerMode ?? 'none'] }} · 命令上限 {{ resource.spec.profile.maxTimeoutSeconds }} 秒
        </p>
        <label :for="`${id}-image-${key}`">
          容器镜像
          <select
            v-bind="field(`image-${key}`)"
            :value="resource.spec.profile.imageId"
            class="text-input"
            required
            :disabled="loading || !images.length"
            :data-testid="`tpl-image-${index}`"
            @change="chooseImage(resource, $event)"
          >
            <option disabled value="">请选择可用镜像</option>
            <option v-if="resource.spec.profile.imageId && !imageById.has(resource.spec.profile.imageId)" disabled :value="resource.spec.profile.imageId">原镜像在当前范围不可用，请重新选择</option>
            <option
              v-for="image in images"
              :key="image.imageId"
              :value="image.imageId"
            >
              {{ image.name }} · {{ image.projectId ? '本项目' : '平台' }}{{ image.capabilities?.desktop === true ? ' · 支持桌面' : '' }}
            </option>
          </select>
        </label>
        <div v-if="imageById.get(resource.spec.profile.imageId)?.capabilities?.desktop === true">
          <label
            class="choice desktop"
            :for="`${id}-desktop-${key}`"
          >
            <input
              :id="`${id}-desktop-${key}`"
              v-model="resource.spec.desktop"
              :name="`desktop-${key}`"
              type="checkbox"
              :aria-describedby="`${id}-memory-${key}`"
              :data-testid="`tpl-desktop-${index}`"
            >
            启用图形桌面（另加 1 GiB 内存）
          </label>
          <p
            :id="`${id}-memory-${key}`"
            class="hint"
            role="status"
          >
            基础内存 {{ resource.spec.profile.memory }} · 总内存 {{ resource.spec.desktop ? desktopMemory(resource.spec.profile.memory) ?? '请核对规格' : resource.spec.profile.memory }}。
            创建时按总内存校验节点容量和项目配额，并计费。
          </p>
        </div>
        <div
          v-else-if="resource.spec.desktop && !loading"
          class="hint"
        >
          已保留原模板的桌面设置，但当前镜像未确认支持桌面。请更换镜像或
          <button
            type="button"
            class="text-button small"
            @click="resource.spec.desktop = false"
          >
            关闭桌面
          </button>
        </div>
      </template>
      <fieldset v-if="draft.resources.length > 1" class="dependencies">
        <legend>先创建这些成员（可选）</legend>
        <template v-for="other in draft.resources" :key="other.key">
          <label v-if="other.key !== key" :for="`${id}-dep-${key}-${other.key}`" class="choice">
            <input :id="`${id}-dep-${key}-${other.key}`" v-model="draft.resources[index].requires" :name="`dep-${key}`" type="checkbox" :value="other.key" :data-testid="`tpl-dep-${index}-${other.key}`">
            {{ other.resource.name || '未命名成员' }}
          </label>
        </template>
      </fieldset>
      <label :for="`${id}-delete-${key}`" class="choice">
        <input :id="`${id}-delete-${key}`" v-model="resource.deletePolicy" :name="`delete-${key}`" type="checkbox" true-value="delete" false-value="retain">
        随工作区删除此容器
      </label>
      <p v-if="resource.deletePolicy === 'retain'" class="hint">解除绑定后资源仍会保留，可能继续计费。</p>
    </fieldset>
    <button ref="addButton" type="button" class="outlined-button" data-testid="tpl-add" @click="add">添加容器</button>
    <p class="hint">发布会保存每台容器的规格快照，不沿用 Sandbox 会话的回收时间。实际用量按创建时的项目配额与费率计算。</p>
  </div>
</template>
<script setup lang="ts">
import { computed, nextTick, onScopeDispose, ref, shallowRef, useId, watch } from 'vue'
import { listImages, listSandboxProfiles, type ContainerProfile, type Image, type SandboxProfile } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { parseQuantity } from '@/utils/quantity'
import { DOCKER_MODE_LABEL } from '@/utils/sandboxProfile'
import { containerProfile, DESKTOP_MEMORY_ERROR, desktopMemory, imageMismatch, newMember, profileSummary, type TemplateDraft, type TemplateMember } from '@/utils/workspace'

const draft = defineModel<TemplateDraft>({ required: true })
const props = defineProps<{ projectId: string | null; family: boolean; errorId: string; invalid: string }>()
const id = useId()
const addButton = ref<HTMLButtonElement>()
const profiles = shallowRef<SandboxProfile[]>([])
const profileByName = computed(() => new Map(profiles.value.map((profile) => [profile.name, profile])))
const images = shallowRef<Image[]>([])
const imageById = computed(() => new Map(images.value.map((image) => [image.imageId, image])))
const loading = ref(false)
const catalogError = ref<DiagnosticViewModel | null>(null)
const size = computed({
  get: () => draft.value.sharedDirectory?.sizeGiB ?? 5,
  set: (sizeGiB: number) => { draft.value.sharedDirectory = { ...draft.value.sharedDirectory, sizeGiB, backing: 'local' } },
})
function field(name: string) {
  const invalid = props.invalid === name
  return { id: `${id}-${name}`, name, 'aria-invalid': invalid, 'aria-describedby': invalid ? props.errorId : undefined }
}
function matchesCatalog(profile: ContainerProfile) {
  const current = profileByName.value.get(profile.name)
  return current && current.cpu === profile.cpu && current.memory === profile.memory && current.diskGiB === profile.diskGiB
    && current.egressPolicy === profile.egressPolicy && current.maxTimeoutSeconds === profile.maxTimeoutSeconds
    && !!current.sudo === !!profile.sudo && (current.dockerMode ?? 'none') === (profile.dockerMode ?? 'none')
    && current.gpu?.mode === profile.gpu?.mode && current.gpu?.count === profile.gpu?.count && (current.nodeGroup ?? null) === (profile.nodeGroup ?? null)
}
function profileChoice(profile?: ContainerProfile) {
  return !profile ? '' : matchesCatalog(profile) ? profile.name : 'snapshot:'
}
function chooseProfile(resource: TemplateMember['resource'], event: Event) {
  const selected = profileByName.value.get((event.target as HTMLSelectElement).value)
  if (selected) resource.spec.profile = containerProfile(selected, resource.spec.profile?.imageId || selected.imageId)
}
function chooseImage(resource: TemplateMember['resource'], event: Event) {
  const imageId = (event.target as HTMLSelectElement).value
  if (!resource.spec.profile) return
  resource.spec.profile.imageId = imageId
  if (resource.spec.desktop && imageById.value.get(imageId)?.capabilities?.desktop !== true) resource.spec.desktop = false
}
let generation = 0
async function loadCatalog() {
  const current = ++generation
  const projectId = props.projectId
  loading.value = true
  catalogError.value = null
  profiles.value = []
  images.value = []
  try {
    const [result, page] = await Promise.all([
      listImages({ query: { kind: 'container', ...(projectId ? { projectId } : {}) } }),
      collectCursorPages((cursor) => listSandboxProfiles({ query: { limit: 200, ...(cursor ? { cursor } : {}) } })),
    ])
    if (current !== generation) return
    if (result.error) throw result.error
    images.value = result.data.items.filter((item) => item.kind === 'container' && item.status === 'ready' && (!item.projectId || item.projectId === projectId))
    profiles.value = page.items.filter((item) => item.enabled && item.dockerMode !== 'privileged')
    if (!images.value.length || !profiles.value.length) {
      catalogError.value = makeDiagnostic('TEMPLATE_CATALOG_EMPTY', !images.value.length
        ? '没有可用容器镜像。请在「项目镜像」确认镜像已就绪；平台模板只能使用平台镜像。'
        : '没有启用的运行规格，请联系平台管理员在「运行规格」中启用，再重试。')
    }
    // Never choose a GPU or elevated privileges on the user's behalf.
    const preferred = profiles.value.filter((item) => !item.gpu && !item.sudo && (!item.dockerMode || item.dockerMode === 'none') && imageById.value.has(item.imageId))
      .sort((a, b) => (parseQuantity(a.cpu) ?? Infinity) - (parseQuantity(b.cpu) ?? Infinity) || (parseQuantity(a.memory) ?? Infinity) - (parseQuantity(b.memory) ?? Infinity))[0]
    if (preferred) {
      for (const { resource } of draft.value.resources) resource.spec.profile ??= containerProfile(preferred)
    }
  } catch (error) {
    if (current === generation) catalogError.value = diagnosticFromError(error, 'TEMPLATE_CATALOG_FAILED', '读取运行规格或镜像失败，请重试。')
  } finally {
    if (current === generation) loading.value = false
  }
}
watch(() => props.projectId, loadCatalog, { immediate: true })
onScopeDispose(() => { generation++ })
let nextKey = Math.max(...draft.value.resources.map((member) => member.key)) + 1
async function add() {
  const rows = draft.value.resources
  const key = nextKey++
  let number = rows.length + 1
  while (rows.some(({ resource }) => resource.name === `dev-${number}`)) number++
  const profile = rows[rows.length - 1].resource.spec.profile
  rows.push(newMember(key, `dev-${number}`, profile && { ...profile }))
  await nextTick()
  document.getElementById(`${id}-member-${key}`)?.focus()
}
function remove(index: number) {
  const [removed] = draft.value.resources.splice(index, 1)
  for (const row of draft.value.resources) {
    const position = row.requires.indexOf(removed.key)
    if (position >= 0) row.requires.splice(position, 1)
  }
  addButton.value?.focus()
}
function validate() {
  if (!draft.value.name.trim()) return { field: 'name', message: '请输入模板名称。' }
  if (!draft.value.version.trim()) return { field: 'version', message: '请输入版本，例如 v1。' }
  if (!Number.isInteger(size.value) || size.value <= 0 || size.value > 4294967295) return { field: 'size', message: '共享目录容量须为正整数 GiB。' }
  if (loading.value || catalogError.value) return { field: '', message: '请等镜像和规格加载成功后再发布；如读取失败请重试。' }
  const names = new Set<string>()
  let nodeGroup: string | undefined
  for (const [index, { key, resource }] of draft.value.resources.entries()) {
    const member = `容器 ${index + 1}`
    if (!resource.name.trim() || resource.name !== resource.name.trim() || ['project-work', '$cluster'].includes(resource.name)) {
      return { field: `member-${key}`, message: `${member}：请填写不含首尾空格的成员名称，不能用保留名 project-work 或 $cluster。` }
    }
    if (names.has(resource.name)) return { field: `member-${key}`, message: `${member}：成员名称「${resource.name}」重复，请改名。` }
    names.add(resource.name)
    const profile = resource.spec.profile
    if (!profile || !matchesCatalog(profile)) return { field: `profile-${key}`, message: `${member}：请选择当前启用的运行规格。如需沿用旧快照，请核对高级 JSON。` }
    if (profile.nodeGroup && nodeGroup && profile.nodeGroup !== nodeGroup) return { field: `profile-${key}`, message: `${member}：本地共享目录要求节点分组一致，请换用自动调度或「${nodeGroup}」分组的规格。` }
    nodeGroup ??= profile.nodeGroup ?? undefined
    const image = imageById.value.get(profile.imageId)
    const mismatch = imageMismatch(profile, image)
    if (mismatch) return { field: `image-${key}`, message: `${member}：${mismatch}` }
    if (resource.spec.desktop) {
      if (image?.capabilities?.desktop !== true) return { field: `image-${key}`, message: `${member}：请换用确认支持桌面的镜像，或关闭桌面。` }
      if (!desktopMemory(profile.memory)) return { field: `profile-${key}`, message: `${member}：${DESKTOP_MEMORY_ERROR}` }
    }
  }
  return null
}
defineExpose({ validate })
</script>
<style scoped>
.machine-form, .fields, label, .machine { display: grid; gap: var(--space-3); min-inline-size: 0; }
.fields { grid-template-columns: repeat(auto-fit, minmax(min(12rem, 100%), 1fr)); }
label, legend { gap: var(--space-1); font: var(--md-sys-label-large); }
.machine { padding: var(--space-3); border: 1px solid var(--md-sys-color-outline-variant); border-radius: var(--md-sys-shape-medium); background: var(--md-sys-color-surface); }
.machine > legend { padding-inline: var(--space-2); color: var(--md-sys-color-primary); }
.summary { display: block; }
.compact-summary { display: none; }
@media (max-width: 35rem) { .compact-summary { display: block; } }
.hint, .dependencies legend { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); overflow-wrap: anywhere; }
.member-line, .choice, .dependencies { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.member-line { align-items: end; }
.member-line label { flex: 1; }
.dependencies { border: none; min-inline-size: 0; }
.choice { min-block-size: 2rem; overflow-wrap: anywhere; cursor: pointer; }
.choice input { accent-color: var(--md-sys-color-primary); }
.choice.desktop { min-block-size: 3rem; }
.text-input { min-inline-size: 0; }
.text-input[aria-invalid=true] { border-color: var(--md-sys-color-error); }
@media (pointer: coarse) { .choice, button, .text-input { min-block-size: 3rem; font-size: 1rem; } }
</style>

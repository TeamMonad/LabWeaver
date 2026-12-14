<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>站点设置</h1>
      <p>站点名称和 Logo 显示在顶栏，联系方式显示在每页底部；教职工类型决定统一认证用户首次登录时是否自动获得教师角色。</p>
    </header>
    <AsyncStateView :state="settings" empty-text="没有站点设置。" @retry="load">
      <template #success="{ data }">
        <section class="md-card lw-card" aria-labelledby="site-form-title">
          <h2 id="site-form-title">站点</h2>
          <form class="lw-form" @submit.prevent="save">
            <label class="lw-field">
              <span class="lw-field-label">站点名称</span>
              <input v-model.trim="form.siteName" class="text-input" maxlength="120" data-testid="site-name" />
            </label>
            <label class="lw-field">
              <span class="lw-field-label">页脚联系方式</span>
              <textarea v-model="form.footerContact" class="text-input" rows="3" maxlength="2000" data-testid="site-contact" />
            </label>
            <div class="lw-field">
              <span class="lw-field-label">Logo（PNG 或 SVG，不超过 256 KiB；SVG 中的脚本和外部引用会被去除）</span>
              <div class="site-logo">
                <img v-if="previewUrl" :src="previewUrl" alt="当前 Logo" class="site-logo__preview" />
                <span v-else class="lw-hint">未设置 Logo</span>
                <input type="file" accept="image/png,image/svg+xml" aria-label="选择 Logo 文件" data-testid="site-logo" @change="pickLogo" />
                <label v-if="data.logoUrl && !logo" class="site-check">
                  <input v-model="form.removeLogo" type="checkbox" />
                  <span>移除 Logo</span>
                </label>
              </div>
            </div>
            <label class="lw-field">
              <span class="lw-field-label">自动授予教师角色的教职工类型（staffType，逗号分隔）</span>
              <input v-model="form.teacherClaimValues" class="text-input" placeholder="例如 teacher, staff" data-testid="site-teacher-values" />
            </label>
            <div class="lw-field">
              <label class="lw-field-label" for="course-idle">课程作业环境空闲停止时间（秒）</label>
              <p id="course-idle-hint" class="lw-hint">填 0 关闭，或填 600–604800 的整数。仅适用于正式作业的容器和虚拟机。空闲停止不会删除环境，可从工作区详情重新启动。</p>
              <input id="course-idle" ref="idleInput" v-model.trim="form.courseIdleSeconds" class="text-input" name="courseIdleSeconds" inputmode="numeric" required :disabled="saving" :aria-invalid="idleError ? 'true' : undefined" :aria-describedby="idleError ? 'course-idle-hint course-idle-error' : 'course-idle-hint'" data-testid="site-course-idle" @input="idleError = ''; outcome = null" />
              <p v-if="idleError" id="course-idle-error" class="lw-form-error" role="alert">{{ idleError }}</p>
            </div>
            <p v-if="formError" class="lw-form-error" role="alert">{{ formError }}</p>
            <div class="lw-actions">
              <button type="submit" class="filled-button" :disabled="saving" data-testid="site-save">保存</button>
            </div>
            <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" />
          </form>
        </section>
      </template>
    </AsyncStateView>
  </div>
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { getSiteSettings, updateSiteSettings } from '@labweaver/client-sdk'
import type { LogoContentType, LogoUpload, SiteSettings } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useSite } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { idempotencyKey } from '@/utils/format'
const LOGO_MAX_BYTES = 256 * 1024
const LOGO_TYPES: readonly LogoContentType[] = ['image/png', 'image/svg+xml']
const site = useSite()
const settings = ref<AsyncState<SiteSettings>>({ kind: 'idle' })
const form = reactive({ siteName: '', footerContact: '', teacherClaimValues: '', courseIdleSeconds: '', removeLogo: false })
const idleError = ref('')
const idleInput = ref<HTMLInputElement>()
const logo = ref<{ upload: LogoUpload; objectUrl: string } | null>(null)
const formError = ref('')
const saving = ref(false)
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)
const previewUrl = computed(() => {
  if (logo.value) return logo.value.objectUrl
  if (form.removeLogo || settings.value.kind !== 'success') return null
  return settings.value.data.logoUrl ?? null
})
function apply(data: SiteSettings) {
  settings.value = { kind: 'success', data }
  form.siteName = data.siteName
  form.footerContact = data.footerContact
  form.teacherClaimValues = data.teacherClaimValues.join(', ')
  form.courseIdleSeconds = String(data.courseIdleSeconds)
  idleError.value = ''
  form.removeLogo = false
  clearLogo()
}
function clearLogo() {
  if (logo.value) URL.revokeObjectURL(logo.value.objectUrl)
  logo.value = null
}
async function load() {
  settings.value = { kind: 'loading' }
  const result = await getSiteSettings()
  if (result.error) {
    settings.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SITE_SETTINGS_LOAD_FAILED', '读取站点设置失败。') }
    return
  }
  apply(result.data)
}
async function pickLogo(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  formError.value = ''
  if (!file) return
  const contentType = LOGO_TYPES.find((type) => type === file.type)
  if (!contentType) {
    formError.value = 'Logo 只能是 PNG 或 SVG 文件。'
    return
  }
  if (file.size > LOGO_MAX_BYTES) {
    formError.value = 'Logo 不能超过 256 KiB。'
    return
  }
  const bytes = new Uint8Array(await file.arrayBuffer())
  let binary = ''
  for (const byte of bytes) binary += String.fromCharCode(byte)
  clearLogo()
  logo.value = { upload: { contentType, dataBase64: btoa(binary) }, objectUrl: URL.createObjectURL(file) }
  form.removeLogo = false
}
async function save() {
  if (saving.value || settings.value.kind !== 'success') return
  formError.value = ''
  idleError.value = ''
  outcome.value = null
  if (!form.siteName) {
    formError.value = '请填写站点名称。'
    return
  }
  const courseIdleSeconds = Number(form.courseIdleSeconds)
  if (!/^\d+$/.test(form.courseIdleSeconds) || (courseIdleSeconds !== 0 && (courseIdleSeconds < 600 || courseIdleSeconds > 604800))) {
    idleError.value = '空闲停止时间须为 0 或 600 至 604800 之间的整数秒。'
    idleInput.value?.focus()
    return
  }
  saving.value = true
  try {
    const result = await updateSiteSettings({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        siteName: form.siteName,
        footerContact: form.footerContact.trim(),
        teacherClaimValues: form.teacherClaimValues.split(/[,，\s]+/).map((value) => value.trim()).filter(Boolean),
        ...(courseIdleSeconds !== settings.value.data.courseIdleSeconds ? { courseIdleSeconds } : {}),
        ...(logo.value ? { logo: logo.value.upload } : {}),
        ...(form.removeLogo ? { removeLogo: true } : {}),
      },
    })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'SITE_SETTINGS_SAVE_FAILED', '保存站点设置失败。').diagnostic }
      return
    }
    apply(result.data)
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('SITE_SETTINGS_SAVED', '站点设置已保存。') }
    void site.load(true)
  } finally {
    saving.value = false
  }
}
onMounted(load)
onBeforeUnmount(clearLogo)
</script>
<style scoped>
.site-logo {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
}
.site-logo__preview {
  width: 64px;
  height: 64px;
  object-fit: contain;
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-small);
}
.site-check { display: flex; align-items: center; gap: var(--space-2); }
</style>

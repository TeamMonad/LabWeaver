<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>站点设置</h1>
      <p>站点名称和 Logo 显示在顶栏，联系方式显示在每页底部；教职工类型决定统一认证用户首次登录时是否自动获得教师角色。</p>
    </header>
    <AsyncStateView
      :state="settings"
      empty-text="没有站点设置。"
      @retry="load"
    >
      <template #success="{ data }">
        <section
          class="md-card lw-card"
          aria-labelledby="site-form-title"
        >
          <h2 id="site-form-title">
            站点
          </h2>
          <p class="lw-hint">
            已加载版本 {{ data.revision }}。保存会同时提交站点信息、教师授权规则和本次修改的空闲停止时间。
          </p>
          <form
            class="lw-form"
            method="post"
            aria-labelledby="site-form-title"
            novalidate
            @input="notice = ''"
            @submit.prevent="save"
          >
            <label class="lw-field">
              <span class="lw-field-label">站点名称（必填）</span>
              <input
                ref="nameInput"
                v-model.trim="form.siteName"
                name="siteName"
                class="text-input"
                maxlength="120"
                required
                :disabled="busy"
                data-testid="site-name"
              >
            </label>
            <label class="lw-field">
              <span class="lw-field-label">页脚联系方式</span>
              <textarea
                v-model="form.footerContact"
                name="footerContact"
                class="text-input"
                rows="3"
                maxlength="2000"
                :disabled="busy"
                data-testid="site-contact"
              />
            </label>
            <div class="lw-field">
              <span class="lw-field-label">Logo（PNG 或 SVG，不超过 256 KiB；SVG 中的脚本和外部引用会被去除）</span>
              <div class="site-logo">
                <img
                  v-if="previewUrl"
                  :src="previewUrl"
                  alt="当前 Logo"
                  class="site-logo__preview"
                >
                <span
                  v-else
                  class="lw-hint"
                >未设置 Logo</span>
                <input
                  type="file"
                  name="logo"
                  accept="image/png,image/svg+xml"
                  aria-label="选择 Logo 文件"
                  :disabled="busy"
                  data-testid="site-logo"
                  @change="pickLogo"
                >
                <label
                  v-if="data.logoUrl && !logo"
                  class="site-check"
                >
                  <input
                    v-model="form.removeLogo"
                    name="removeLogo"
                    type="checkbox"
                    :disabled="busy"
                  >
                  <span>移除 Logo</span>
                </label>
              </div>
            </div>
            <label class="lw-field">
              <span class="lw-field-label">自动授予教师角色的教职工类型（staffType，逗号分隔）</span>
              <input
                v-model="form.teacherClaimValues"
                name="teacherClaimValues"
                class="text-input"
                placeholder="例如 teacher, staff"
                :disabled="busy"
                data-testid="site-teacher-values"
              >
            </label>
            <div class="lw-field">
              <label
                class="lw-field-label"
                for="course-idle"
              >课程作业环境空闲停止时间（秒，必填）</label>
              <p
                id="course-idle-hint"
                class="lw-hint"
              >
                填 0 关闭，或填 600–604800 的整数（含 600 秒，即 10 分钟）。已加载的设置：{{ data.courseIdleSeconds === 0 ? '关闭' : `${data.courseIdleSeconds} 秒` }}。
              </p>
              <p
                id="course-idle-impact"
                class="lw-hint"
              >
                <strong>全站生效</strong>，影响所有课程中学生正式个人和小组作业的容器与虚拟机，不影响普通工作区、预览和评测任务。
                启用或缩短时间后，已空闲的环境可能在下次检查时整组停止，中断进程。停止不会删除环境；填 0 不会自动恢复已停止的环境。
              </p>
              <input
                id="course-idle"
                ref="idleInput"
                v-model.trim="form.courseIdleSeconds"
                class="text-input"
                name="courseIdleSeconds"
                inputmode="numeric"
                required
                :disabled="busy"
                :aria-invalid="!!idleError"
                :aria-describedby="idleError ? 'course-idle-hint course-idle-impact course-idle-error' : 'course-idle-hint course-idle-impact'"
                data-testid="site-course-idle"
                @input="idleError = ''"
              >
              <p
                v-if="idleError"
                id="course-idle-error"
                class="lw-form-error"
              >
                {{ idleError }}
              </p>
            </div>
            <p
              v-if="formError"
              class="lw-form-error"
              role="alert"
            >
              {{ formError }}
            </p>
            <DiagnosticBanner
              v-if="failure"
              :diagnostic="failure"
              :retryable="false"
            />
            <DiagnosticBanner
              v-if="reloadFailure"
              :diagnostic="reloadFailure"
              :retryable="false"
            />
            <div class="lw-actions">
              <button
                type="submit"
                class="filled-button"
                :disabled="busy || conflict"
                data-testid="site-save"
              >
                {{ saving ? '保存中…' : '保存' }}
              </button>
              <button
                v-if="conflict"
                type="button"
                class="outlined-button"
                :disabled="busy"
                data-testid="site-discard-reload"
                @click="load"
              >
                {{ reloading ? '正在读取最新设置…' : '放弃本地修改并重新加载' }}
              </button>
              <span role="status">{{ notice }}</span>
            </div>
          </form>
        </section>
      </template>
    </AsyncStateView>
  </div>
</template>
<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { getSiteSettings, updateSiteSettings } from '@labweaver/client-sdk'
import type { LogoContentType, LogoUpload, SiteSettings } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useSite } from '@/composables/useAccount'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { idempotencyKey, ifMatch } from '@/utils/format'
const LOGO_MAX_BYTES = 256 * 1024
const LOGO_TYPES: readonly LogoContentType[] = ['image/png', 'image/svg+xml']
const site = useSite()
const settings = ref<AsyncState<SiteSettings>>({ kind: 'idle' })
const form = reactive({ siteName: '', footerContact: '', teacherClaimValues: '', courseIdleSeconds: '', removeLogo: false })
const idleError = ref('')
const idleInput = ref<HTMLInputElement>()
const nameInput = ref<HTMLInputElement>()
const logo = ref<{ upload: LogoUpload; objectUrl: string } | null>(null)
const formError = ref('')
const saving = ref(false)
const reloading = ref(false)
const readingLogo = ref(false)
const busy = computed(() => saving.value || reloading.value || readingLogo.value)
const notice = ref('')
const failure = ref<DiagnosticViewModel | null>(null)
const reloadFailure = ref<DiagnosticViewModel | null>(null)
const conflict = computed(() => failure.value?.status === 409 || failure.value?.status === 412)
let pendingSave: { key: string; body: string } | null = null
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
  pendingSave = null
  failure.value = null
  reloadFailure.value = null
  formError.value = ''
  idleError.value = ''
  form.removeLogo = false
  clearLogo()
}
function clearLogo() {
  if (logo.value) URL.revokeObjectURL(logo.value.objectUrl)
  logo.value = null
}
async function load() {
  if (busy.value) return
  const replacingDraft = settings.value.kind === 'success'
  if (!replacingDraft) settings.value = { kind: 'loading' }
  reloading.value = true
  reloadFailure.value = null
  try {
    const result = await getSiteSettings()
    if (result.error) throw result.error
    if (!Number.isSafeInteger(result.data.revision) || result.data.revision < 1) {
      throw { diagnosticCode: 'SITE_SETTINGS_LOAD_FAILED', detail: '未取得有效的站点设置版本，无法安全保存。请重新加载。', retryable: true }
    }
    apply(result.data)
    if (replacingDraft) notice.value = `已加载版本 ${result.data.revision}，请核对最新设置后重新编辑并保存。`
  } catch (error) {
    const diagnostic = diagnosticFromError(error, 'SITE_SETTINGS_LOAD_FAILED', '读取站点设置失败。')
    if (replacingDraft) reloadFailure.value = { ...diagnostic, message: `重新加载失败，本地修改仍保留。${diagnostic.message}` }
    else settings.value = { kind: 'error', diagnostic }
  } finally {
    reloading.value = false
  }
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
  readingLogo.value = true
  try {
    const bytes = new Uint8Array(await file.arrayBuffer())
    let binary = ''
    for (const byte of bytes) binary += String.fromCharCode(byte)
    clearLogo()
    logo.value = { upload: { contentType, dataBase64: btoa(binary) }, objectUrl: URL.createObjectURL(file) }
    form.removeLogo = false
  } finally {
    readingLogo.value = false
  }
}
async function save() {
  if (busy.value || conflict.value || settings.value.kind !== 'success') return
  const displayed = settings.value.data
  formError.value = ''
  idleError.value = ''
  notice.value = ''
  failure.value = null
  if (!form.siteName) {
    formError.value = '请填写站点名称。'
    nameInput.value?.focus()
    return
  }
  const courseIdleSeconds = Number(form.courseIdleSeconds)
  if (!/^\d+$/.test(form.courseIdleSeconds) || (courseIdleSeconds !== 0 && (courseIdleSeconds < 600 || courseIdleSeconds > 604800))) {
    idleError.value = '空闲停止时间须为 0 或 600 至 604800 之间的整数秒。'
    await nextTick()
    idleInput.value?.focus()
    return
  }
  const body = {
    siteName: form.siteName,
    footerContact: form.footerContact.trim(),
    teacherClaimValues: form.teacherClaimValues === displayed.teacherClaimValues.join(', ')
      ? displayed.teacherClaimValues
      : form.teacherClaimValues.split(/[,，]/).map((value) => value.trim()).filter(Boolean),
    ...(courseIdleSeconds !== displayed.courseIdleSeconds ? { courseIdleSeconds } : {}),
    ...(logo.value ? { logo: logo.value.upload } : {}),
    ...(form.removeLogo ? { removeLogo: true } : {}),
  }
  const fingerprint = JSON.stringify(body)
  const key = pendingSave?.body === fingerprint ? pendingSave.key : idempotencyKey()
  pendingSave = { key, body: fingerprint }
  saving.value = true
  try {
    const result = await updateSiteSettings({
      headers: { 'Idempotency-Key': key, 'If-Match': ifMatch(displayed.revision) },
      body,
    })
    if (result.error) throw result.error
    apply(result.data)
    notice.value = `站点设置已保存，版本 ${result.data.revision}。`
    void site.load(true)
  } catch (error) {
    const { diagnostic } = adminFailure(error, 'SITE_SETTINGS_SAVE_FAILED', '未能确认保存结果。')
    if (diagnostic.status && diagnostic.status < 500) pendingSave = null
    if (diagnostic.status === 409 || diagnostic.status === 412) {
      diagnostic.message = `版本冲突：站点设置已变化，本次未覆盖新设置。${diagnostic.message}`
      diagnostic.nextStep = '本地输入已保留。请先记下需要保留的修改，再放弃本地修改并重新加载，核对最新的教师授权规则和空闲停止时间后重新编辑、保存。'
    }
    failure.value = diagnostic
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

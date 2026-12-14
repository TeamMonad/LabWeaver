<template>
  <div
    class="app-shell"
    :class="{ 'is-rail': drawerRail }"
    :data-theme="themeStore.effectiveTheme"
  >
    <TopAppBar
      :drawer-open="drawerOpen"
      @toggle-drawer="handleToggleDrawer"
    />
    <NavigationDrawer
      :open="drawerOpen"
      :rail="drawerRail"
      @close="drawerOpen = false"
      @toggle-rail="drawerRail = !drawerRail"
    />
    <main ref="appMain" class="app-main">
      <AnnouncementBanner v-if="auth.isAuthenticated.value && !accountDisabled" :key="`announcements:${sessionEpoch}`" />
      <!-- A disabled account keeps its page mounted: an open terminal or VNC panel
           has to stay on screen with its own refusal and manual link, so every
           context gate below yields to the routed view while the refusal is held. -->
      <div
        v-if="!refusalShown && context.state.value.kind === 'loading'"
        class="project-context-loading"
        role="status"
      >
        <span class="spinner" aria-hidden="true" />
        <span>正在确认项目…</span>
      </div>
      <section
        v-else-if="!refusalShown && context.state.value.kind === 'signed-out' && auth.identityUnknown.value"
        class="project-context-error"
        aria-labelledby="project-context-identity-unknown-title"
        data-testid="project-context-identity-unknown"
      >
        <h1 id="project-context-identity-unknown-title">无法确认当前登录账号</h1>
        <p>平台暂时读不到当前的登录账号。为避免显示或操作其他账号的数据，本页暂不打开，写操作也不会发出。平台不会自动重试；未确认的提交会保留，确认账号后可以手动重新提交。</p>
        <div class="project-context-actions">
          <button type="button" class="filled-button" data-testid="identity-recheck" @click="recheckIdentity">
            <SvgIcon name="refresh" size="sm" aria-hidden="true" />
            <span>重新确认账号</span>
          </button>
          <button type="button" class="outlined-button" data-testid="identity-end-session" @click="endBrowserSession">
            <SvgIcon name="logout" size="sm" aria-hidden="true" />
            <span>结束此浏览器的登录会话</span>
          </button>
        </div>
        <p class="project-context-note">“结束此浏览器的登录会话”只退出本页所属的账号；如果此浏览器已登录为其他账号，不会执行退出。也可以刷新页面重新确认账号。</p>
        <p v-if="recoveryMessage" class="project-context-feedback" role="alert" data-testid="identity-recovery-message">{{ recoveryMessage }}</p>
      </section>
      <section
        v-else-if="!refusalShown && context.state.value.kind === 'signed-out'"
        class="project-context-error"
        aria-labelledby="project-context-signed-out-title"
        data-testid="project-context-signed-out"
      >
        <h1 id="project-context-signed-out-title">需要重新登录</h1>
        <p>登录已失效。为避免显示或操作其他账号的数据，本页暂不打开。</p>
        <div>
          <button type="button" class="filled-button" @click="relogin">
            <SvgIcon name="login" size="sm" aria-hidden="true" />
            <span>重新登录</span>
          </button>
        </div>
      </section>
      <section
        v-else-if="!refusalShown && context.state.value.kind === 'list-error'"
        class="project-context-error"
        aria-labelledby="project-context-error-title"
        data-testid="project-context-list-error"
      >
        <h1 id="project-context-error-title">暂时无法确认当前项目</h1>
        <p>项目列表没有加载成功，为避免显示或操作错误项目的数据，本页暂不打开。</p>
        <DiagnosticBanner
          :diagnostic="{ ...context.state.value.diagnostic, retryable: true }"
          @retry="context.reloadProjects()"
        />
      </section>
      <ProjectContextRecovery
        v-else-if="!refusalShown && context.state.value.kind === 'unavailable'"
        :key="context.state.value.projectId"
        :state="context.state.value"
      />
      <RouterView v-else v-slot="{ Component }">
        <!-- Re-create the page when the project or the signed-in session changes
             so no view keeps the previous project's results or the previous
             actor's forms while new requests are in flight. -->
        <component :is="Component" :key="viewKey" />
      </RouterView>
      <section
        v-if="refusalShown"
        class="project-context-error"
        aria-labelledby="account-disabled-title"
        data-testid="account-disabled"
      >
        <h1 id="account-disabled-title">账号已停用</h1>
        <p>该账号已不能使用平台；已打开的终端与控制台会显示各自的停用提示。</p>
        <DiagnosticBanner :diagnostic="accountDisabled" />
        <p class="project-context-note">平台管理员重新启用账号后，可以点击“重新登录”。停用前创建的个人访问令牌不会恢复，需要重新创建。</p>
        <div class="project-context-actions">
          <button type="button" class="outlined-button" data-testid="account-disabled-login" @click="relogin">
            <SvgIcon name="login" size="sm" aria-hidden="true" />
            <span>重新登录</span>
          </button>
        </div>
      </section>
      <AppFooter :signed-in="auth.isAuthenticated.value" />
    </main>
    <!-- Consent has an actor lifetime, not a page lifetime. Do not remount the
         routed form just because a policy changed. -->
    <ConsentDialog v-if="auth.isAuthenticated.value && !accountDisabled" :key="sessionEpoch" />
  </div>
</template>
<script setup lang="ts">
import { computed, ref, onMounted, onScopeDispose, nextTick, watch } from 'vue'
import { useRoute } from 'vue-router'
import TopAppBar from './TopAppBar.vue'
import NavigationDrawer from './NavigationDrawer.vue'
import ProjectContextRecovery from './ProjectContextRecovery.vue'
import AnnouncementBanner from './AnnouncementBanner.vue'
import AppFooter from './AppFooter.vue'
import ConsentDialog from './ConsentDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { useAuth } from '@/composables/useAuth'
import { useProjectContextSync } from '@/composables/useProjectContext'
import { sessionEpoch } from '@/api/session'
import { accountDisabled, clearAccountDisabled } from '@/api/accountDisabled'
import { useThemeStore } from '@/stores/theme'
const themeStore = useThemeStore()
const route = useRoute()
const protectedRoute = computed(() => Boolean(route.meta.requiresAuth || route.meta.requiresPlatformAdmin))
const refusalShown = computed(() => Boolean(accountDisabled.value) && protectedRoute.value)
const appMain = ref<HTMLElement | null>(null)
const drawerOpen = ref(false)
const drawerRail = ref(false)
const context = useProjectContextSync()
const auth = useAuth()
// Signing in again is an explicit user decision: only this clears the disabled
// refusal, so a redirect can never drop it on the way to the identity provider.
async function relogin() {
  clearAccountDisabled()
  await auth.login()
}
const viewKey = computed(() => {
  const state = context.state.value
  return `${sessionEpoch.value}:${state.kind === 'ready' ? `project:${state.project.id}` : 'global'}`
})
const recoveryMessage = ref('')
async function recheckIdentity() {
  recoveryMessage.value = ''
  await auth.loadUser()
  if (auth.identityUnknown.value) recoveryMessage.value = '仍然无法确认当前登录账号。请稍后再点“重新确认账号”，或刷新页面。'
}
async function endBrowserSession() {
  recoveryMessage.value = ''
  await auth.endBrowserSession()
  if (auth.error.value) recoveryMessage.value = auth.error.value.message
}
function handleToggleDrawer() {
  if (typeof window !== 'undefined' && window.innerWidth >= 840) {
    drawerRail.value = !drawerRail.value
  } else {
    drawerOpen.value = !drawerOpen.value
  }
}
watch(
  () => route.fullPath,
  async () => {
    if (window.innerWidth > 760) return
    await nextTick()
    if (appMain.value) {
      appMain.value.scrollTop = 0
      appMain.value.scrollLeft = 0
    }
    if (document.scrollingElement) {
      document.scrollingElement.scrollTop = 0
      document.scrollingElement.scrollLeft = 0
    }
  },
)
let stopThemeListener: (() => void) | undefined
onMounted(() => {
  stopThemeListener = themeStore.listenToSystemTheme()
})
onScopeDispose(() => {
  stopThemeListener?.()
  stopThemeListener = undefined
})
</script>
<style scoped>
.app-shell {
  display: grid;
  grid-template-rows: auto var(--app-top-bar-height) 1fr;
  grid-template-columns: 1fr;
  height: 100%;
  overflow-anchor: none;
  background: var(--md-sys-color-background);
}
.top-app-bar { grid-row: 2; grid-column: 1 / -1; }
.app-main {
  grid-row: 3;
  grid-column: 1;
  overflow-y: auto;
  padding: var(--space-6) var(--space-4) var(--space-12);
  min-width: 0;
}
.project-context-loading {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: var(--space-3);
  padding: var(--space-12) var(--space-4);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-medium);
}
.project-context-error {
  display: grid;
  gap: var(--space-3);
  max-width: 720px;
  margin: var(--space-6) auto;
}
.project-context-error h1 { margin: 0; color: var(--md-sys-color-on-surface); font: var(--md-sys-headline-small); }
.project-context-error p { margin: 0; color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-medium); }
.project-context-actions { display: flex; flex-wrap: wrap; gap: var(--space-3); }
.project-context-error .project-context-feedback { color: var(--md-sys-color-error); }
.spinner {
  width: 20px;
  height: 20px;
  border: 2px solid var(--md-sys-color-outline-variant);
  border-top-color: var(--md-sys-color-primary);
  border-radius: 50%;
  animation: shell-spin 0.8s linear infinite;
}
@keyframes shell-spin {
  to { transform: rotate(360deg); }
}
@media (min-width: 840px) {
.app-shell { grid-template-columns: var(--nav-drawer-expanded) 1fr; }
.app-shell.is-rail { grid-template-columns: var(--nav-drawer-collapsed) 1fr; }
.app-main { grid-column: 2; padding: var(--space-6) var(--space-8) var(--space-12); }
}
@media (min-width: 1200px) {
.app-main { padding: var(--space-8) var(--space-12) var(--space-16); }
}
</style>

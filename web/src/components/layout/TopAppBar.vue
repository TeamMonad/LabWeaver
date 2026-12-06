<template>
  <header class="top-app-bar">
    <div class="top-app-bar__leading">
      <button
        type="button"
        class="icon-button"
        aria-label="打开导航"
        @click="$emit('toggleDrawer')"
      >
        <SvgIcon name="menu" size="md" aria-label="打开导航" />
      </button>
      <RouterLink to="/" class="brand-link">
        <img v-if="site?.logoUrl" :src="site.logoUrl" alt="" class="brand-logo" />
        <span class="brand-text">
          <span class="brand-name">{{ site?.name || 'LabWeaver' }}</span>
          <span class="brand-subtitle">智织实验云</span>
        </span>
      </RouterLink>
      <GcpProjectSelector class="top-project-selector" />
    </div>

    <div class="top-app-bar__center">
      <GcpSearchBar />
    </div>

    <div class="top-app-bar__trailing">
      <button
        type="button"
        class="icon-button"
        :aria-label="`切换主题，当前：${themeStore.preference}`"
        @click="cycleTheme"
      >
        <SvgIcon :name="themeIcon" size="md" :aria-label="`主题：${themeStore.preference}`" />
      </button>
      <RouterLink to="/help/student" class="icon-button" aria-label="帮助：使用手册" title="使用手册">
        <SvgIcon name="help" size="md" aria-hidden="true" />
      </RouterLink>

      <span
        v-if="auth.error.value"
        class="login-error"
        role="alert"
      >
        认证操作失败：{{ auth.error.value.message }}
      </span>

      <template v-if="auth.isLoading.value">
        <span class="login-status" role="status">加载中…</span>
      </template>

      <template v-else-if="auth.isAuthenticated.value">
        <NotificationBell />
        <RouterLink to="/account/profile" class="user-chip" :title="`个人设置：${userDisplayName}`">
          <SvgIcon name="person" size="sm" aria-hidden="true" />
          <span class="user-name">{{ userDisplayName }}</span>
        </RouterLink>
        <button type="button" class="text-button" aria-label="退出" @click="logout">
          <SvgIcon name="logout" size="sm" aria-hidden="true" />
          <span class="text-button__label">退出</span>
        </button>
      </template>

      <!-- The session may still exist while its identity cannot be read: keep a way to end it. -->
      <template v-else-if="auth.identityUnknown.value">
        <span class="login-status">账号未确认</span>
        <button type="button" class="text-button" aria-label="退出" data-testid="identity-unknown-logout" @click="endBrowserSession">
          <SvgIcon name="logout" size="sm" aria-hidden="true" />
          <span class="text-button__label">退出</span>
        </button>
      </template>

      <template v-else>
        <span class="login-status">未认证</span>
        <button v-if="oidcEnabled" type="button" class="filled-button" aria-label="登录" @click="login">
          <SvgIcon name="login" size="sm" aria-hidden="true" />
          <span class="filled-button__label">登录</span>
        </button>
      </template>
    </div>
  </header>
</template>

<script setup lang="ts">
import { computed, onMounted, watch } from 'vue'
import { RouterLink } from 'vue-router'
import SvgIcon from '@/components/common/SvgIcon.vue'
import GcpProjectSelector from '@/components/layout/GcpProjectSelector.vue'
import GcpSearchBar from '@/components/layout/GcpSearchBar.vue'
import NotificationBell from '@/components/layout/NotificationBell.vue'
import { sessionEpoch } from '@/api/session'
import { useMe, useSite } from '@/composables/useAccount'
import { useAuth } from '@/composables/useAuth'
import { useThemeStore } from '@/stores/theme'
import { OIDC_ENABLED } from '@/config'

defineProps<{
  drawerOpen: boolean
}>()

defineEmits<{
  toggleDrawer: []
}>()

const auth = useAuth()
const { site, load: loadSite } = useSite()
onMounted(() => void loadSite())
const themeStore = useThemeStore()
const oidcEnabled = OIDC_ENABLED

// Browser (BFF) sessions carry no profile claims in the page; `/api/v1/me` names the account.
const { me, load: loadMe } = useMe()
watch(
  () => [auth.isAuthenticated.value, sessionEpoch.value] as const,
  ([authenticated]) => {
    if (authenticated) void loadMe()
  },
  { immediate: true },
)

const userDisplayName = computed(() => (me.value.kind === 'success' && (me.value.data.displayName || me.value.data.username)) || '已登录用户')

const themeIcon = computed(() => {
  switch (themeStore.preference) {
    case 'light':
      return 'light_mode'
    case 'dark':
      return 'dark_mode'
    default:
      return 'brightness_auto'
  }
})

async function login() {
  await auth.login()
}

async function logout() {
  await auth.logout()
}

async function endBrowserSession() {
  await auth.endBrowserSession()
}

function cycleTheme() {
  const order: Array<'system' | 'light' | 'dark'> = ['system', 'light', 'dark']
  const next = order[(order.indexOf(themeStore.preference) + 1) % order.length]
  themeStore.setTheme(next)
}
</script>

<style scoped>
.top-app-bar {
  position: sticky;
  top: 0;
  z-index: 1100;
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: var(--app-top-bar-height);
  padding: 0 var(--space-4) 0 var(--space-1);
  background: var(--md-sys-color-surface);
  border-bottom: 1px solid var(--md-sys-color-outline-variant);
  box-shadow: var(--md-sys-elevation-1);
  gap: var(--space-4);
}

.top-app-bar__leading,
.top-app-bar__trailing {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-shrink: 0;
}

.top-app-bar__leading {
  gap: var(--space-3);
}

.top-project-selector {
  margin-left: var(--space-2);
}

.top-app-bar__center {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: 1;
  max-width: 540px;
  min-width: 0;
}

.context-label {
  font: var(--md-sys-label-large);
  color: var(--md-sys-color-on-surface-variant);
  white-space: nowrap;
}

.context-button {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  height: 36px;
  padding: 0 var(--space-3);
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-surface-container);
  color: var(--md-sys-color-on-surface);
  font: var(--md-sys-label-large);
  cursor: not-allowed;
  opacity: 0.7;
  white-space: nowrap;
}

.context-button__text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 160px;
}

.brand-logo {
  width: 32px;
  height: 32px;
  object-fit: contain;
}

.brand-text {
  display: flex;
  flex-direction: column;
}

.brand-link {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  line-height: 1.2;
  text-decoration: none;
  color: var(--md-sys-color-on-surface);
}

.brand-name {
  font: var(--md-sys-title-medium);
}

.brand-subtitle {
  font: var(--md-sys-body-small);
  color: var(--md-sys-color-on-surface-variant);
}

.login-status,
.user-name {
  font: var(--md-sys-label-large);
  color: var(--md-sys-color-on-surface-variant);
}

.login-error {
  font: var(--md-sys-label-large);
  color: var(--md-sys-color-error);
}

.user-chip {
  display: inline-flex;
  text-decoration: none;
  align-items: center;
  gap: var(--space-2);
  max-width: 120px;
  height: 32px;
  padding: 0 var(--space-3);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-secondary-container);
  color: var(--md-sys-color-on-secondary-container);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

@media (min-width: 840px) {
  .top-app-bar {
    padding: 0 var(--space-6) 0 var(--space-4);
  }

  .top-app-bar__context {
    display: flex;
  }
}

@media (min-width: 1200px) {
  .user-chip {
    max-width: 200px;
  }

  .context-button__text {
    max-width: 240px;
  }
}

@media (max-width: 599px) {
  .top-app-bar {
    gap: var(--space-1);
    padding-right: var(--space-2);
  }

  .top-app-bar__leading,
  .top-app-bar__trailing {
    min-width: 0;
    gap: var(--space-1);
  }

  .top-app-bar__leading {
    flex: 1 1 auto;
  }

  .top-app-bar__trailing {
    flex: 0 1 auto;
  }

  .top-app-bar .top-project-selector,
  .top-app-bar .shell-button {
    display: none;
  }

  .brand-subtitle,
  .text-button__label,
  .filled-button__label {
    display: none;
  }
}

@media (max-width: 480px) {
  .top-app-bar__leading {
    overflow: hidden;
  }

  .brand-link,
  .brand-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .top-app-bar .user-chip,
  .top-app-bar .text-button,
  .top-app-bar .filled-button {
    flex: 0 0 36px;
    width: 36px;
    justify-content: center;
    padding-right: 0;
    padding-left: 0;
  }

  .top-app-bar .user-name,
  .top-app-bar .login-status {
    display: none;
  }
}
</style>

<template>
  <div class="home-view">
    <template v-if="auth.isLoading.value" />

    <section v-else-if="!auth.isAuthenticated.value" class="empty-state" aria-labelledby="login-heading">
      <SvgIcon name="login" size="lg" aria-hidden="true" />
      <h1 id="login-heading">欢迎进入 LabWeaver</h1>
      <p>请使用组织账号登录。</p>
      <button v-if="oidcEnabled" type="button" class="filled-button" @click="auth.login()">
        <SvgIcon name="login" size="sm" aria-hidden="true" />
        <span>登录</span>
      </button>
      <p v-else class="hint">当前部署未配置 OIDC 登录服务。</p>
    </section>

    <template v-else>
      <DiagnosticBanner
        v-if="navigation.runtimeConfig.value.kind === 'unavailable'"
        code="RUNTIME_CONFIG_UNAVAILABLE"
        message="无法读取本部署的功能配置，暂不显示任何功能入口。请刷新页面；仍然失败时请联系平台管理员。"
        :retryable="false"
        severity="warning"
        data-testid="runtime-config-unavailable"
      />

      <section v-else-if="navigation.items.value.length > 0" class="home-entries" aria-labelledby="home-heading">
        <h1 id="home-heading">可用功能</h1>
        <ul class="entry-list">
          <li v-for="item in navigation.items.value" :key="item.id">
            <RouterLink class="entry md-card" :to="navigationTarget(item, projects.selectedProjectId)">
              <SvgIcon :name="item.icon" size="md" aria-hidden="true" />
              <span class="entry-text">
                <strong>{{ item.label }}</strong>
                <span>{{ item.scenarioLabel }} · {{ item.description }}</span>
              </span>
            </RouterLink>
          </li>
        </ul>
      </section>

      <section
        v-else-if="navigation.runtimeConfig.value.kind === 'ready'"
        class="empty-state"
        aria-labelledby="home-empty-heading"
        data-testid="home-no-entries"
      >
        <SvgIcon name="apps" size="lg" aria-hidden="true" />
        <h1 id="home-empty-heading">暂无可用功能</h1>
        <p>本部署当前没有向你的账号开放的功能页面。</p>
      </section>
    </template>
  </div>
</template>

<script setup lang="ts">
import { RouterLink } from 'vue-router'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { useAuth } from '@/composables/useAuth'
import { useNavigation } from '@/composables/useNavigation'
import { useProjects } from '@/composables/useProjects'
import { OIDC_ENABLED } from '@/config'
import { navigationTarget } from '@/utils/navigation'

const auth = useAuth()
const navigation = useNavigation()
const projects = useProjects()
const oidcEnabled = OIDC_ENABLED
</script>

<style scoped>
.home-view {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.home-entries h1 {
  margin-bottom: var(--space-4);
  color: var(--md-sys-color-on-surface);
  font: var(--md-sys-headline-small);
}

.entry-list {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: var(--space-3);
  padding: 0;
  margin: 0;
  list-style: none;
}

.entry {
  display: flex;
  align-items: flex-start;
  gap: var(--space-3);
  padding: var(--space-4);
  color: var(--md-sys-color-on-surface);
  text-decoration: none;
}

.entry-text {
  display: grid;
  gap: var(--space-1);
}

.entry-text span {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--space-3);
  padding: var(--space-12) var(--space-6);
  text-align: center;
}

.empty-state h1 {
  color: var(--md-sys-color-on-surface);
  font: var(--md-sys-headline-small);
}

.empty-state p,
.hint {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-medium);
}
</style>

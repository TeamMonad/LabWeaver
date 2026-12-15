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
        <div v-for="section in sections" :key="section.id" class="entry-group">
          <h2 :id="section.id">{{ section.title }}</h2>
          <ul class="entry-list">
            <li v-for="entry in section.entries" :key="entry.item.id">
              <RouterLink class="entry md-card" :to="navigationTarget(entry.item, projectId)">
                <SvgIcon :name="entry.item.icon" size="md" aria-hidden="true" />
                <span class="entry-text">
                  <strong>{{ entry.label }}</strong>
                  <span>{{ entry.item.scenarioLabel }} · {{ entry.item.description }}</span>
                  <span v-if="entry.hint">{{ entry.hint }}</span>
                </span>
              </RouterLink>
            </li>
          </ul>
        </div>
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
import { computed } from 'vue'
import { RouterLink } from 'vue-router'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { useAuth } from '@/composables/useAuth'
import { useNavigation } from '@/composables/useNavigation'
import { useProjects } from '@/composables/useProjects'
import { OIDC_ENABLED } from '@/config'
import {
  navigationTarget,
  type AuthorizedNavigationItem,
  type NavigationItemId,
} from '@/utils/navigation'
const auth = useAuth()
const navigation = useNavigation()
const projects = useProjects()
const oidcEnabled = OIDC_ENABLED

interface HomeEntry {
  item: AuthorizedNavigationItem
  label: string
  hint: string | null
}
interface QuickEntry {
  id: NavigationItemId
  label?: string
  hint?: string
}
// The first screen is task-first: what a student or researcher came to do, in
// the order they usually do it. Only entries this deployment already authorized
// are shown; every other authorized entry stays in the second group.
const QUICK_ENTRIES: readonly QuickEntry[] = [
  { id: 'experiment-courses', label: '我的课程', hint: '用邀请链接和邀请码加入，或查看任教课程' },
  { id: 'experiment-experiments', label: '实验与作业' },
  { id: 'workspace-list' },
  { id: 'sandbox-sessions' },
]
// Without any project there is nothing to start an environment in, so the
// quick group points at creating or joining one. Courses stay open.
const NO_PROJECT_ENTRIES: readonly QuickEntry[] = [
  QUICK_ENTRIES[0],
  QUICK_ENTRIES[1],
  { id: 'account-projects', hint: '先创建或加入项目，再启动环境' },
]
// Only a project confirmed by a settled list is linked; a loading or failed
// list must not splice a cached id into project-scoped links.
const projectId = computed(() => projects.selectedProject?.id ?? null)
const quickEntries = computed<HomeEntry[]>(() => {
  const authorized = new Map(navigation.items.value.map((item) => [item.id, item]))
  const wanted = projects.settledProjects.kind === 'empty' ? NO_PROJECT_ENTRIES : QUICK_ENTRIES
  return wanted.flatMap((entry) => {
    const item = authorized.get(entry.id)
    return item ? [{ item, label: entry.label ?? item.label, hint: entry.hint ?? null }] : []
  })
})
const otherEntries = computed<HomeEntry[]>(() => {
  const quick = new Set(quickEntries.value.map((entry) => entry.item.id))
  return navigation.items.value
    .filter((item) => !quick.has(item.id))
    .map((item) => ({ item, label: item.label, hint: null }))
})
const sections = computed(() => [
  { id: 'home-quick-heading', title: '快速开始', entries: quickEntries.value },
  { id: 'home-other-heading', title: '其他功能', entries: otherEntries.value },
].filter((section) => section.entries.length > 0))
</script>
<style scoped>
.home-view {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.home-entries h1 { margin-bottom: var(--space-4); color: var(--md-sys-color-on-surface); font: var(--md-sys-headline-small); }
.entry-group + .entry-group { margin-top: var(--space-5); }
.entry-group h2 { margin-bottom: var(--space-3); color: var(--md-sys-color-on-surface); font: var(--md-sys-title-medium); }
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
.entry-text { display: grid; gap: var(--space-1); }
.entry-text span { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--space-3);
  padding: var(--space-12) var(--space-6);
  text-align: center;
}
.empty-state h1 { color: var(--md-sys-color-on-surface); font: var(--md-sys-headline-small); }
.empty-state p, .hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-medium); }
</style>

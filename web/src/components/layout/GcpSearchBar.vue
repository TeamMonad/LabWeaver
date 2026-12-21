<template>
  <div ref="containerRef" class="gcp-search-bar" role="search">
    <div class="search-input-box" :class="{ 'search-input-box--focused': isFocused }">
      <SvgIcon name="search" size="sm" class="search-icon" aria-hidden="true" />
      <input
        ref="inputRef"
        v-model="query"
        type="text"
        class="search-input"
        placeholder="搜索页面或命令（Ctrl+K / /）…"
        aria-label="搜索平台功能或页面"
        @focus="onFocus"
        @keydown.down.prevent="navigateDown"
        @keydown.up.prevent="navigateUp"
        @keydown.enter.prevent="selectCurrent"
        @keydown.esc="closeDropdown"
      />
      <span v-if="!isFocused && !query" class="search-shortcut" aria-hidden="true">{{ shortcutHint }}</span>
      <button
        v-if="query"
        type="button"
        class="clear-btn"
        aria-label="清空搜索"
        @click="clearQuery"
      >
        <SvgIcon name="close" size="sm" aria-hidden="true" />
      </button>
    </div>
    <!-- Quick Navigation Dropdown -->
    <div
      v-if="isFocused && (filteredItems.length > 0 || query.trim())"
      class="search-dropdown"
      role="listbox"
    >
      <div v-if="filteredItems.length > 0" class="dropdown-section">
        <div class="section-title">快捷导航</div>
        <button
          v-for="(item, idx) in filteredItems"
          :key="item.path"
          type="button"
          class="dropdown-item"
          :class="{ 'dropdown-item--active': idx === selectedIndex }"
          @pointerenter="item.path && prefetchRoute(item.path)"
          @click="selectItem(item)"
        >
          <SvgIcon :name="item.icon" size="sm" class="item-icon" aria-hidden="true" />
          <div class="item-content">
            <span class="item-title">{{ item.title }}</span>
            <span class="item-desc">{{ item.category }} · {{ item.description }}</span>
          </div>
        </button>
      </div>
      <p
        v-if="filteredItems.length === 0 && query.trim()"
        class="search-empty"
        role="status"
      >
        没有匹配的平台功能或页面。
      </p>
    </div>
  </div>
</template>
<script setup lang="ts">
import { computed, ref, onMounted, onScopeDispose } from 'vue'
import { useRouter } from 'vue-router'
import { prefetchRoute } from '@/router'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { useMe } from '@/composables/useAccount'
import { useNavigation } from '@/composables/useNavigation'
import { useProjects } from '@/composables/useProjects'
import { useThemeStore } from '@/stores/theme'
import { navigationTarget } from '@/utils/navigation'
interface SearchItem {
  title: string
  category: string
  description: string
  path: string
  icon: string
  keywords: string[]
  action?: () => void
}
const router = useRouter()
const themeStore = useThemeStore()
const query = ref('')
const isFocused = ref(false)
const selectedIndex = ref(0)
const inputRef = ref<HTMLInputElement | null>(null)
const containerRef = ref<HTMLElement | null>(null)
const { me } = useMe()
const shortcutHint = computed(() => {
  const platform = typeof navigator !== 'undefined' ? (navigator.platform || navigator.userAgent || '') : ''
  return /mac|iphone|ipad|ipod/i.test(platform) ? '⌘K' : 'Ctrl+K'
})
const helpPath = computed(() => {
  if (me.value.kind !== 'success') return '/help/student'
  const roles = me.value.data.roles
  if (roles.includes('platform_admin')) return '/help/admin'
  if (roles.includes('teacher')) return '/help/teacher'
  return '/help/student'
})
const navigation = useNavigation()
const projects = useProjects()
const items = computed<SearchItem[]>(() => [
  ...navigation.items.value.map((item) => ({
    title: item.label,
    category: item.scenarioLabel,
    description: item.description,
    path: navigationTarget(item, projects.selectedProjectId),
    icon: item.icon,
    keywords: item.keywords,
  })),
  {
    title: '切换浅色 / 深色主题',
    category: '快捷命令',
    description: `当前主题：${themeStore.preference}`,
    path: '#action:theme',
    icon: 'contrast',
    keywords: ['theme', 'dark', 'light', '主题', '深色', '浅色'],
    action: () => {
      const order = ['system', 'light', 'dark'] as const
      themeStore.setTheme(order[(order.indexOf(themeStore.preference) + 1) % order.length])
    },
  },
  {
    title: '打开使用手册',
    category: '帮助',
    description: '查看账号、SSH、令牌与常见错误说明',
    path: helpPath.value,
    icon: 'help',
    keywords: ['help', 'docs', 'manual', '帮助', '手册'],
  },
])
const filteredItems = computed(() => {
  const q = query.value.trim().toLowerCase()
  if (!q) return items.value.slice(0, 5)
  return items.value.filter(
    (item) =>
      item.title.toLowerCase().includes(q) ||
      item.category.toLowerCase().includes(q) ||
      item.keywords.some((k) => k.toLowerCase().includes(q)),
  )
})
function onFocus() {
  isFocused.value = true
  selectedIndex.value = 0
}
function clearQuery() {
  query.value = ''
  selectedIndex.value = 0
  inputRef.value?.focus()
}
function closeDropdown() {
  isFocused.value = false
}
function navigateDown() {
  if (filteredItems.value.length === 0) return
  selectedIndex.value = (selectedIndex.value + 1) % filteredItems.value.length
}
function navigateUp() {
  if (filteredItems.value.length === 0) return
  selectedIndex.value =
    (selectedIndex.value - 1 + filteredItems.value.length) % filteredItems.value.length
}
function selectItem(item: SearchItem) {
  if (item.action) item.action()
  else void router.push(item.path)
  closeDropdown()
  query.value = ''
}
function selectCurrent() {
  if (filteredItems.value.length > 0) {
    const item = filteredItems.value[selectedIndex.value] || filteredItems.value[0]
    selectItem(item)
  }
}
function isInteractiveConsoleTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false
  return Boolean(
    target.closest('.xterm, .xterm-console, .novnc-console') || target.tagName === 'CANVAS',
  )
}
function handleGlobalKeydown(e: KeyboardEvent) {
  if (isInteractiveConsoleTarget(e.target)) return
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
    e.preventDefault()
    inputRef.value?.focus()
    inputRef.value?.select()
    return
  }
  if (e.key === '/' && !isFocused.value) {
    const target = e.target as HTMLElement | null
    const isEditing =
      target?.tagName === 'INPUT' ||
      target?.tagName === 'TEXTAREA' ||
      target?.tagName === 'SELECT' ||
      Boolean(target?.isContentEditable)
    if (!isEditing) {
      e.preventDefault()
      inputRef.value?.focus()
    }
  }
}
function handleClickOutside(e: MouseEvent) {
  if (containerRef.value && !containerRef.value.contains(e.target as Node)) {
    isFocused.value = false
  }
}
onMounted(() => {
  document.addEventListener('keydown', handleGlobalKeydown)
  document.addEventListener('click', handleClickOutside)
})
onScopeDispose(() => {
  document.removeEventListener('keydown', handleGlobalKeydown)
  document.removeEventListener('click', handleClickOutside)
})
</script>
<style scoped>
.gcp-search-bar {
  position: relative;
  flex: 1;
  max-width: 480px;
  min-width: 180px;
}
.search-input-box {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  height: 36px;
  padding: 0 var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-high);
  border: 1px solid transparent;
  transition: background-color var(--motion-duration-fast) var(--motion-ease-out), border-color var(--motion-duration-fast) var(--motion-ease-out), box-shadow var(--motion-duration-fast) var(--motion-ease-out);
}
.search-input-box:hover { background: var(--md-sys-color-surface-container-highest); }
.search-input-box--focused {
  background: var(--md-sys-color-surface);
  border-color: var(--md-sys-color-primary);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.15);
}
.search-icon { color: var(--md-sys-color-on-surface-variant); flex-shrink: 0; }
.search-input {
  flex: 1;
  min-width: 0;
  border: none;
  background: transparent;
  outline: none;
  font: var(--md-sys-body-medium);
  color: var(--md-sys-color-on-surface);
}
.search-shortcut {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border-radius: 4px;
  background: var(--md-sys-color-surface-container);
  border: 1px solid var(--md-sys-color-outline-variant);
  font: var(--md-sys-label-small);
  color: var(--md-sys-color-on-surface-variant);
}
.clear-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  padding: 0;
  border: none;
  border-radius: 50%;
  background: transparent;
  color: var(--md-sys-color-on-surface-variant);
  cursor: pointer;
}
.search-dropdown {
  position: absolute;
  top: calc(100% + 4px);
  left: 0;
  right: 0;
  z-index: 1300;
  background: var(--md-sys-color-surface);
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-medium);
  box-shadow: var(--md-sys-elevation-3);
  max-height: 380px;
  overflow-y: auto;
  padding: var(--space-2) 0;
}
.dropdown-section { padding: var(--space-1) 0; }
.dropdown-section + .dropdown-section { border-top: 1px solid var(--md-sys-color-outline-variant); }
.section-title {
  padding: var(--space-1) var(--space-4);
  font: var(--md-sys-label-small);
  font-size: 11px;
  font-weight: 600;
  color: var(--md-sys-color-on-surface-variant);
  text-transform: uppercase;
  letter-spacing: 0.5px;
}
.search-empty {
  padding: var(--space-4);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
  text-align: center;
}
.dropdown-item {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  width: 100%;
  padding: var(--space-2) var(--space-4);
  border: none;
  background: transparent;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--motion-duration-fast) var(--motion-ease-out);
}
.dropdown-item:hover, .dropdown-item--active { background: var(--md-sys-color-surface-container-high); }
.item-icon { color: var(--md-sys-color-primary); flex-shrink: 0; }
.item-content { display: flex; flex-direction: column; overflow: hidden; }
.item-title { font: var(--md-sys-body-medium); font-weight: 500; color: var(--md-sys-color-on-surface); }
.item-desc { font: var(--md-sys-body-small); font-size: 11px; color: var(--md-sys-color-on-surface-variant); }
@media (max-width: 600px) {
.gcp-search-bar { display: none; }
}
</style>

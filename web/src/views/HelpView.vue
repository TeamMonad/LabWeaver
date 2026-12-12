<template>
  <div class="help-view">
    <nav class="help-chapters" aria-label="手册章节">
      <RouterLink
        v-for="item in chapters"
        :key="item.id"
        :to="`/help/${item.id}`"
        class="help-chapter"
        :class="{ active: item.id === chapter?.id }"
        :aria-current="item.id === chapter?.id ? 'page' : undefined"
      >
        {{ item.title }}
      </RouterLink>
    </nav>
    <div v-if="chapter" class="help-layout">
      <nav class="help-toc" aria-label="本章目录">
        <a
          v-for="heading in chapter.headings"
          :key="heading.id"
          :href="`#${heading.id}`"
          :class="`help-toc__item help-toc__item--${heading.level}`"
        >{{ heading.text }}</a>
      </nav>
      <!-- Trusted HTML rendered from repository Markdown at build time (vite-plugin-manual.ts, raw HTML disabled). -->
      <!-- eslint-disable-next-line vue/no-v-html -->
      <article ref="article" class="help-article" data-testid="help-article" @click="followLink" v-html="chapter.html" />
    </div>
    <section v-else class="help-missing">
      <h1>没有这个章节</h1>
      <p>请从上方选择手册章节。</p>
    </section>
  </div>
</template>
<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { chapters } from 'virtual:labweaver-manual'
const route = useRoute()
const router = useRouter()
const article = ref<HTMLElement | null>(null)
const chapter = computed(() => chapters.find((item) => item.id === route.params.chapter) ?? null)
function followLink(event: MouseEvent) {
  const link = (event.target as HTMLElement | null)?.closest('a')
  const href = link?.getAttribute('href')
  if (!href || !href.startsWith('/help/') || event.ctrlKey || event.metaKey || event.shiftKey) return
  event.preventDefault()
  void router.push(href)
}
watch(
  () => [chapter.value?.id, route.hash] as const,
  async ([id, hash]) => {
    if (!id) return
    document.title = `${chapter.value?.title} · 使用手册`
    await nextTick()
    const target = hash ? document.getElementById(hash.slice(1)) : null
    if (!target || !article.value?.contains(target)) return
    target.tabIndex = -1
    target.focus()
    target.scrollIntoView?.({ block: 'start' })
  },
  { immediate: true },
)
</script>
<style scoped>
.help-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.help-chapters { display: flex; flex-wrap: wrap; gap: var(--space-2); }
.help-chapter {
  padding: var(--space-2) var(--space-4);
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-full);
  color: var(--md-sys-color-on-surface);
  font: var(--md-sys-label-large);
  text-decoration: none;
}
.help-chapter.active {
  border-color: var(--md-sys-color-primary);
  background: var(--md-sys-color-secondary-container);
  color: var(--md-sys-color-on-secondary-container);
}
.help-layout {
  display: grid;
  grid-template-columns: minmax(200px, 260px) minmax(0, 1fr);
  gap: var(--space-6);
  align-items: start;
}
.help-toc {
  display: grid;
  gap: var(--space-1);
  font: var(--md-sys-body-small);
  overflow-wrap: anywhere;
}
@media (max-width: 900px) {
.help-layout { grid-template-columns: minmax(0, 1fr); }
}
@media (width > 900px) {
.help-toc {
  position: sticky;
  inset-block-start: 0;
  max-block-size: calc(100dvh - var(--app-top-bar-height) - var(--space-12));
  overflow: auto;
}
}
.help-toc__item { color: var(--md-sys-color-on-surface-variant); text-decoration: none; }
.help-toc__item:hover { color: var(--md-sys-color-primary); }
.help-toc__item--3 { padding-left: var(--space-4); }
.help-article { min-width: 0; overflow-wrap: anywhere; font: var(--md-sys-body-large); line-height: 1.7; }
.help-article :deep(h1) { margin-bottom: var(--space-4); font: var(--md-sys-headline-medium); }
.help-article :deep(h2) { margin: var(--space-8) 0 var(--space-3); font: var(--md-sys-headline-small); }
.help-article :deep(h3) { margin: var(--space-6) 0 var(--space-2); font: var(--md-sys-title-large); }
.help-article :deep(h2), .help-article :deep(h3) { scroll-margin-top: var(--space-4); }
.help-article :deep(p), .help-article :deep(ul), .help-article :deep(ol), .help-article :deep(pre) {
  margin-bottom: var(--space-3);
}
.help-article :deep(ul), .help-article :deep(ol) { padding-left: var(--space-6); }
.help-article :deep(code) { font-family: var(--md-sys-font-family-mono); font-size: 0.9em; }
.help-article :deep(pre) {
  padding: var(--space-3) var(--space-4);
  overflow-x: auto;
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container);
}
.help-article :deep(a) { color: var(--md-sys-color-primary); }
.help-missing h1 { font: var(--md-sys-headline-small); }
</style>

<template>
  <footer class="app-footer" data-testid="app-footer">
    <span v-if="site?.footerContact" class="app-footer__contact lw-pre">{{ site.footerContact }}</span>
    <span class="app-footer__links">
      <RouterLink :to="helpPath">使用手册</RouterLink>
      <button v-if="signedIn" type="button" class="text-button small" data-testid="feedback-open" @click="openFeedback">
        <SvgIcon name="feedback" size="sm" aria-hidden="true" />
        <span>反馈与举报</span>
      </button>
    </span>
    <span v-if="sent" class="app-footer__sent" role="status">反馈已提交，处理后会通知你。</span>
    <FeedbackDialog :open="feedbackOpen" @close="feedbackOpen = false" @sent="onSent" />
  </footer>
</template>
<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { RouterLink } from 'vue-router'
import SvgIcon from '@/components/common/SvgIcon.vue'
import FeedbackDialog from './FeedbackDialog.vue'
import { useMe, useSite } from '@/composables/useAccount'
defineProps<{ signedIn: boolean }>()
const { me } = useMe()
const helpPath = computed(() => {
  if (me.value.kind !== 'success') return '/help/student'
  const roles = me.value.data.roles
  if (roles.includes('platform_admin')) return '/help/admin'
  if (roles.includes('teacher')) return '/help/teacher'
  return '/help/student'
})
const { site, load } = useSite()
const feedbackOpen = ref(false)
const sent = ref(false)
function openFeedback() {
  sent.value = false
  feedbackOpen.value = true
}
function onSent() {
  feedbackOpen.value = false
  sent.value = true
}
onMounted(() => void load())
</script>
<style scoped>
.app-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  max-width: var(--content-max-width);
  margin: var(--space-12) auto 0;
  padding-top: var(--space-4);
  border-top: 1px solid var(--md-sys-color-outline-variant);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}
.app-footer__links { display: flex; align-items: center; gap: var(--space-3); }
.app-footer__links a { color: var(--md-sys-color-primary); }
.app-footer__sent { flex-basis: 100%; color: var(--md-sys-color-primary); }
</style>

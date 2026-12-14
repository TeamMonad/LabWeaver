<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>反馈与举报</h1>
      <p>用户从页面底部“反馈与举报”提交的内容。填写处理结果并标记已处理后，提交人会收到通知。</p>
    </header>
    <section class="md-card lw-card" aria-labelledby="feedback-list-title">
      <div class="feedback-toolbar">
        <h2 id="feedback-list-title">反馈列表</h2>
        <AppSelect v-model="status" aria-label="状态" @update:model-value="load">
          <option value="open">待处理</option>
          <option value="resolved">已处理</option>
          <option value="">全部</option>
        </AppSelect>
      </div>
      <AsyncStateView :state="items" empty-text="没有反馈。" @retry="load">
        <template #success="{ data }">
          <ul class="feedback-list">
            <li v-for="item in data" :key="item.id" class="feedback-item" :data-testid="`feedback-${item.id}`">
              <div class="feedback-item__head">
                <span class="lw-badge">{{ CATEGORY_LABEL[item.category] }}</span>
                <span class="lw-badge">{{ item.status === 'open' ? '待处理' : '已处理' }}</span>
                <span class="lw-hint" :data-testid="`feedback-reporter-${item.id}`">
                  {{ formatTimestamp(item.createdAt) }} · 提交人
                  <template v-if="item.reporterDisplayName || item.reporterUsername">
                    <span :title="item.reporterSubject">{{ item.reporterDisplayName || item.reporterUsername }}</span>
                    <span v-if="item.reporterDisplayName && item.reporterUsername">（<code class="lw-mono">{{ item.reporterUsername }}</code>）</span>
                  </template>
                  <code v-else class="lw-mono">{{ item.reporterSubject }}</code>
                </span>
              </div>
              <p class="lw-pre">{{ item.body }}</p>
              <p v-if="item.page || item.resourceRef" class="lw-hint">
                <span v-if="item.page">页面 <code class="lw-mono">{{ item.page }}</code></span>
                <span v-if="item.resourceRef"> 资源 <code class="lw-mono">{{ item.resourceRef }}</code></span>
              </p>
              <p v-if="item.status === 'resolved'" class="feedback-item__resolution">
                处理结果：<span class="lw-pre">{{ item.resolution }}</span>
                <span class="lw-hint">（{{ item.resolvedAt ? formatTimestamp(item.resolvedAt) : '' }}）</span>
              </p>
              <form v-else class="lw-form-row" @submit.prevent="resolve(item)">
                <label class="lw-field lw-field--wide">
                  <span class="lw-field-label">处理结果</span>
                  <input v-model.trim="resolutions[item.id]" class="text-input" maxlength="2000" />
                </label>
                <button type="submit" class="tonal-button small" :disabled="!resolutions[item.id] || acting === item.id">标记已处理</button>
              </form>
            </li>
          </ul>
          <div v-if="nextCursor" class="lw-load-more">
            <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">{{ loadingMore ? '加载中…' : '加载更多' }}</button>
          </div>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="failure" :diagnostic="failure" />
    </section>
  </div>
</template>
<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { listFeedback, resolveFeedback } from '@labweaver/client-sdk'
import type { Feedback, FeedbackCategory, FeedbackStatus } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useCursorList } from '@/composables/useCursorList'
import type { DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
const CATEGORY_LABEL: Record<FeedbackCategory, string> = { feedback: '意见反馈', report: '违规举报', personal_info: '个人信息问题' }
const status = ref<FeedbackStatus | ''>('open')
const resolutions = reactive<Record<string, string>>({})
const acting = ref<string | null>(null)
const failure = ref<DiagnosticViewModel | null>(null)
const { state: items, nextCursor, loadingMore, load, loadMore } = useCursorList({
  fetchPage: (cursor) => {
    const query = { limit: 50, ...(status.value ? { status: status.value } : {}) }
    return listFeedback({ query: cursor ? { ...query, cursor } : query })
  },
  loadErrorCode: 'FEEDBACK_LOAD_FAILED',
  loadErrorMessage: '加载反馈失败。',
  moreErrorCode: 'FEEDBACK_MORE_FAILED',
  moreErrorMessage: '加载更多反馈失败。',
  onMoreError: (diagnostic) => { failure.value = diagnostic },
})
async function resolve(item: Feedback) {
  acting.value = item.id
  failure.value = null
  try {
    const result = await resolveFeedback({ path: { id: item.id }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { resolution: resolutions[item.id] } })
    if (result.error) {
      failure.value = adminFailure(result.error, 'FEEDBACK_RESOLVE_FAILED', '标记已处理失败。').diagnostic
      return
    }
    delete resolutions[item.id]
    await load()
  } finally {
    acting.value = null
  }
}
onMounted(load)
</script>
<style scoped>
.feedback-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
}
.feedback-list { display: grid; gap: var(--space-3); list-style: none; }
.feedback-item {
  display: grid;
  gap: var(--space-2);
  padding: var(--space-3);
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-small);
  font: var(--md-sys-body-medium);
}
.feedback-item__head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
</style>

<template>
  <div class="lw-field lw-field--wide">
    <label class="lw-field-label" :for="id">{{ label }}</label>
    <select :id="id" v-model="selected" name="projectId" class="text-input" :data-testid="testId" :disabled="state.kind === 'loading'">
      <option value="">{{ optional ? '按课程自动分配' : '请选择项目' }}</option>
      <option v-for="project in choices" :key="project.id" :value="project.id">{{ project.name }} · {{ project.dnsLabel }}</option>
    </select>
    <DiagnosticBanner v-if="state.kind === 'error'" :diagnostic="state.diagnostic" @retry="load" />
    <p v-else-if="state.kind === 'empty' || (state.kind === 'success' && !choices.length)" class="lw-hint">
      没有{{ ownerOnly ? '你拥有的' : '可写' }}项目。请到 <RouterLink to="/account/projects">我的项目</RouterLink> 创建项目或联系项目所有者授权。
    </p>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, useId } from 'vue'
import { RouterLink } from 'vue-router'
import { listPlatformProjects } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { canMutate } from '@/utils/projectAccess'
import { useCollection } from '../teaching'

const props = defineProps<{ label: string; testId: string; ownerOnly?: boolean; optional?: boolean }>()
const selected = defineModel<string>({ required: true })
const id = useId()
const { state, items, load } = useCollection(cursor => listPlatformProjects({ query: { limit: 100, cursor } }), 'PROJECT_LIST_FAILED', '项目')
const choices = computed(() => items.value.filter(p => !p.hidden && canMutate(p.effectiveRole) && (!props.ownerOnly || p.effectiveRole !== 'editor')))
onMounted(load)
</script>

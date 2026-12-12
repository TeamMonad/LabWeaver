<template>
  <button type="button" class="filled-button" @click="open = true">打开表单</button>
  <!-- Intentionally declared before the form but opened after it. -->
  <ConfirmDialog
    :open="confirming"
    title="放弃修改？"
    description="尚未保存的修改将丢失。"
    @cancel="confirming = false"
    @confirm="confirming = open = false"
  />
  <FormDialog :open="open" title="表单弹层交互测试" @close="open = false">
    <form class="lw-form" @submit.prevent>
      <label class="lw-field">
        <span class="lw-field-label">名称</span>
        <input class="text-input" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">规格</span>
        <AppSelect v-model="profile" aria-label="规格">
          <option value="">请选择</option>
          <option value="ubuntu">Ubuntu 24.04</option>
          <option value="gpu">GPU</option>
        </AppSelect>
      </label>
      <label class="lw-field">
        <span class="lw-field-label">截止时间</span>
        <AppDateTimePicker v-model="date" />
      </label>
    </form>
    <template #actions>
      <button type="button" class="text-button" @click="confirming = true">放弃修改</button>
      <button type="button" class="filled-button" @click="open = false">关闭</button>
    </template>
  </FormDialog>
</template>
<script setup lang="ts">
import { ref } from 'vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
const open = ref(false)
const confirming = ref(false)
const profile = ref('')
const date = ref('2026-06-15T09:30')
</script>

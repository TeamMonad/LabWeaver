<template>
  <div class="csv-input">
    <label class="lw-field">
      <span class="lw-field-label">{{ label }}</span>
      <textarea
        :value="modelValue"
        class="text-input lw-mono"
        rows="6"
        spellcheck="false"
        :placeholder="placeholder"
        :data-testid="testid"
        @input="emit('update:modelValue', ($event.target as HTMLTextAreaElement).value)"
      />
    </label>
    <label class="csv-input__file">
      <span>或选择 CSV 文件：</span>
      <input type="file" accept=".csv,text/csv,text/plain" @change="readFile" />
    </label>
    <p class="lw-hint">{{ hint }} 最多 2000 行数据；第一行第一个单元格为 username 时作为表头跳过。</p>
  </div>
</template>

<script setup lang="ts">
/** CSV text for the account and organization imports: typed or read from a chosen file. */
defineProps<{ modelValue: string; label: string; hint: string; placeholder?: string; testid?: string }>()
const emit = defineEmits<{ 'update:modelValue': [value: string] }>()

async function readFile(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  if (file) emit('update:modelValue', await file.text())
  input.value = ''
}
</script>

<style scoped>
.csv-input {
  display: grid;
  gap: var(--space-2);
}

.csv-input__file {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  font: var(--md-sys-body-small);
}
</style>

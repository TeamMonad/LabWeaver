<template>
  <fieldset class="vm-access" :disabled="disabled">
    <legend>VM 登录与 SSH（可选）</legend>
    <div class="choice">
      <input :id="`${id}-declare`" name="declareUser" type="checkbox" :checked="!!modelValue" :aria-describedby="`${id}-hint`" @change="toggleDeclaration" />
      <label :for="`${id}-declare`">声明镜像的默认登录用户</label>
    </div>
    <p :id="`${id}-hint`" class="hint">不确定时请勿声明。未声明或未勾选 Guest Agent 时，使用 cloud-init（NoCloud）在创建时获取公钥，之后不会自动更新或撤销。</p>
    <template v-if="modelValue">
      <label :for="`${id}-user`">默认登录用户（必填）</label>
      <p :id="`${id}-format`" class="hint">请核实镜像内已有的非 root 用户，不会创建账号。以小写字母或下划线开头，限 1–32 个小写字母、数字、下划线或短横线。</p>
      <input
        :id="`${id}-user`"
        ref="userInput"
        :value="modelValue.defaultUser"
        type="text"
        name="defaultUser"
        required
        :pattern="VM_LOGIN_PATTERN.source"
        autocapitalize="none"
        autocorrect="off"
        spellcheck="false"
        class="text-input"
        :aria-invalid="invalid"
        :aria-describedby="invalid ? `${id}-format ${id}-error` : `${id}-format`"
        @input="emit('update:modelValue', { ...modelValue, defaultUser: ($event.target as HTMLInputElement).value })"
        @change="touched = true"
      />
      <p v-if="invalid" :id="`${id}-error`" class="error">请填写符合上述格式的登录用户名，不能使用 root。</p>
      <div class="choice">
        <input :id="`${id}-agent`" name="guestAgent" type="checkbox" :checked="modelValue.guestAgent" :aria-describedby="`${id}-security`" @change="emit('update:modelValue', { ...modelValue, guestAgent: ($event.target as HTMLInputElement).checked })" />
        <label :for="`${id}-agent`">已验证 QEMU Guest Agent 可管理该用户的 SSH 公钥</label>
      </div>
      <p
        :id="`${id}-security`"
        class="hint"
      >
        仅在可信镜像上实测后勾选。导入时不会安装或验证代理；启用后可能覆盖该用户原有的公钥，误报可能导致 SSH 无法登录。变更须等同步成功，不保证实时撤销。
      </p>
    </template>
  </fieldset>
</template>
<script setup lang="ts">
import { computed, nextTick, ref, useId } from 'vue'
import type { Image } from '@labweaver/client-sdk'
import { VM_LOGIN_PATTERN } from '@/utils/vms'

type Declaration = NonNullable<Image['vmCapabilities']> | null
const props = defineProps<{ modelValue: Declaration; disabled: boolean }>()
const emit = defineEmits<{ 'update:modelValue': [value: Declaration] }>()
const id = useId()
const userInput = ref<HTMLInputElement | null>(null)
const touched = ref(false)
const invalid = computed(() => touched.value && !!props.modelValue && !VM_LOGIN_PATTERN.test(props.modelValue.defaultUser))
function toggleDeclaration() {
  touched.value = false
  emit('update:modelValue', props.modelValue ? null : { defaultUser: '', guestAgent: false })
}
function validate() {
  touched.value = true
  if (!invalid.value) return true
  void nextTick(() => userInput.value?.focus())
  return false
}
defineExpose({ validate })
</script>
<style scoped>
.vm-access { display: grid; gap: var(--space-1); border: none; min-inline-size: 0; font: var(--md-sys-body-medium); }
legend { font: var(--md-sys-label-medium); }
.choice { display: flex; align-items: center; gap: var(--space-2); }
.choice label { padding-block: var(--space-2); cursor: pointer; }
.hint, .error { font: var(--md-sys-body-small); color: var(--md-sys-color-on-surface-variant); }
.error { color: var(--md-sys-color-error); }
.text-input { min-inline-size: 0; font-family: var(--md-sys-font-family-mono); }
.text-input[aria-invalid='true'] { border-color: var(--md-sys-color-error); }
</style>

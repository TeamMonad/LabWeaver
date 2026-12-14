<template>
  <DialogRoot :open="open" @update:open="onOpenChange">
    <!-- Mount the portal in opening order, not the order of the closed dialogs. -->
    <DialogPortal v-if="open">
      <DialogOverlay class="form-dialog__scrim" />
      <DialogContent
        class="form-dialog"
        :class="{ 'form-dialog--wide': size === 'wide' }"
        :aria-describedby="undefined"
        @escape-key-down="guardDismiss"
        @interact-outside="guardDismiss"
      >
        <DialogTitle as="h2" class="form-dialog__title">{{ title }}</DialogTitle>
        <div class="form-dialog__body">
          <slot />
        </div>
        <div class="form-dialog__actions">
          <slot name="actions" />
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
<script setup lang="ts">
import { DialogContent, DialogOverlay, DialogPortal, DialogRoot, DialogTitle } from 'reka-ui'
const props = withDefaults(
  defineProps<{
    open: boolean
    title: string
    busy?: boolean
    persistent?: boolean
    size?: 'default' | 'wide'
  }>(),
  { busy: false, persistent: false, size: 'default' },
)
const emit = defineEmits<{ close: [] }>()
function onOpenChange(next: boolean) {
  if (!next && !props.busy && !props.persistent) emit('close')
}
function guardDismiss(event: Event) {
  if (props.busy || props.persistent) event.preventDefault()
}
</script>
<style scoped>
.form-dialog__scrim {
  position: fixed;
  inset: 0;
  z-index: var(--app-z-overlay);
  background: var(--md-sys-color-scrim);
}
.form-dialog {
  position: fixed;
  top: 50%;
  left: 50%;
  z-index: var(--app-z-overlay);
  display: grid;
  gap: var(--space-4);
  width: min(560px, calc(100vw - 32px));
  max-height: calc(100vh - 32px);
  overflow-y: auto;
  padding: var(--space-6);
  border-radius: var(--md-sys-shape-extra-large);
  background: var(--md-sys-color-surface-container-high);
  color: var(--md-sys-color-on-surface);
  transform: translate(-50%, -50%);
  box-shadow: var(--md-sys-elevation-3);
}
.form-dialog--wide {
  width: min(1180px, calc(100vw - 32px));
}
.form-dialog__title { font: var(--md-sys-headline-small); }
.form-dialog__body { display: grid; gap: var(--space-3); font: var(--md-sys-body-medium); }
.form-dialog__actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
</style>

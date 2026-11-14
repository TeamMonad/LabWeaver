<template>
  <DialogRoot :open="open" @update:open="onOpenChange">
    <DialogPortal>
      <DialogOverlay class="form-dialog__scrim" />
      <DialogContent class="form-dialog" :aria-describedby="undefined" @escape-key-down="guardDismiss" @interact-outside="guardDismiss">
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
/**
 * A modal form built on Reka UI Dialog: focus is trapped inside and returns to
 * the opener. The parent owns `open`; Esc and outside clicks report `close`
 * unless `busy` is set, so a submit in flight is never abandoned silently.
 */
import { DialogContent, DialogOverlay, DialogPortal, DialogRoot, DialogTitle } from 'reka-ui'

const props = withDefaults(defineProps<{ open: boolean; title: string; busy?: boolean }>(), { busy: false })
const emit = defineEmits<{ close: [] }>()

function onOpenChange(next: boolean) {
  if (!next && !props.busy) emit('close')
}

function guardDismiss(event: Event) {
  if (props.busy) event.preventDefault()
}
</script>

<style scoped>
.form-dialog__scrim {
  position: fixed;
  inset: 0;
  z-index: 2000;
  background: var(--md-sys-color-scrim);
}

.form-dialog {
  position: fixed;
  top: 50%;
  left: 50%;
  z-index: 2001;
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

.form-dialog__title {
  font: var(--md-sys-headline-small);
}

.form-dialog__body {
  display: grid;
  gap: var(--space-3);
  font: var(--md-sys-body-medium);
}

.form-dialog__actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-2);
}
</style>

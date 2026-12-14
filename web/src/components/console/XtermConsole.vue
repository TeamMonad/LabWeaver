<template>
  <div class="xterm-console">
    <div ref="terminalEl" class="xterm-host" />
  </div>
</template>
<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import type { Terminal } from '@xterm/xterm'
import type { FitAddon } from '@xterm/addon-fit'
interface Props {
  send: (data: string | ArrayBuffer) => void
  sendResize?: (cols: number, rows: number) => void
}
const props = defineProps<Props>()
const emit = defineEmits<{ diagnostic: [code: string] }>()
const terminalEl = ref<HTMLDivElement | null>(null)
let terminal: Terminal | null = null
let fitAddon: FitAddon | null = null
let resizeObserver: ResizeObserver | null = null
let resizeFrame: number | null = null
let lastCols = 0
let lastRows = 0
let disposed = false
const pendingWrites: (string | Uint8Array)[] = []
function handleData(data: string | ArrayBuffer) {
  const payload = typeof data === 'string' ? data : new Uint8Array(data)
  if (terminal) terminal.write(payload)
  else pendingWrites.push(payload)
}
defineExpose({ handleData })
function fitAndNotify() {
  if (!terminal || !fitAddon || !terminalEl.value) return
  if (terminalEl.value.clientWidth <= 0 || terminalEl.value.clientHeight <= 0) {
    emit('diagnostic', 'CONSOLE_LAYOUT_NOT_READY')
    return
  }
  try {
    fitAddon.fit()
  } catch {
    emit('diagnostic', 'CONSOLE_LAYOUT_NOT_READY')
    return
  }
  if (terminal.cols <= 0 || terminal.rows <= 0) {
    emit('diagnostic', 'CONSOLE_RESIZE_INVALID')
    return
  }
  if (terminal.cols === lastCols && terminal.rows === lastRows) return
  lastCols = terminal.cols
  lastRows = terminal.rows
  props.sendResize?.(terminal.cols, terminal.rows)
}
function scheduleFit() {
  if (typeof requestAnimationFrame === 'undefined') {
    fitAndNotify()
    return
  }
  if (resizeFrame !== null) cancelAnimationFrame(resizeFrame)
  resizeFrame = requestAnimationFrame(() => {
    resizeFrame = null
    fitAndNotify()
  })
}
onMounted(async () => {
  if (!terminalEl.value) return
  const [{ Terminal: TerminalCtor }, { FitAddon: FitAddonCtor }] = await Promise.all([
    import('@xterm/xterm'),
    import('@xterm/addon-fit'),
    import('@xterm/xterm/css/xterm.css'),
  ])
  if (disposed || !terminalEl.value) return
  terminal = new TerminalCtor({
    cursorBlink: true,
    fontSize: 13,
    fontFamily: 'ui-monospace, SFMono-Regular, Menlo, monospace',
    theme: {
      background: '#1e1e1e',
      foreground: '#d4d4d4',
      black: '#1e1e1e',
      brightBlack: '#a3a3a3',
      red: '#f48771',
      brightRed: '#f48771',
      green: '#7ec699',
      brightGreen: '#7ec699',
      yellow: '#e5c07b',
      brightYellow: '#e5c07b',
      blue: '#7aa2f7',
      brightBlue: '#7aa2f7',
      magenta: '#c586c0',
      brightMagenta: '#c586c0',
      cyan: '#56b6c2',
      brightCyan: '#56b6c2',
      white: '#d4d4d4',
      brightWhite: '#ffffff',
      cursor: '#d4d4d4',
    },
  })
  fitAddon = new FitAddonCtor()
  terminal.loadAddon(fitAddon)
  terminal.open(terminalEl.value)
  for (const chunk of pendingWrites.splice(0)) terminal.write(chunk)
  terminal.onData((data) => props.send(data))
  terminal.focus()
  fitAndNotify()
  resizeObserver = new ResizeObserver(() => scheduleFit())
  resizeObserver.observe(terminalEl.value)
})
onBeforeUnmount(() => {
  disposed = true
  pendingWrites.length = 0
  if (resizeFrame !== null && typeof cancelAnimationFrame !== 'undefined') cancelAnimationFrame(resizeFrame)
  resizeFrame = null
  resizeObserver?.disconnect()
  terminal?.dispose()
  terminal = null
  fitAddon = null
})
</script>
<style scoped>
.xterm-console {
  width: 100%;
  height: 460px;
  min-height: 280px;
  max-height: 80vh;
  resize: vertical;
  border-radius: var(--md-sys-shape-medium);
  overflow: hidden;
  background: #1e1e1e;
}
.xterm-host {
  width: 100%;
  height: 100%;
  padding: var(--space-2);
  box-sizing: border-box;
  overflow: hidden;
}
@media (max-width: 599px) {
.xterm-console { height: 360px; }
}
</style>

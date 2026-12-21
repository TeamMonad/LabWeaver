<template>
  <div class="network-topology" data-testid="network-topology">
    <VueFlow
      :nodes="flowNodes"
      :edges="flowEdges"
      :connection-mode="ConnectionMode.Loose"
      :nodes-connectable="editable"
      :nodes-draggable="true"
      :edges-updatable="false"
      :delete-key-code="null"
      fit-view-on-init
      @connect="onConnect"
      @node-click="onNodeClick"
      @node-drag-stop="onNodeDragStop"
      @edge-click="onEdgeClick"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, reactive, watch } from 'vue'
import { ConnectionMode, VueFlow } from '@vue-flow/core'
import type { Connection, Edge, EdgeMouseEvent, Node, NodeDragEvent, NodeMouseEvent } from '@vue-flow/core'
import '@vue-flow/core/dist/style.css'
import '@vue-flow/core/dist/theme-default.css'
import type { Topology } from '@/utils/networks'
const props = defineProps<{ topology: Topology; editable: boolean }>()
const emit = defineEmits<{
  connect: [source: string, target: string]
  select: [networkId: string]
}>()
const userPositions = reactive<Record<string, { x: number; y: number }>>({})
watch(() => props.topology.nodes, (nodes) => {
  const ids = new Set(nodes.map((node) => node.id))
  for (const id of Object.keys(userPositions)) {
    if (!ids.has(id)) delete userPositions[id]
  }
})
const flowNodes = computed<Node[]>(() => props.topology.nodes.map((node) => ({
  id: node.id,
  type: node.kind === 'subnet' ? 'output' : 'default',
  label: node.label,
  position: userPositions[node.id] ?? node.position,
  connectable: node.kind !== 'subnet' && props.editable,
  class: `topology-node topology-node--${node.kind} topology-node--${node.status}`,
})))
function onNodeDragStop({ node }: NodeDragEvent) {
  userPositions[node.id] = { x: node.position.x, y: node.position.y }
}
const flowEdges = computed<Edge[]>(() => props.topology.edges.map((edge) => ({
  id: edge.id,
  source: edge.source,
  target: edge.target,
  label: edge.label,
  class: `topology-edge topology-edge--${edge.kind}`,
  ...(edge.kind === 'attachment' ? { style: { strokeDasharray: '6 4' } } : {}),
})))
function onConnect(connection: Connection) {
  emit('connect', connection.source, connection.target)
}
function onNodeClick({ node }: NodeMouseEvent) {
  if (props.topology.nodes.some((candidate) => candidate.id === node.id && candidate.kind === 'subnet')) emit('select', node.id)
}
function onEdgeClick({ edge }: EdgeMouseEvent) {
  const networkId = props.topology.edges.find((candidate) => candidate.id === edge.id)?.networkId
  if (networkId) emit('select', networkId)
}
</script>
<style scoped>
.network-topology {
  height: 420px;
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-medium);
  background: var(--md-sys-color-surface-container-lowest);
}
.network-topology :deep(.topology-node--vm) { border-color: var(--md-sys-color-primary); }
.network-topology :deep(.topology-node--subnet) {
  border-color: var(--md-sys-color-tertiary);
  background: var(--md-sys-color-tertiary-container);
  color: var(--md-sys-color-on-tertiary-container);
}
.network-topology :deep(.topology-node--stopped) { opacity: 0.7; }
.network-topology :deep(.topology-node--creating), .network-topology :deep(.topology-node--deleting) {
  border-style: dashed;
}
.network-topology :deep(.vue-flow__edges) {
  z-index: 2;
}
.network-topology :deep(.vue-flow__edge-labels) {
  z-index: 3;
}
</style>

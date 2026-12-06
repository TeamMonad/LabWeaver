<template>
  <!-- The AppShell renders the router outlet keyed by project and session epoch. -->
  <AppShell />
</template>
<script setup lang="ts">
import { onMounted } from 'vue'
import AppShell from '@/components/layout/AppShell.vue'
import { useAuth } from '@/composables/useAuth'
const auth = useAuth()
onMounted(() => {
  auth.loadUser()
})
</script>
<style src="./styles/index.css">

</style>

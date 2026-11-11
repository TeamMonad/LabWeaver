import { computed } from 'vue'
import { useAuth } from '@/composables/useAuth'
import { runtimeConfig } from '@/config/runtime'
import {
  isPlatformAdmin,
  navigationItemsFor,
  navigationScenariosFor,
  type NavigationReader,
} from '@/utils/navigation'

/** Scenario navigation for the signed-in actor and the deployed features; empty while signed out. */
export function useNavigation() {
  const auth = useAuth()
  const reader = computed<NavigationReader | null>(() => {
    if (!auth.isAuthenticated.value) return null
    const config = runtimeConfig.value
    return {
      features: config.kind === 'ready' ? config.features : null,
      platformAdmin: isPlatformAdmin(auth.user.value?.profile),
    }
  })
  return {
    reader,
    scenarios: computed(() => reader.value ? navigationScenariosFor(reader.value) : []),
    items: computed(() => reader.value ? navigationItemsFor(reader.value) : []),
    runtimeConfig,
  }
}

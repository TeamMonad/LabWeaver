import { shallowReactive } from 'vue'
import type { RouteLocationNormalized, Router } from 'vue-router'
const pending = shallowReactive(new WeakMap<Router, RouteLocationNormalized>())
function finish(router: Router, to: RouteLocationNormalized) {
  if (pending.get(router) === to) pending.delete(router)
}
export function trackPendingNavigation(router: Router): void {
  router.beforeEach((to) => {
    pending.set(router, to)
  })
  router.afterEach((to) => finish(router, to))
  router.onError((_error, to) => finish(router, to))
}
export function navigationPending(router: Router): boolean {
  return pending.has(router)
}

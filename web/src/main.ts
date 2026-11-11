import { createApp } from 'vue'
import { createPinia } from 'pinia'
import router from './router'
import App from './App.vue'
import { initializeSdkClient } from '@/api/client'
import { loadRuntimeConfig } from '@/config/runtime'

// Self-hosted fonts (Issue #74: no third-party CDN in production)
import '@fontsource-variable/roboto-flex'
import '@fontsource-variable/noto-sans-sc'
import '@fontsource/roboto/400.css'
import '@fontsource/roboto/500.css'
import 'material-symbols/rounded.css'

async function bootstrap() {
  // Initialize the Public API client before mounting so generated SDK calls use
  // the configured transport from the first render. The deployed features
  // decide the routes a first navigation may enter, so they are read first too.
  await Promise.all([initializeSdkClient(), loadRuntimeConfig()])

  const app = createApp(App)
  app.use(createPinia())
  app.use(router)
  app.mount('#app')
}

bootstrap()

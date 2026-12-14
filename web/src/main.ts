import { createApp } from 'vue'
import router from './router'
import App from './App.vue'
import { initializeSdkClient } from '@/api/client'
import { loadRuntimeConfig } from '@/config/runtime'
async function bootstrap() {
  await Promise.all([initializeSdkClient(), loadRuntimeConfig()])
  const app = createApp(App)
  app.use(router)
  app.mount('#app')
}
bootstrap()

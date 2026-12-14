import { defineConfig, type ProxyOptions } from 'vite'
import vue from '@vitejs/plugin-vue'
import { resolve } from 'path'
import { manualPlugin } from './vite-plugin-manual'

function buildGatewayProxy(target: string, insecure: boolean, ws = false): ProxyOptions {
  const isHttps = target.startsWith('https://')
  return {
    target,
    changeOrigin: true,
    secure: !insecure,
    ws,
    cookieDomainRewrite: '',
    // Strip Secure on Set-Cookie when proxying a remote HTTPS gateway onto local HTTP Vite dev.
    configure: isHttps
      ? (proxy) => {
          proxy.on('proxyRes', (proxyRes) => {
            const cookies = proxyRes.headers['set-cookie']
            if (Array.isArray(cookies)) {
              proxyRes.headers['set-cookie'] = cookies.map((cookie) =>
                cookie.replace(/;\s*Secure\b/gi, ''),
              )
            }
          })
        }
      : undefined,
  }
}

export default defineConfig(() => {
  const explicitTarget = process.env.VITE_API_PROXY_TARGET?.trim()
  const proxyTarget = explicitTarget || 'http://localhost:8080'
  const proxyInsecure = process.env.VITE_PROXY_INSECURE === '1'
  const proxy: Record<string, ProxyOptions> = {
    '/api': buildGatewayProxy(proxyTarget, proxyInsecure, true),
    '/auth': buildGatewayProxy(proxyTarget, proxyInsecure),
    '/connect': buildGatewayProxy(proxyTarget, proxyInsecure, true),
  }
  if (explicitTarget) {
    proxy['/runtime-config.json'] = buildGatewayProxy(proxyTarget, proxyInsecure)
  }

  return {
    plugins: [vue(), manualPlugin(resolve(__dirname, '../docs/usage'))],
    resolve: {
      alias: {
        '@': resolve(__dirname, 'src'),
      },
    },
    build: {
      rollupOptions: {
        output: {
          manualChunks(id) {
            if (!id.includes('node_modules')) return
            if (id.includes('@xterm')) return 'vendor-xterm'
            if (id.includes('@novnc')) return 'vendor-novnc'
            if (id.includes('@vue-flow')) return 'vendor-flow'
            if (id.includes('reka-ui')) return 'vendor-ui'
            if (id.includes('vue')) return 'vendor-vue'
          },
        },
      },
    },
    server: {
      port: 5173,
      host: true,
      proxy,
    },
    test: {
      environment: 'jsdom',
      globals: true,
      pool: process.env.VITEST_MAX_FORKS ? 'forks' : 'threads',
      setupFiles: ['./tests/setup.ts'],
      exclude: ['node_modules', 'dist', 'e2e'],
    },
  }
})

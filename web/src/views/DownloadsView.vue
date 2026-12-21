<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>CLI 下载</h1>
      <p>lw 命令行工具在终端管理沙箱、虚拟机、任务、文件与 SSH 登录。从本平台下载 npm 包并用 npm 全局安装，不需要配置任何 registry。</p>
    </header>
    <section
      v-if="state.kind === 'loading'"
      class="md-card lw-card"
      role="status"
      aria-live="polite"
      aria-busy="true"
      data-testid="downloads-loading"
    >
      <p class="lw-hint">正在读取下载清单…</p>
    </section>
    <section
      v-else-if="state.kind === 'error'"
      class="md-card lw-card"
      role="alert"
      data-testid="downloads-error"
    >
      <h2>暂无可用的 CLI 包</h2>
      <p class="lw-hint">{{ state.reason }}。下载文件由部署生成；如果刚完成部署，请稍后重试。</p>
      <div class="lw-actions">
        <button type="button" class="tonal-button small" @click="load">重试</button>
      </div>
    </section>
    <section
      v-else
      class="md-card lw-card"
      aria-labelledby="downloads-install-title"
      data-testid="downloads-ready"
    >
      <h2 id="downloads-install-title">安装</h2>
      <p class="lw-secret">
        <code data-testid="downloads-install-command">{{ installCommand }}</code>
        <CopyButton :text="installCommand" label="复制命令" />
      </p>
      <p class="lw-hint">
        当前版本 {{ manifest.version }}。安装完成后即可运行 <code>lw</code>：首次使用先执行 <code>lw login</code>，
        或在脚本里用 <code>LABWEAVER_TOKEN</code> 个人访问令牌（见“访问令牌”页与使用手册）。
      </p>
      <h2>完整性校验（SHA-256）</h2>
      <p class="lw-secret">
        <code data-testid="downloads-sha256">{{ manifest.sha256 }}</code>
        <CopyButton :text="manifest.sha256" label="复制校验值" />
      </p>
      <p class="lw-hint">
        下载后核对完整性：<code>echo '{{ manifest.sha256 }}  {{ manifest.file }}' | sha256sum -c -</code>；
        同目录也提供 <code>{{ manifest.file }}.sha256</code> 校验文件。
      </p>
    </section>

    <section
      v-if="state.kind === 'ready'"
      class="md-card lw-card"
      aria-labelledby="downloads-quickstart-title"
      data-testid="downloads-quickstart"
    >
      <h2 id="downloads-quickstart-title">快速开始（推荐用个人访问令牌免配置文件）</h2>
      <p class="lw-hint">
        先在<RouterLink to="/account/tokens">个人设置 → 访问令牌</RouterLink>创建一个 <code>lwpat_...</code> 令牌，然后在终端设置本站地址与令牌即可直接使用 <code>lw</code>（支持 Windows / macOS / Linux，要求 Node.js ≥ 22.19）：
      </p>
      <div class="code-block">
        <span class="lw-field-label">Linux / macOS (bash / zsh)</span>
        <p class="lw-secret">
          <code>{{ posixEnvCommand }}</code>
          <CopyButton :text="posixEnvCommand" label="复制命令" />
        </p>
      </div>
      <div class="code-block">
        <span class="lw-field-label">Windows (PowerShell)</span>
        <p class="lw-secret">
          <code>{{ winEnvCommand }}</code>
          <CopyButton :text="winEnvCommand" label="复制命令" />
        </p>
      </div>
      <h3>连接 VS Code Remote-SSH</h3>
      <p class="lw-hint">
        在虚拟机或工作区详情页复制资源 ID，生成可直接粘贴到 <code>~/.ssh/config</code> 的配置（无需公网 IP 或 VPN）：
      </p>
      <p class="lw-secret">
        <code>lw ssh-config &lt;资源ID&gt; --user ubuntu</code>
        <CopyButton text="lw ssh-config <资源ID> --user ubuntu" label="复制命令" />
      </p>
      <p class="lw-hint">
        也可以使用 <code>lw --help</code> 查看全部命令，或在安装 OIDC 配置文件后用 <code>lw login</code> 进行浏览器授权登录。
      </p>
    </section>
  </div>
</template>
<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { RouterLink } from 'vue-router'
import CopyButton from '@/components/common/CopyButton.vue'
import { loadDownloadManifest, type DownloadManifest } from '@/utils/downloads'

type State =
  | { kind: 'loading' }
  | { kind: 'ready'; manifest: DownloadManifest }
  | { kind: 'error'; reason: string }

const state = ref<State>({ kind: 'loading' })
const manifest = computed<DownloadManifest>(() =>
  state.value.kind === 'ready' ? state.value.manifest : { file: '', sha256: '', version: '' },
)
const origin = computed(() => window.location.origin)
const installCommand = computed(() => `npm install -g ${origin.value}/downloads/${manifest.value.file}`)
const posixEnvCommand = computed(() => `export LABWEAVER_BASE_URL="${origin.value}" LABWEAVER_TOKEN="lwpat_你的令牌"`)
const winEnvCommand = computed(() => `$env:LABWEAVER_BASE_URL="${origin.value}"; $env:LABWEAVER_TOKEN="lwpat_你的令牌"`)

async function load(): Promise<void> {
  state.value = { kind: 'loading' }
  try {
    state.value = { kind: 'ready', manifest: await loadDownloadManifest() }
  } catch (error) {
    state.value = { kind: 'error', reason: error instanceof Error ? error.message : String(error) }
  }
}

onMounted(load)
</script>
<style scoped>
.code-block { display: grid; gap: var(--space-1); margin-block: var(--space-2); }
</style>
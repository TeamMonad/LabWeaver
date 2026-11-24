<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>个人资料</h1>
      <p>账号信息来自组织登录系统；所属组织由平台管理员维护。</p>
    </header>

    <AsyncStateView :state="me" empty-text="没有个人资料。" @retry="load(true)">
      <template #success="{ data }">
        <section class="md-card lw-card" aria-labelledby="profile-account-title">
          <h2 id="profile-account-title">账号</h2>
          <dl class="profile-fields">
            <dt>用户名</dt><dd>{{ data.username || '—' }}</dd>
            <dt>姓名</dt><dd>{{ data.displayName || '—' }}</dd>
            <dt>邮箱</dt><dd>{{ data.email || '—' }}</dd>
            <dt>账号状态</dt><dd>{{ data.accountStatus ? ACCOUNT_STATUS_LABEL[data.accountStatus] : '—' }}</dd>
            <dt>平台角色</dt>
            <dd>
              <span v-if="data.roles.length === 0">无</span>
              <span v-for="role in data.roles" :key="role" class="lw-badge">{{ ROLE_LABEL[role] ?? role }}</span>
            </dd>
            <dt>用户标识</dt><dd><code class="lw-mono">{{ data.subject }}</code></dd>
            <dt>签发方</dt><dd><code class="lw-mono">{{ data.issuer }}</code></dd>
          </dl>
        </section>

        <section class="md-card lw-card" aria-labelledby="profile-orgs-title">
          <h2 id="profile-orgs-title">所属组织</h2>
          <p v-if="data.organizations.length === 0" class="lw-hint">你还不属于任何组织。</p>
          <ul v-else class="profile-orgs">
            <li v-for="organization in data.organizations" :key="organization.id">
              <strong>{{ organization.name }}</strong>
              <span class="lw-hint">{{ organization.kind === 'college' ? '学院' : '课题组 / 班级' }}</span>
              <span v-if="organization.member" class="lw-badge">成员</span>
              <span v-if="organization.admin" class="lw-badge">组织管理员</span>
            </li>
          </ul>
        </section>

        <section class="md-card lw-card" aria-labelledby="profile-consent-title">
          <h2 id="profile-consent-title">使用规范与个人信息说明</h2>
          <p v-if="!data.consent.terms && !data.consent.privacy" data-testid="profile-consent">尚未发布使用规范和个人信息说明，不需要同意。</p>
          <p v-else data-testid="profile-consent">
            {{ data.consent.accepted ? '已同意当前版本。' : '尚未同意当前版本。' }}
            <span v-if="data.consent.terms" class="lw-hint">使用规范第 {{ data.consent.terms }} 版</span>
            <span v-if="data.consent.privacy" class="lw-hint">个人信息说明第 {{ data.consent.privacy }} 版</span>
          </p>
        </section>
      </template>
    </AsyncStateView>
  </div>
</template>

<script setup lang="ts">
import { onMounted } from 'vue'
import type { AccountStatus } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import { useMe } from '@/composables/useAccount'

const ACCOUNT_STATUS_LABEL: Record<AccountStatus, string> = { active: '正常', disabled: '已停用', provisioning: '开通中' }
const ROLE_LABEL: Record<string, string> = { platform_admin: '平台管理员', teacher: '教师' }

const { me, load } = useMe()
onMounted(() => void load(true))
</script>

<style scoped>
.profile-fields {
  display: grid;
  grid-template-columns: max-content minmax(0, 1fr);
  gap: var(--space-2) var(--space-4);
  font: var(--md-sys-body-medium);
}

.profile-fields dt {
  color: var(--md-sys-color-on-surface-variant);
}

.profile-fields dd {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-1);
  margin: 0;
  min-width: 0;
}

.profile-orgs {
  display: grid;
  gap: var(--space-2);
  list-style: none;
}

.profile-orgs li {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
</style>

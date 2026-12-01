<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>账号</h1>
      <p>开通、导入、重置密码和停用平台账号。没有配置邮件或账号没有邮箱时，平台生成一次性临时密码，只在操作完成后向发起的管理员显示一次。</p>
    </header>

    <section v-if="result" class="md-card lw-card account-result" role="alert" aria-labelledby="account-result-title" data-testid="account-result">
      <h2 id="account-result-title">{{ result.title }}</h2>
      <OperationTracker v-if="result.statusUrl" :status-url="result.statusUrl" label="后台处理" @done="onResultDone" />
      <CsvResultsTable :rows="result.rows" title="逐行结果" :pending="Boolean(result.statusUrl)" />
      <div class="lw-actions">
        <button type="button" class="tonal-button small" :disabled="Boolean(result.statusUrl)" @click="result = null">
          {{ result.rows.some((row) => row.temporaryPassword) ? '我已保存，关闭' : '关闭' }}
        </button>
      </div>
    </section>

    <div class="account-forms">
      <section class="md-card lw-card" aria-labelledby="account-create-title">
        <h2 id="account-create-title">新建账号</h2>
        <form class="lw-form" @submit.prevent="create">
          <div class="lw-form-row">
            <label class="lw-field">
              <span class="lw-field-label">学号或工号</span>
              <input
                v-model.trim="form.username"
                class="text-input"
                maxlength="64"
                :aria-invalid="usernameTaken"
                data-testid="account-username"
              />
            </label>
            <label class="lw-field">
              <span class="lw-field-label">姓名</span>
              <input v-model.trim="form.displayName" class="text-input" maxlength="120" data-testid="account-display-name" />
            </label>
          </div>
          <!-- The username is the field at fault, so its explanation stays next to it. -->
          <DiagnosticBanner v-if="createFailure && usernameTaken" :diagnostic="createFailure" data-testid="account-username-taken" />
          <div class="lw-form-row">
            <label class="lw-field lw-field--wide">
              <span class="lw-field-label">邮箱（可选）</span>
              <input v-model.trim="form.email" class="text-input" type="email" maxlength="254" />
            </label>
            <label class="lw-field">
              <span class="lw-field-label">角色</span>
              <AppSelect v-model="form.role" aria-label="角色">
                <option value="student">学生</option>
                <option value="teacher">教师</option>
              </AppSelect>
            </label>
          </div>
          <p v-if="formError" class="lw-form-error" role="alert">{{ formError }}</p>
          <div class="lw-actions">
            <button type="submit" class="filled-button" :disabled="creating" data-testid="account-create">新建账号</button>
          </div>
          <DiagnosticBanner v-if="createFailure && !usernameTaken" :diagnostic="createFailure" data-testid="account-create-failure" />
        </form>
      </section>

      <section class="md-card lw-card" aria-labelledby="account-csv-title">
        <h2 id="account-csv-title">CSV 批量操作</h2>
        <div class="lw-tabs" role="tablist" aria-label="CSV 批量操作">
          <button type="button" role="tab" class="lw-tab" :class="{ active: csvMode === 'import' }" :aria-selected="csvMode === 'import'" @click="csvMode = 'import'">导入账号</button>
          <button type="button" role="tab" class="lw-tab" :class="{ active: csvMode === 'disable' }" :aria-selected="csvMode === 'disable'" data-testid="account-csv-disable-tab" @click="csvMode = 'disable'">批量停用</button>
        </div>
        <CsvTextInput
          v-model="csvText"
          :label="csvMode === 'import' ? '账号 CSV' : '要停用的用户名'"
          :hint="csvMode === 'import' ? '每行：username,displayName,email,role（role 为 student 或 teacher，邮箱可留空）。' : '每行一个 username。'"
          :placeholder="csvMode === 'import' ? '2024001,张三,zhangsan@example.edu,student' : '2024001'"
          testid="account-csv"
        />
        <div class="lw-actions">
          <button
            type="button"
            class="filled-button"
            :class="{ 'danger-button': csvMode === 'disable' }"
            :disabled="!csvText.trim() || csvSending"
            data-testid="account-csv-submit"
            @click="csvMode === 'import' ? submitCsv() : (confirmBatchDisable = true)"
          >
            {{ csvMode === 'import' ? '导入' : '批量停用' }}
          </button>
          <a class="lw-hint" href="/help/admin#csv_invalid" target="_blank" rel="noopener">CSV 格式说明</a>
        </div>
        <DiagnosticBanner v-if="csvFailure" :diagnostic="csvFailure" data-testid="account-csv-failure" />
      </section>
    </div>

    <section class="md-card lw-card" aria-labelledby="account-list-title">
      <h2 id="account-list-title">账号列表</h2>
      <form class="lw-form-row" role="search" aria-label="筛选账号" @submit.prevent="load">
        <label class="lw-field lw-field--wide">
          <span class="lw-field-label">搜索</span>
          <input v-model.trim="filters.q" class="text-input" placeholder="用户名、姓名或邮箱" data-testid="account-search" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">未登录天数（可选）</span>
          <input v-model.number="filters.inactiveDays" class="text-input" type="number" min="1" step="1" placeholder="例如 180" />
        </label>
        <button type="submit" class="tonal-button small">查询</button>
      </form>
      <AsyncStateView :state="accounts" empty-text="没有符合条件的账号。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="账号">
            <template #username="{ row }"><code class="lw-mono">{{ row.username }}</code></template>
            <template #email="{ row }">{{ row.email || '—' }}</template>
            <template #status="{ row }"><span class="lw-badge">{{ STATUS_LABEL[row.status as AccountStatus] }}</span></template>
            <template #teacher="{ row }">
              <span class="account-teacher">
                <span>{{ row.teacher ? '是' : '否' }}</span>
                <button
                  v-if="row.status === 'active' && !operations[row.id]"
                  type="button"
                  class="text-button small"
                  :data-testid="`account-teacher-${row.username}`"
                  @click="pending = { kind: 'teacher', account: row }"
                >
                  {{ row.teacher ? '取消教师' : '设为教师' }}
                </button>
              </span>
            </template>
            <template #lastLoginAt="{ row }">{{ row.lastLoginAt ? formatTimestamp(row.lastLoginAt) : '从未登录' }}</template>
            <template #retention="{ row }">
              <span v-if="row.disabledAt" class="account-retention">
                <span>{{ formatTimestamp(row.disabledAt) }} 停用</span>
                <span v-if="row.retainUntil" class="lw-hint">保留至 {{ formatTimestamp(row.retainUntil) }}</span>
              </span>
              <span v-else>—</span>
            </template>
            <template #actions="{ row }">
              <OperationTracker
                v-if="operations[row.id]"
                :status-url="operations[row.id].statusUrl"
                :label="operations[row.id].label"
                @done="(snapshot) => onAccountDone(row, snapshot)"
              />
              <span v-else class="lw-actions">
                <button v-if="row.status === 'active'" type="button" class="text-button small" @click="pending = { kind: 'reset', account: row }">重置密码</button>
                <button v-if="row.status === 'active'" type="button" class="text-button small error" :data-testid="`account-disable-${row.username}`" @click="pending = { kind: 'disable', account: row }">停用</button>
                <button v-if="row.status === 'disabled'" type="button" class="text-button small" @click="pending = { kind: 'enable', account: row }">启用</button>
              </span>
            </template>
          </DataTable>
          <div v-if="nextCursor" class="lw-load-more">
            <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">加载更多账号</button>
          </div>
        </template>
      </AsyncStateView>
      <p v-if="actionNotice" class="lw-hint" role="status" data-testid="account-action-notice">{{ actionNotice }}</p>
      <DiagnosticBanner v-if="actionFailure" :diagnostic="actionFailure" data-testid="account-action-failure" @retry="retryAction" />
    </section>

    <ConfirmDialog
      :open="Boolean(pending)"
      :title="pendingTitle"
      :description="pendingDescription"
      :confirm-text="pendingConfirmText"
      :severity="pending?.kind === 'disable' ? 'error' : 'warning'"
      @confirm="runPending"
      @cancel="pending = null"
    />
    <ConfirmDialog
      :open="confirmBatchDisable"
      title="批量停用 CSV 中的账号？"
      :description="`${DISABLE_IMPACT} 不存在或已停用的行会在结果中逐行说明。`"
      confirm-text="批量停用"
      severity="error"
      @confirm="submitCsv"
      @cancel="confirmBatchDisable = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref, shallowRef } from 'vue'
import {
  createAccount,
  disableAccount,
  disableAccounts,
  enableAccount,
  importAccounts,
  listAccounts,
  resetAccountPassword,
  updateAccount,
} from '@labweaver/client-sdk'
import type { Account, AccountRole, AccountStatus } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import CsvResultsTable from '@/components/supervisor/CsvResultsTable.vue'
import CsvTextInput from '@/components/supervisor/CsvTextInput.vue'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { accountResultRows, mergeAccountRows, type AccountResultRow } from '@/utils/accounts'
import { adminFailure } from '@/utils/adminDiagnostics'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, ifMatch } from '@/utils/format'
import type { StatusSnapshot } from '@/utils/statusUrl'

const STATUS_LABEL: Record<AccountStatus, string> = { active: '正常', disabled: '已停用', provisioning: '开通中' }
const DISABLE_IMPACT = '停用后账号立即不能登录，全部会话和个人访问令牌失效；该用户为唯一 owner 的项目中运行的资源会被停止，这些项目和账号保留 90 天后删除；该用户在其他项目中的成员资格会被移除。保留期内可以重新启用，但被移除的成员资格不会恢复。'
const TEACHER_EFFECT = '角色变化在该用户下一次登录时生效；已登录的页面在退出并重新登录之前保持原角色。'

const columns: DataTableColumn[] = [
  { key: 'username', title: '用户名' },
  { key: 'displayName', title: '姓名' },
  { key: 'email', title: '邮箱', truncate: true },
  { key: 'status', title: '状态' },
  { key: 'teacher', title: '教师' },
  { key: 'lastLoginAt', title: '最近登录' },
  { key: 'retention', title: '停用 / 保留' },
  { key: 'actions', title: '操作' },
]

type PendingAction = { kind: 'disable' | 'enable' | 'reset' | 'teacher'; account: Account }
interface ResultCard {
  title: string
  rows: AccountResultRow[]
  /** Background operation still completing the accepted rows. */
  statusUrl: string | null
}

const accounts = ref<AsyncState<Account[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const loadingMore = ref(false)
const filters = reactive<{ q: string; inactiveDays: number | '' }>({ q: '', inactiveDays: '' })
const form = reactive<{ username: string; displayName: string; email: string; role: AccountRole }>({ username: '', displayName: '', email: '', role: 'student' })
const formError = ref('')
const creating = ref(false)
const createFailure = ref<DiagnosticViewModel | null>(null)
const usernameTaken = computed(() => createFailure.value?.code === 'username_taken')
const csvMode = ref<'import' | 'disable'>('import')
const csvText = ref('')
const csvSending = ref(false)
const csvFailure = ref<DiagnosticViewModel | null>(null)
const confirmBatchDisable = ref(false)
const result = ref<ResultCard | null>(null)
const operations = reactive<Record<string, { label: string; statusUrl: string }>>({})
const pending = shallowRef<PendingAction | null>(null)
const actionFailure = ref<DiagnosticViewModel | null>(null)
/** The action its failure banner offers to run again (an enable refused while the disable is still ending sessions). */
const retryable = shallowRef<PendingAction | null>(null)
const actionNotice = ref('')
let seen = new Set<string>()
let generation = 0

/** Button and progress label of an account action; the teacher toggle names its direction. */
function actionLabel(action: PendingAction): string {
  switch (action.kind) {
    case 'disable':
      return '停用'
    case 'enable':
      return '启用'
    case 'reset':
      return '重置密码'
    case 'teacher':
      return action.account.teacher ? '取消教师' : '设为教师'
  }
}

const pendingConfirmText = computed(() => (pending.value ? actionLabel(pending.value) : ''))

const pendingTitle = computed(() => {
  const action = pending.value
  if (!action) return ''
  const who = `${action.account.displayName}（${action.account.username}）`
  switch (action.kind) {
    case 'disable':
      return `停用 ${who}？`
    case 'enable':
      return `启用 ${who}？`
    case 'reset':
      return `重置 ${who} 的密码？`
    case 'teacher':
      return action.account.teacher ? `取消 ${who} 的教师角色？` : `把 ${who} 设为教师？`
  }
})

const pendingDescription = computed(() => {
  switch (pending.value?.kind) {
    case 'disable':
      return DISABLE_IMPACT
    case 'enable':
      return '启用后该账号可以重新登录。停用时被移除的项目成员资格不会恢复，需要项目 owner 重新添加。'
    case 'reset':
      return '有邮件配置且账号有邮箱时，平台给本人发送设置密码的邮件；否则生成一次性临时密码，只在完成后显示一次。'
    case 'teacher':
      return pending.value.account.teacher
        ? `平台在身份系统中移除该账号的 teacher 角色。${TEACHER_EFFECT}`
        : `平台在身份系统中授予该账号 teacher 角色。${TEACHER_EFFECT}`
    default:
      return ''
  }
})

function readPage(cursor: string | undefined) {
  const query = {
    limit: 50,
    ...(filters.q ? { q: filters.q } : {}),
    ...(typeof filters.inactiveDays === 'number' && filters.inactiveDays > 0 ? { inactiveDays: filters.inactiveDays } : {}),
  }
  return readCursorPage((next) => listAccounts({ query: next ? { ...query, cursor: next } : query }), cursor, seen)
}

async function load() {
  const current = ++generation
  seen = new Set<string>()
  accounts.value = { kind: 'loading', message: '加载账号…' }
  try {
    const page = await readPage(undefined)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    accounts.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    if (current === generation) accounts.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'ACCOUNTS_LOAD_FAILED', '加载账号失败。') }
  }
}

async function loadMore() {
  const cursor = nextCursor.value
  const loaded = accounts.value
  if (!cursor || loaded.kind !== 'success') return
  const current = generation
  loadingMore.value = true
  try {
    const page = await readPage(cursor)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    accounts.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    if (current === generation) actionFailure.value = diagnosticFromError(error, 'ACCOUNTS_MORE_FAILED', '加载更多账号失败。')
  } finally {
    loadingMore.value = false
  }
}

/** Every action replaces the outcome of the previous one, so no earlier error stays on the page. */
function clearOutcome() {
  formError.value = ''
  createFailure.value = null
  csvFailure.value = null
  actionFailure.value = null
  retryable.value = null
  actionNotice.value = ''
}

async function create() {
  clearOutcome()
  if (!form.username || !form.displayName) {
    formError.value = '请填写学号或工号和姓名。'
    return
  }
  creating.value = true
  try {
    const username = form.username
    const response = await createAccount({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { username, displayName: form.displayName, email: form.email || null, role: form.role },
    })
    if (response.error) {
      createFailure.value = adminFailure(response.error, 'ACCOUNT_CREATE_FAILED', '新建账号失败。').diagnostic
      return
    }
    result.value = { title: `新建账号 ${username}`, rows: [{ row: 1, username, status: 'accepted' }], statusUrl: response.data.statusUrl }
    form.username = ''
    form.displayName = ''
    form.email = ''
    void load()
  } finally {
    creating.value = false
  }
}

async function submitCsv() {
  confirmBatchDisable.value = false
  clearOutcome()
  csvSending.value = true
  const mode = csvMode.value
  try {
    const send = mode === 'import' ? importAccounts : disableAccounts
    const response = await send({ headers: { 'Idempotency-Key': idempotencyKey() }, body: { csv: csvText.value } })
    if (response.error) {
      csvFailure.value = adminFailure(response.error, 'ACCOUNT_CSV_FAILED', mode === 'import' ? '导入账号失败。' : '批量停用失败。').diagnostic
      return
    }
    const rows: AccountResultRow[] = response.data.rows
    const background = rows.some((row) => row.status === 'accepted') ? response.data.statusUrl ?? null : null
    result.value = { title: mode === 'import' ? '导入账号' : '批量停用', rows, statusUrl: background }
    csvText.value = ''
    void load()
  } finally {
    csvSending.value = false
  }
}

function onResultDone(snapshot: StatusSnapshot) {
  const card = result.value
  if (!card) return
  const final = accountResultRows(snapshot.result)
  result.value = { ...card, rows: mergeAccountRows(card.rows, final), statusUrl: null }
  if (!snapshot.succeeded) actionFailure.value = diagnosticFromError(snapshot.result, 'ACCOUNT_OPERATION_FAILED', '后台处理没有完成。', false)
  void load()
}

async function runPending() {
  const action = pending.value
  pending.value = null
  if (!action) return
  clearOutcome()
  const label = actionLabel(action)
  if (action.kind === 'teacher') {
    await setTeacher(action.account, label)
    return
  }
  const request = { path: { id: action.account.id }, headers: { 'Idempotency-Key': idempotencyKey() } }
  const response = action.kind === 'disable'
    ? await disableAccount(request)
    : action.kind === 'enable'
      ? await enableAccount(request)
      : await resetAccountPassword(request)
  if (response.error) {
    if (action.kind === 'enable' && stillDisabling(response.error)) {
      actionFailure.value = makeDiagnostic('conflict', STILL_DISABLING, true, extractProblemDetails(response.error))
      actionFailure.value.nextStep = STILL_DISABLING_NEXT
      retryable.value = action
      return
    }
    actionFailure.value = adminFailure(response.error, 'ACCOUNT_ACTION_FAILED', `${label}失败。`).diagnostic
    return
  }
  operations[action.account.id] = { label, statusUrl: response.data.statusUrl }
}

const STILL_DISABLING = '账号仍在停用中，会话尚未全部结束，请稍后重试。'
const STILL_DISABLING_NEXT = '停用会先在身份系统中停用该用户并结束其全部会话；这一步完成后（通常不超过一分钟）点击“重试”即可启用。'

/** Supervisor's 409 for an enable that arrives before the pending disable has ended every session. */
function stillDisabling(error: unknown): boolean {
  const problem = extractProblemDetails(error)
  return problem?.status === 409 && problem.diagnosticCode === 'conflict'
    && typeof problem.detail === 'string' && problem.detail.startsWith('The account is still being disabled')
}

async function retryAction() {
  const action = retryable.value
  if (!action) return
  pending.value = action
  await runPending()
}

/** The answer is the updated account; Keycloak receives the realm role change in the background. */
async function setTeacher(account: Account, label: string) {
  const teacher = !account.teacher
  const response = await updateAccount({
    path: { id: account.id },
    headers: { 'Idempotency-Key': idempotencyKey(), 'If-Match': ifMatch(account.revision) },
    body: { teacher },
  })
  if (response.error) {
    actionFailure.value = adminFailure(response.error, 'ACCOUNT_UPDATE_FAILED', `${label}失败。`).diagnostic
    return
  }
  const updated = response.data
  const loaded = accounts.value
  if (loaded.kind === 'success') accounts.value = { kind: 'success', data: loaded.data.map((row) => (row.id === updated.id ? updated : row)) }
  actionNotice.value = `${updated.displayName}（${updated.username}）${updated.teacher ? '已设为教师' : '已取消教师角色'}。${TEACHER_EFFECT}`
}

/** A finished reset shows its one-time password; any rejected command shows why. */
function onAccountDone(account: Account, snapshot: StatusSnapshot) {
  const label = operations[account.id]?.label ?? ''
  delete operations[account.id]
  const rows = accountResultRows(snapshot.result)
  if (rows.some((row) => row.temporaryPassword || row.delivery || row.status === 'rejected')) {
    result.value = { title: `${label} ${account.username}`, rows: rows.map((row) => ({ ...row, row: row.row || 1 })), statusUrl: null }
  }
  if (!snapshot.succeeded) actionFailure.value = diagnosticFromError(snapshot.result, 'ACCOUNT_OPERATION_FAILED', `${label}没有完成。`, false)
  void load()
}

onMounted(load)
</script>

<style scoped>
.account-forms {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(360px, 1fr));
  gap: var(--space-4);
  align-items: start;
}

.account-result {
  border: 1px solid var(--md-sys-color-primary);
}

.account-retention {
  display: grid;
  gap: 2px;
}

.account-teacher {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
}
</style>

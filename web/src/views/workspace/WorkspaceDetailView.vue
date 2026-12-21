<template>
  <div class="lw-page ws-detail">
    <div class="back-links">
      <RouterLink v-if="fromAssignmentLink" class="back" :to="fromAssignmentLink" data-testid="ws-back-to-assignment">← 返回作业工作区</RouterLink>
      <RouterLink class="back" :to="{ path: '/workspaces', query: { projectId: queryProjectId } }">← 返回工作区列表</RouterLink>
    </div>
    <AsyncStateView :state="workspace" @retry="load">
      <template #success="{ data }">
        <header class="detail-header">
          <div>
            <h1>{{ data.name }}</h1>
            <p class="subtitle">
              <GcpStatusPill :state="data.status" :label="workspaceStateLabel(data.status)" size="sm" :tone="workspaceStatusTone(data.status)" data-testid="ws-state" />
              <span class="hint">版本 {{ data.revision }} · 成员 {{ data.resources.filter((binding) => !binding.shared).length }}</span>
            </p>
          </div>
          <button
            v-if="data.status === 'deleted'"
            type="button"
            class="outlined-button small"
            :disabled="releaseBusy || !!operation"
            data-testid="ws-refresh"
            @click="refreshDeleted"
          >
            刷新状态
          </button>
          <div v-else-if="canWrite" class="actions">
            <button type="button" class="tonal-button small" :disabled="busy || data.status !== 'stopped'" data-testid="ws-start" @click="act('start')">启动</button>
            <button type="button" class="tonal-button small" :disabled="busy || data.status !== 'ready'" data-testid="ws-stop" @click="act('stop')">停止</button>
            <button type="button" class="tonal-button small" :disabled="busy || data.status === 'deleted' || data.status === 'creating'" data-testid="ws-upgrade-open" @click="openUpgrade">升级模板…</button>
            <button type="button" class="outlined-button small danger-button" :disabled="busy || data.status === 'deleting' || data.status === 'deleted'" data-testid="ws-delete-open" @click="openDelete">删除…</button>
          </div>
        </header>

        <OperationTracker v-if="operation" :status-url="operation.statusUrl" :label="operation.label" @done="onDone" />
        <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
        <section v-if="failedResults.length > 0" class="md-card ws-failures" aria-label="操作失败明细" data-testid="ws-failure-details">
          <h2>操作失败明细</h2>
          <ul>
            <li v-for="item in failedResults" :key="item.logicalName" :data-testid="`ws-failure-${item.logicalName}`">
              <code>{{ item.logicalName }}</code>：{{ item.status }}<template v-if="item.diagnosticText"> — {{ item.diagnosticText }}</template>
            </li>
          </ul>
        </section>

        <section
          v-if="data.status === 'deleted'"
          class="md-card section-card"
          aria-labelledby="ws-retained-title"
        >
          <h2 id="ws-retained-title">
            项目共享卷
          </h2>
          <p
            v-if="releasedId"
            role="status"
          >
            共享卷 <code>{{ releasedId }}</code> 的释放操作已完成，该卷已释放，不再因保留而继续计费。
          </p>
          <template v-if="retainedBinding">
            <p role="status">
              <strong>共享卷尚未释放，可能继续计费。</strong>
              请先备份并确认无其他工作区占用，再在本页「释放共享卷…」输入完整 ID 释放。
            </p>
            <p
              v-if="releaseConflict"
              class="ws-form-error"
              role="alert"
              data-testid="ws-release-conflict"
            >
              {{ releaseConflict }}
            </p>
            <p>
              共享卷 ID：<code>{{ retainedBinding.resourceId }}</code>
              <CopyButton :text="retainedBinding.resourceId" label="复制 ID" aria-label="复制共享卷 ID" />
              <span v-if="retainedVolume"> · 状态：{{ resourceStateLabel(retainedVolume) }}</span>
            </p>
            <p
              v-if="!canWrite"
              class="hint"
            >
              仅有项目写权限的成员可以释放共享卷。
            </p>
            <div
              v-else-if="releasableId"
              class="actions"
            >
              <button
                type="button"
                class="outlined-button danger-button"
                :disabled="releaseBusy || !!operation"
                data-testid="ws-release-open"
                @click="openRelease"
              >
                释放共享卷…
              </button>
            </div>
            <template v-else-if="retainedMember?.resource && !['ready', 'failed'].includes(retainedMember.resource.status)">
              <p class="hint">
                当前共享卷状态：{{ resourceStateLabel(retainedMember.resource) }}。
                <template v-if="retainedMember.resource.status === 'deleting'">共享卷正在释放，稍后点「刷新状态」核对结果。</template>
                <template v-else>仅运行中或失败的共享卷可释放，请稍后点「刷新状态」。</template>
              </p>
              <div class="actions">
                <button
                  type="button"
                  class="outlined-button small"
                  :disabled="releaseBusy || !!operation"
                  data-testid="ws-release-refresh"
                  @click="refreshDeleted"
                >
                  刷新状态
                </button>
              </div>
            </template>
            <template v-else>
              <p class="hint">未能核实共享卷状态，暂时不能释放。请点「刷新状态」重试；核实前不要到「资源」页直接删除该卷。</p>
              <div class="actions">
                <button
                  type="button"
                  class="outlined-button small"
                  :disabled="releaseBusy || !!operation"
                  data-testid="ws-release-refresh"
                  @click="refreshDeleted"
                >
                  刷新状态
                </button>
              </div>
            </template>
          </template>
          <p v-else-if="!releasedId">
            此工作区已无保留的项目共享卷绑定。
          </p>
        </section>

        <section class="md-card section-card" aria-labelledby="ws-members-title">
          <h2 id="ws-members-title">成员机器</h2>
          <p class="hint">
            {{ data.status === 'deleted' ? '下方显示历史绑定和资源状态。' : '容器就绪后可打开终端。' }}
            /workspace 由同一项目和集群共享，project-work 是共享卷，不是额外的机器。
          </p>
          <AsyncStateView :state="members" empty-text="这个工作区还没有成员机器。" @retry="loadMembers">
            <template #success="{ data: rows }">
              <DataTable :columns="memberColumns" :rows="rows" aria-label="成员机器">
                <template #machine="{ row }">
                  <span class="member-name">
                    <code>{{ row.binding.logicalName }}</code>
                    <span class="hint">{{ resourceKindLabel(row.resource?.kind ?? '') }}</span>
                    <span
                      v-if="row.desktop"
                      class="hint"
                    >{{ row.desktop }}</span>
                  </span>
                  <RouterLink v-if="row.resource?.kind === 'vm'" class="hint" :to="vmLink(row.resource)" @click.stop>打开 VM 详情</RouterLink>
                  <CopyButton
                    v-if="canWrite && (row.resource?.kind === 'container' || row.resource?.kind === 'vm') && row.resource.status === 'ready'"
                    :text="`lw ssh-config ${row.resource.resourceId}`"
                    label="复制 SSH 配置命令"
                    aria-label="复制生成 VS Code Remote-SSH 配置的命令"
                    @click.stop
                  />
                </template>
                <template #status="{ row }">
                  <GcpStatusPill v-if="row.resource" :state="row.resource.status" :label="resourceStateLabel(row.resource)" size="sm" />
                  <span v-else class="hint" data-testid="ws-member-unreadable">{{ row.readError ?? '未读取' }}</span>
                </template>
                <template #ips="{ row }"><code>{{ memberIpLabels(row.resource) }}</code></template>
                <template #shared="{ row }">{{ row.binding.shared ? '共享' : '独立' }}</template>
                <template #deletePolicy="{ row }">{{ row.binding.deletePolicy === 'delete' ? '随工作区删除' : '保留' }}</template>
                <template #actions="{ row }">
                  <span class="row-actions">
                    <template v-if="canWrite && data.status !== 'deleted'">
                      <template v-if="row.resource?.kind === 'container' || row.resource?.kind === 'vm'">
                        <button v-if="row.resource.status === 'stopped'" type="button" class="text-button small" :disabled="busy" :data-testid="`ws-member-start-${row.binding.logicalName}`" @click="memberAction('start', row)">启动</button>
                        <button v-if="row.resource.status === 'ready'" type="button" class="text-button small" :disabled="busy" :data-testid="`ws-member-stop-${row.binding.logicalName}`" @click="memberAction('stop', row)">停止</button>
                      </template>
                      <ResourceExport
                        v-if="canMutate(role) && data.projectId === activeProject && row.resource && row.resource.resourceId === row.binding.resourceId && row.resource.clusterId === data.clusterId"
                        :key="row.binding.resourceId"
                        :project-id="data.projectId"
                        :resource="row.resource"
                        :name="row.binding.logicalName"
                        :workspace-id="data.id"
                        :disabled="busy || !!operation || !['ready', 'stopped'].includes(data.status)"
                        @refresh="load(true)"
                      />
                      <button v-if="row.resource?.kind === 'container' && row.resource.status === 'ready'" type="button" class="text-button small" :disabled="busy" :data-testid="`ws-terminal-${row.binding.logicalName}`" @click="terminalMember = row">打开终端</button>
                      <button v-if="row.resource?.kind === 'task'" type="button" class="text-button small" :disabled="busy" :data-testid="`ws-member-cancel-${row.binding.logicalName}`" @click="memberAction('cancel', row)">取消</button>
                      <button
                        v-if="row.desktop && row.resource.status === 'ready'"
                        type="button"
                        class="text-button small"
                        :disabled="busy || !!operation"
                        :data-testid="`ws-member-desktop-${row.binding.logicalName}`"
                        @click="desktopId = row.resource.resourceId"
                      >
                        桌面
                      </button>
                    </template>
                    <span
                      v-else
                      class="hint"
                    >{{ canWrite ? '工作区已删除' : 'viewer 不能操作' }}</span>
                  </span>
                </template>
              </DataTable>
            </template>
          </AsyncStateView>
        </section>

        <section
          v-if="data.status !== 'deleted'"
          class="md-card section-card pi-section"
          aria-labelledby="ws-pi-title"
        >
          <h2 id="ws-pi-title">
            原生 pi
          </h2>
          <DiagnosticBanner
            v-if="accountDisabled"
            :diagnostic="accountDisabled"
          />
          <p
            v-else-if="data.piEnabled === false"
            class="hint"
          >
            此工作区已禁用原生 pi。课程作业是否允许使用 pi 由教师发布作业时决定。
          </p>
          <p
            v-else-if="!data.piEnabled"
            class="hint"
          >
            平台未提供此工作区的 pi 使用策略，暂时无法使用。请联系管理员。
          </p>
          <WorkspacePiSessions
            v-else
            :key="`${data.id}:${canWrite}`"
            :workspace-id="data.id"
            :project-id="data.projectId"
            :writable="canWrite"
            :ready="data.status === 'ready'"
            :workspace-busy="busy || !!operation"
          />
        </section>

        <section class="md-card section-card" aria-labelledby="ws-facts-title">
          <h2 id="ws-facts-title">工作区信息</h2>
          <dl class="facts">
            <div><dt>工作区 ID</dt><dd><code>{{ data.id }}</code></dd></div>
            <div><dt>模板</dt><dd>{{ workspaceTemplateLabel(data, templateVersions) }}</dd></div>
            <div><dt>共享目录存储</dt><dd>{{ workspaceBackingLabel(data.sharedDirectoryBacking) }}</dd></div>
            <div><dt>创建时间</dt><dd>{{ formatTimestamp(data.createdAt) }}</dd></div>
          </dl>
          <div v-if="data.sshEndpoints.length > 0" class="ssh-endpoints">
            <h3>SSH 端点</h3>
            <ul>
              <li v-for="endpoint in data.sshEndpoints" :key="`${endpoint.name}:${endpoint.port}`">
                <code>{{ endpoint.name }}</code> · {{ endpoint.user }}@{{ endpoint.host }}:{{ endpoint.port }}
              </li>
            </ul>
          </div>
        </section>
      </template>
    </AsyncStateView>

    <FormDialog :open="upgradeOpen" title="升级工作区模板" :busy="upgradeBusy" data-testid="ws-upgrade-dialog" @close="upgradeOpen = false">
      <label class="ws-field">
        <span class="ws-field-label">目标模板版本</span>
        <select v-model="upgradeTarget" class="text-input" name="upgradeTarget" :disabled="upgradeBusy" aria-label="目标模板版本" data-testid="ws-upgrade-target" @change="preview = null; previewDiagnostic = null">
          <option value="">选择模板版本…</option>
          <option v-for="version in templateVersions" :key="version.id" :value="version.id">
            {{ templateVersionLabel(version) }} · {{ templateVisibilityLabel(version.visibility) }}
          </option>
        </select>
      </label>
      <DiagnosticBanner v-if="previewDiagnostic" :diagnostic="previewDiagnostic" :retryable="false" />
      <div class="ws-form-actions">
        <button type="button" class="text-button" @click="upgradeOpen = false">取消</button>
        <button type="button" class="tonal-button" :disabled="!upgradeTarget || upgradeBusy || !!preview" data-testid="ws-upgrade-preview" @click="runPreview">预览变更</button>
        <button v-if="preview" type="button" class="filled-button" :disabled="upgradeBusy" data-testid="ws-upgrade-confirm" @click="runUpgrade">确认升级</button>
      </div>
      <section v-if="preview" class="ws-preview" aria-label="升级变更预览" data-testid="ws-upgrade-preview-body">
        <p class="hint">预览在 {{ formatTimestamp(preview.expiresAt) }} 过期；过期后需要重新预览。</p>
        <DataTable :columns="changeColumns" :rows="preview.changes" aria-label="升级变更">
          <template #action="{ row }">{{ upgradeActionLabel(row.action) }}</template>
          <template #restartRequired="{ row }">{{ row.restartRequired ? '需要重启' : '不需要' }}</template>
          <template #deletesResource="{ row }">{{ row.deletesResource ? '会删除机器' : '保留' }}</template>
        </DataTable>
        <p v-if="preview.changes.length === 0" class="hint">没有需要变更的机器。</p>
      </section>
    </FormDialog>

    <FormDialog :open="deleteOpen" title="删除工作区" :busy="deleteBusy" data-testid="ws-delete-dialog" @close="deleteOpen = false">
      <p>删除工作区不可恢复。请先备份，再确认删除。</p>
      <div v-if="retainedBindings.length > 0" data-testid="ws-delete-retained">
        <p>以下资源按模板策略保留，不会随工作区删除，仍可能继续计费：</p>
        <ul>
          <li v-for="binding in retainedBindings" :key="`${binding.logicalName}:${binding.resourceId}`">
            <code>{{ binding.logicalName }}</code> · <code>{{ binding.resourceId }}</code>
            <template v-if="binding.shared && binding.logicalName === 'project-work'"> — 项目共享卷，删除工作区不会自动释放</template>
          </li>
        </ul>
        <p v-if="retainedBinding">
          删除完成后请留在本页，在「项目共享卷」区点「释放共享卷…」并输入完整共享卷 ID 才能释放；不要到「资源」页直接删除该卷。
          释放共享卷会永久删除共享的 <code>/workspace</code> 文件，请先备份，并确认其他工作区不再占用。
        </p>
      </div>
      <p v-else>按模板策略保留的资源和项目共享卷不会自动删除，仍可能计费。</p>
      <label class="ws-field">
        <span class="ws-field-label">输入工作区名称以确认</span>
        <input v-model.trim="deleteConfirmName" class="text-input" :placeholder="workspaceName ?? ''" data-testid="ws-delete-name" />
        <span v-if="deleteMismatch" class="ws-form-error" data-testid="ws-delete-mismatch">{{ deleteMismatch }}</span>
      </label>
      <DiagnosticBanner v-if="deleteDiagnostic" :diagnostic="deleteDiagnostic" />
      <div class="ws-form-actions">
        <button type="button" class="text-button" @click="deleteOpen = false">取消</button>
        <button type="button" class="filled-button danger-button" :disabled="deleteBusy || !!deleteMismatch || !workspaceName" data-testid="ws-delete-confirm" @click="runDelete">删除</button>
      </div>
    </FormDialog>

    <FormDialog
      v-if="releaseTarget && releaseTarget === releasableId"
      open
      title="永久释放项目共享卷？"
      :busy="releaseBusy"
      @close="releaseTarget = null"
    >
      <p>
        此操作会永久删除项目共享的 <code>/workspace</code> 中所有文件，<strong>数据不可恢复</strong>。
        请先备份，并确认其他成员和工作区不再需要这些数据。
      </p>
      <label :for="releaseField">
        输入共享卷 ID 以确认：<code>{{ releaseTarget }}</code>
      </label>
      <input
        :id="releaseField"
        v-model.trim="releaseConfirm"
        type="text"
        class="text-input"
        :disabled="releaseBusy"
        :aria-invalid="!!releaseConfirm && releaseConfirm !== releaseTarget"
        :aria-describedby="releaseConfirm && releaseConfirm !== releaseTarget ? `${releaseField}-error` : undefined"
        data-testid="ws-release-id"
      >
      <p
        v-if="releaseConfirm && releaseConfirm !== releaseTarget"
        :id="`${releaseField}-error`"
        class="ws-form-error"
        role="alert"
      >
        共享卷 ID 不一致，请核对后重新输入。
      </p>
      <template #actions>
        <button
          type="button"
          class="text-button"
          :disabled="releaseBusy"
          @click="releaseTarget = null"
        >
          取消
        </button>
        <button
          type="button"
          class="filled-button danger-button"
          :disabled="releaseBusy || releaseConfirm !== releaseTarget"
          data-testid="ws-release-confirm"
          @click="releaseVolume"
        >
          {{ releaseBusy ? '正在提交…' : '确认永久释放' }}
        </button>
      </template>
    </FormDialog>

    <FormDialog
      v-if="terminalMember?.resource && canWrite"
      open
      size="wide"
      persistent
      :title="`终端 · ${terminalMember.binding.logicalName}`"
      @close="terminalMember = null"
    >
      <WorkspaceTerminal :resource-id="terminalMember.resource.resourceId" />
      <template #actions>
        <button type="button" class="text-button" @click="terminalMember = null">断开并关闭</button>
      </template>
    </FormDialog>
    <FormDialog
      v-if="desktopMember?.resource"
      open
      size="wide"
      persistent
      :title="`桌面 · ${desktopMember.binding.logicalName}`"
      data-testid="ws-desktop-dialog"
      @close="desktopId = null"
    >
      <p class="hint">
        点「打开 VNC」连接此容器的图形桌面。断开连接不会停止容器或释放桌面内存。
      </p>
      <VmConsolePanel
        :key="desktopMember.resource.resourceId"
        :resource-id="desktopMember.resource.resourceId"
        kind="vnc"
        :can-open="true"
        disabled-reason=""
      />
      <template #actions>
        <button
          type="button"
          class="text-button"
          @click="desktopId = null"
        >
          断开并关闭
        </button>
      </template>
    </FormDialog>
  </div>
</template>
<script setup lang="ts">
import { computed, ref, useId, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import {
  cancelWorkspaceTask,
  deleteWorkspace,
  deleteWorkspaceResource,
  getResource,
  getWorkspace,
  listTemplates,
  previewWorkspaceUpgrade,
  startWorkspace,
  startWorkspaceResource,
  stopWorkspace,
  stopWorkspaceResource,
  upgradeWorkspace,
} from '@labweaver/client-sdk'
import type { Resource, ResourceResult, TemplateVersion, UpgradePreview, Workspace } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import ResourceExport from '@/components/resources/ResourceExport.vue'
import WorkspacePiSessions from './WorkspacePiSessions.vue'
import WorkspaceTerminal from './WorkspaceTerminal.vue'
import VmConsolePanel from '@/components/resources/VmConsolePanel.vue'
import { accountDisabled } from '@/api/accountDisabled'
import { sessionEpoch } from '@/api/session'
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import { canMutate, canOperate } from '@/utils/projectAccess'
import { parseStatusUrl, type StatusSnapshot } from '@/utils/statusUrl'
import {
  availableToProject,
  groupTemplates,
  memberIpLabels,
  resourceKindLabel,
  resourceStateLabel,
  templateVersionLabel,
  templateVisibilityLabel,
  upgradeActionLabel,
  workspaceBackingLabel,
  workspaceNameMismatch,
  workspaceStateLabel,
  workspaceStatusTone,
  workspaceTemplateLabel,
  workspaceTransitional,
} from '@/utils/workspace'
interface MemberRow {
  binding: Workspace['resources'][number]
  resource: Resource | null
  desktop?: string
  readError?: string
}
interface FailedResult {
  logicalName: string
  status: string
  diagnosticText: string
}
const route = useRoute()
const router = useRouter()
const projects = useProjects()
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
const canWrite = computed(() => canOperate(role.value) && !accountDisabled.value)
const workspaceId = computed(() => String(route.params.workspaceId ?? ''))
const queryProjectId = computed(() => (typeof route.query.projectId === 'string' ? route.query.projectId : projects.selectedProjectId))
const fromAssignmentLink = computed(() => {
  const experimentId = typeof route.query.fromExperiment === 'string' ? route.query.fromExperiment : ''
  const assignmentId = typeof route.query.fromAssignment === 'string' ? route.query.fromAssignment : ''
  return experimentId && assignmentId ? `/experiments/experiments/${encodeURIComponent(experimentId)}/assignments/${encodeURIComponent(assignmentId)}` : null
})
const activeProject = computed(() => projects.selectedProject?.id === queryProjectId.value
  && projects.selectedProjectId === queryProjectId.value ? queryProjectId.value : null)
const workspace = ref<AsyncState<Workspace>>({ kind: 'idle' })
const members = ref<AsyncState<MemberRow[]>>({ kind: 'idle' })
const templateVersions = ref<TemplateVersion[]>([])
const busy = ref(false)
const operation = ref<{ statusUrl: string; label: string; release?: { resourceId: string; operationId: string } } | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const failedResults = ref<FailedResult[]>([])
const upgradeOpen = ref(false)
const upgradeBusy = ref(false)
const upgradeTarget = ref('')
const preview = ref<UpgradePreview | null>(null)
const previewDiagnostic = ref<DiagnosticViewModel | null>(null)
const deleteOpen = ref(false)
const deleteBusy = ref(false)
const deleteConfirmName = ref('')
const deleteDiagnostic = ref<DiagnosticViewModel | null>(null)
const releaseField = useId()
const releaseTarget = ref<string | null>(null)
const releaseConfirm = ref('')
const releaseBusy = ref(false)
const releasedId = ref<string | null>(null)
const releaseConflict = ref<string | null>(null)
const retainedBindings = computed(() => workspace.value.kind === 'success'
  ? workspace.value.data.resources.filter((binding) => binding.deletePolicy === 'retain')
  : [])
const retainedBinding = computed(() => workspace.value.kind === 'success'
  ? workspace.value.data.resources.find((binding) => binding.shared && binding.deletePolicy === 'retain' && binding.logicalName === 'project-work')
  : undefined)
const retainedMember = computed(() => {
  const binding = retainedBinding.value
  if (!binding || members.value.kind !== 'success') return null
  return members.value.data.find((row) => row.binding.resourceId === binding.resourceId) ?? null
})
const retainedVolume = computed(() => {
  const binding = retainedBinding.value
  if (!binding || workspace.value.kind !== 'success' || members.value.kind !== 'success') return null
  const current = workspace.value.data
  if (current.status !== 'deleted' || current.projectId !== activeProject.value || current.id !== workspaceId.value) return null
  const resource = members.value.data.find((row) => row.binding.resourceId === binding.resourceId)?.resource
  // The original owner may be another historical workspace sharing this project directory.
  if (!resource || resource.kind !== 'volume' || resource.resourceId !== binding.resourceId
    || resource.projectId !== current.projectId || resource.clusterId !== current.clusterId
    || resource.owner.ownerService !== 'workspace' || resource.owner.projectId !== current.projectId) return null
  const spec = resource.spec
  return spec && typeof spec === 'object' && !Array.isArray(spec) && spec.shared === true && spec.private === false
    ? resource : null
})
const releasableId = computed(() => {
  const volume = retainedVolume.value
  if (!canWrite.value || !volume || volume.resourceId === releasedId.value) return null
  return volume.status === 'ready' || volume.status === 'failed' ? volume.resourceId : null
})
watch(releasableId, (id) => {
  if (id !== releaseTarget.value) releaseTarget.value = null
})
const terminalMember = ref<MemberRow | null>(null)
const desktopId = ref<string | null>(null)
const desktopMember = computed(() => {
  if (!desktopId.value || !canWrite.value || workspace.value.kind !== 'success' || workspace.value.data.status === 'deleted' || members.value.kind !== 'success') return null
  return members.value.data.find((row) => row.desktop && row.resource?.status === 'ready' && row.resource.resourceId === desktopId.value)
})
watch(desktopMember, (row) => {
  if (!row) desktopId.value = null
})
const workspaceName = computed(() => (workspace.value.kind === 'success' ? workspace.value.data.name : null))
const deleteMismatch = computed(() => (workspaceName.value ? workspaceNameMismatch(workspaceName.value, deleteConfirmName.value) : null))
const memberColumns: DataTableColumn[] = [
  { key: 'machine', title: '机器' },
  { key: 'status', title: '状态' },
  { key: 'ips', title: 'IP' },
  { key: 'shared', title: '共享目录' },
  { key: 'deletePolicy', title: '删除策略' },
  { key: 'actions', title: '操作' },
]
const changeColumns: DataTableColumn[] = [
  { key: 'logicalName', title: '机器' },
  { key: 'action', title: '变更' },
  { key: 'restartRequired', title: '重启' },
  { key: 'deletesResource', title: '机器数据' },
]
const transitional = computed(() => {
  if (workspace.value.kind === 'success' && workspaceTransitional(workspace.value.data)) return true
  return members.value.kind === 'success' && members.value.data.some((row) => row.resource && ['creating', 'deleting'].includes(row.resource.status))
})
useVisiblePolling(() => load(true), transitional, 5_000, 15_000)

function vmLink(resource: Resource) {
  return { path: `/resources/vms/${resource.resourceId}`, query: { projectId: resource.projectId } }
}
let scope = 0
async function load(quiet = false) {
  const id = workspaceId.value
  const project = activeProject.value
  const current = scope
  if (!id || !project) return
  if (workspace.value.kind !== 'success' || !quiet) {
    workspace.value = { kind: 'loading', message: '加载工作区…' }
    members.value = { kind: 'loading', message: '加载成员机器…' }
  }
  const result = await getWorkspace({ path: { id } })
  if (current !== scope) return
  if (result.error) {
    workspace.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'WORKSPACE_READ_FAILED', '读取工作区失败。') }
    return
  }
  if (result.data.projectId !== project || result.data.id !== id) {
    workspace.value = { kind: 'blocked', diagnostic: makeDiagnostic('WORKSPACE_PROJECT_MISMATCH', '工作区与当前项目不匹配。请返回列表重新选择工作区。') }
    return
  }
  workspace.value = { kind: 'success', data: result.data }
  if (!quiet && result.data.templateVersionId) void loadTemplateOptions()
  await loadMembers(true)
}
async function loadMembers(quiet = false) {
  const current = workspace.value
  if (current.kind !== 'success') return
  if (!quiet) members.value = { kind: 'loading', message: '加载成员机器…' }
  const bindings = current.data.resources
  if (bindings.length === 0) {
    members.value = { kind: 'empty' }
    return
  }
  const rows = await Promise.all(bindings.map(async (binding): Promise<MemberRow> => {
    try {
      const result = await getResource({ path: { id: binding.resourceId } })
      if (result.error) {
        const code = extractProblemDetails(result.error)?.diagnosticCode
        return { binding, resource: null, readError: code ? `读取失败（${code}）` : '读取失败' }
      }
      const resource = result.data
      const spec = resource.spec
      if (resource.kind === 'container' && spec && typeof spec === 'object' && !Array.isArray(spec) && spec.desktop === true) {
        const profile = spec.profile
        const desktop = typeof spec.desktopBaseMemory === 'string' && profile && typeof profile === 'object' && 'memory' in profile && typeof profile.memory === 'string'
          ? `基础内存 ${spec.desktopBaseMemory} + 桌面 1 GiB · 总内存 ${profile.memory}`
          : '已启用图形桌面'
        return { binding, resource, desktop }
      }
      return { binding, resource }
    } catch {
      return { binding, resource: null, readError: '读取失败' }
    }
  }))
  if (workspace.value !== current) return
  members.value = { kind: 'success', data: rows }
}
async function loadTemplateOptions() {
  if (workspace.value.kind !== 'success') return
  const project = workspace.value.data.projectId
  try {
    const result = await collectCursorPages((cursor) => listTemplates({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    templateVersions.value = groupTemplates(result.items.filter((item) => availableToProject(item, project))).flatMap((group) => group.versions)
  } catch (error) {
    previewDiagnostic.value = diagnosticFromError(error, 'WORKSPACE_TEMPLATE_OPTIONS_FAILED', '加载模板失败，升级时可能缺少目标版本。')
  }
}
function track(result: { data: { statusUrl: string } }, label: string) {
  operation.value = { statusUrl: result.data.statusUrl, label }
}
async function act(action: 'start' | 'stop') {
  busy.value = true
  actionDiagnostic.value = null
  failedResults.value = []
  try {
    const send = action === 'start' ? startWorkspace : stopWorkspace
    const result = await send({ path: { id: workspaceId.value }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = adminFailure(result.error, 'WORKSPACE_ACTION_FAILED', action === 'start' ? '启动工作区失败。' : '停止工作区失败。').diagnostic
      return
    }
    track(result, action === 'start' ? '启动' : '停止')
    void load(true)
  } finally {
    busy.value = false
  }
}
async function memberAction(action: 'start' | 'stop' | 'cancel', row: MemberRow) {
  if (!row.resource) return
  busy.value = true
  actionDiagnostic.value = null
  failedResults.value = []
  try {
    const send = action === 'start' ? startWorkspaceResource : action === 'stop' ? stopWorkspaceResource : cancelWorkspaceTask
    const label = action === 'start' ? '启动' : action === 'stop' ? '停止' : '取消'
    const result = await send({ path: { id: workspaceId.value, resourceId: row.binding.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = adminFailure(result.error, 'WORKSPACE_MEMBER_ACTION_FAILED', `${label}成员机器「${row.binding.logicalName}」失败。`).diagnostic
      return
    }
    track(result, `${label}「${row.binding.logicalName}」`)
    void load(true)
  } finally {
    busy.value = false
  }
}
function openUpgrade() {
  upgradeTarget.value = ''
  preview.value = null
  previewDiagnostic.value = null
  upgradeOpen.value = true
  void loadTemplateOptions()
}
async function runPreview() {
  const current = workspace.value
  if (current.kind !== 'success' || !upgradeTarget.value) return
  upgradeBusy.value = true
  previewDiagnostic.value = null
  try {
    const result = await previewWorkspaceUpgrade({
      path: { id: workspaceId.value },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { targetTemplateVersionId: upgradeTarget.value, expectedRevision: current.data.revision },
    })
    if (result.error) {
      previewDiagnostic.value = adminFailure(result.error, 'WORKSPACE_UPGRADE_PREVIEW_FAILED', '生成升级预览失败。').diagnostic
      return
    }
    preview.value = result.data
  } finally {
    upgradeBusy.value = false
  }
}
async function runUpgrade() {
  const current = workspace.value
  const plan = preview.value
  if (current.kind !== 'success' || !plan) return
  upgradeBusy.value = true
  actionDiagnostic.value = null
  failedResults.value = []
  try {
    const result = await upgradeWorkspace({
      path: { id: workspaceId.value },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { previewId: plan.previewId, expectedRevision: current.data.revision },
    })
    if (result.error) {
      preview.value = null
      previewDiagnostic.value = adminFailure(result.error, 'WORKSPACE_UPGRADE_FAILED', '升级工作区失败，请重新预览。').diagnostic
      return
    }
    upgradeOpen.value = false
    preview.value = null
    track(result, '升级')
    void load(true)
  } finally {
    upgradeBusy.value = false
  }
}
function openDelete() {
  deleteConfirmName.value = ''
  deleteDiagnostic.value = null
  deleteOpen.value = true
}
async function runDelete() {
  const name = workspaceName.value
  if (!name || workspaceNameMismatch(name, deleteConfirmName.value)) return
  deleteBusy.value = true
  actionDiagnostic.value = null
  failedResults.value = []
  try {
    const result = await deleteWorkspace({
      path: { id: workspaceId.value },
      query: { confirmName: name },
      headers: { 'Idempotency-Key': idempotencyKey() },
    })
    if (result.error) {
      deleteDiagnostic.value = adminFailure(result.error, 'WORKSPACE_DELETE_FAILED', '删除工作区失败。').diagnostic
      return
    }
    deleteOpen.value = false
    track(result, '删除')
  } finally {
    deleteBusy.value = false
  }
}
function refreshDeleted() {
  actionDiagnostic.value = null
  releaseConflict.value = null
  failedResults.value = []
  void load()
}
function openRelease() {
  releaseConflict.value = null
  releaseConfirm.value = ''
  releaseTarget.value = releasableId.value
}
async function releaseVolume() {
  const resourceId = releaseTarget.value
  if (!resourceId || resourceId !== releasableId.value || releaseConfirm.value !== resourceId || releaseBusy.value || operation.value) return
  const current = scope
  const id = workspaceId.value
  releaseBusy.value = true
  actionDiagnostic.value = null
  failedResults.value = []
  try {
    const result = await deleteWorkspaceResource({
      path: { id, resourceId },
      headers: { 'Idempotency-Key': idempotencyKey() },
    })
    if (current !== scope) return
    if (result.error) throw result.error
    const { statusUrl, workspaceId: acceptedId, operationId } = result.data
    const target = parseStatusUrl(statusUrl)
    if (acceptedId !== id || target?.kind !== 'workspace-operation' || target.id !== operationId) {
      actionDiagnostic.value = makeDiagnostic('WORKSPACE_RELEASE_UNCONFIRMED', '无法核对释放操作。请刷新状态，不要重复提交。')
      return
    }
    releaseConflict.value = null
    operation.value = { label: '释放共享卷', statusUrl, release: { resourceId, operationId } }
  } catch (cause) {
    if (current !== scope) return
    const problem = extractProblemDetails(cause)
    const diagnostic = diagnosticFromError(cause, 'WORKSPACE_VOLUME_RELEASE_FAILED', '无法确认共享卷释放结果，请先刷新状态。', false)
    if (problem?.status === 409) {
      diagnostic.message = '共享卷可能仍被其他工作区占用，或正在释放。请核对项目中其他工作区的状态。'
      diagnostic.nextStep = '请与项目成员确认，待不再占用后刷新状态，再决定是否释放。'
      releaseConflict.value = '共享卷可能仍被其他工作区占用，或正在释放，尚未释放。确认不再占用后点「刷新状态」再试，不要反复提交。'
    }
    diagnostic.retryable = false
    actionDiagnostic.value = diagnostic
  } finally {
    if (current === scope) {
      releaseBusy.value = false
      releaseTarget.value = null
    }
  }
}
function onDone(snapshot: StatusSnapshot) {
  const label = operation.value?.label ?? '操作'
  const release = operation.value?.release
  operation.value = null
  if (release) {
    const result = snapshot.result as { workspaceId: string; operationId: string }
    if (result.workspaceId !== workspaceId.value || result.operationId !== release.operationId) {
      actionDiagnostic.value = makeDiagnostic('WORKSPACE_RELEASE_UNCONFIRMED', '释放操作结果与当前工作区不匹配。请刷新状态，不要重复提交。')
      return
    }
    if (snapshot.succeeded) releasedId.value = release.resourceId
  }
  if (!snapshot.succeeded) {
    actionDiagnostic.value = diagnosticFromError(snapshot.result, 'WORKSPACE_OPERATION_FAILED', `${label}未完成。`, false)
    const results = (snapshot.result as { results?: ResourceResult[] } | null | undefined)?.results ?? []
    failedResults.value = results
      .filter((item) => item.status === 'failed')
      .map((item) => ({ logicalName: item.logicalName, status: item.status, diagnosticText: diagnosticTextOf(item.diagnostic) }))
  }
  if (label === '删除' && snapshot.succeeded && !retainedBinding.value) {
    void router.push({ path: '/workspaces', query: { projectId: queryProjectId.value ?? undefined } })
    return
  }
  void load(true)
}
function diagnosticTextOf(diagnostic: ResourceResult['diagnostic']): string {
  if (typeof diagnostic === 'string') return diagnostic
  if (diagnostic && typeof diagnostic === 'object') {
    const record = diagnostic as Record<string, unknown>
    const detail = record.detail ?? record.message
    if (typeof detail === 'string') return detail
  }
  return ''
}
watch([workspaceId, activeProject, sessionEpoch], () => {
  scope += 1
  releaseTarget.value = null
  releaseBusy.value = false
  releasedId.value = null
  releaseConflict.value = null
  workspace.value = { kind: 'idle' }
  upgradeOpen.value = false
  deleteOpen.value = false
  templateVersions.value = []
  actionDiagnostic.value = null
  members.value = { kind: 'idle' }
  terminalMember.value = null
  desktopId.value = null
  operation.value = null
  failedResults.value = []
  void load()
}, { immediate: true })
</script>
<style scoped>
.ws-detail { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-4); }
.pi-section { grid-template-columns: minmax(0, 1fr); }
.section-card code, label code { overflow-wrap: anywhere; }
.detail-header { display: flex; flex-wrap: wrap; align-items: flex-start; justify-content: space-between; gap: var(--space-3); }
.detail-header h1 { font: var(--md-sys-headline-small); }
.subtitle { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.actions { display: flex; flex-wrap: wrap; gap: var(--space-2); }
.section-card { display: grid; gap: var(--space-3); padding: var(--space-4); }
.section-card h2 { font: var(--md-sys-title-medium); }
.member-name { display: inline-flex; flex-direction: column; }
.row-actions { display: inline-flex; flex-wrap: wrap; gap: var(--space-2); align-items: center; }
.facts { display: grid; grid-template-columns: repeat(auto-fill, minmax(240px, 1fr)); gap: var(--space-3); font: var(--md-sys-body-medium); }
.facts dt { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-label-medium); }
.ssh-endpoints h3 { font: var(--md-sys-title-small); }
.ssh-endpoints ul { display: grid; gap: var(--space-1); }
.ws-failures { display: grid; gap: var(--space-2); padding: var(--space-4); }
.ws-failures h2 { font: var(--md-sys-title-small); }
.ws-failures ul { display: grid; gap: var(--space-1); font: var(--md-sys-body-small); }
.ws-field { display: grid; gap: var(--space-1); }
.ws-field-label { font: var(--md-sys-label-medium); }
.ws-form-error { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.ws-form-actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
.ws-preview { display: grid; gap: var(--space-2); }
.back { font: var(--md-sys-body-small); }
</style>
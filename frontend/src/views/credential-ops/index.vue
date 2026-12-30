<script setup lang="ts">
import type { Account, Inspection, InspectionAction, InspectionRules, InspectionState } from '@/api'
import { ZButton, ZCard, ZCheckbox, ZDialog, ZFormItem, ZInput, ZInputNumber, ZPageHeader, ZSegmented, ZSwitch } from '@codex-proxy/ui'
import { Plus, RefreshCw } from '@lucide/vue'
import { computed, onMounted, onScopeDispose, ref, shallowRef, useTemplateRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute } from 'vue-router'
import { getAccounts, getInspectionRules, getInspections, refreshAccount, runInspection, saveInspectionRules } from '@/api'
import { useAccountGroupCatalog } from '@/composables/useAccountGroupCatalog'
import { notification } from '@/plugins/notification'
import AccountCreateModal from '../accounts/components/account-create-modal/index.vue'
import AccountStatusBadge from '../accounts/components/account-status-badge/index.vue'
import { useStatusClock } from '../accounts/components/account-status-badge/useStatusClock'

import CredentialRelogin from './CredentialRelogin.vue'
import { requiresAuthorization } from './renewal'
import Sub2ApiImport from './Sub2ApiImport.vue'

const { t, locale } = useI18n({ useScope: 'global' })
const { groups, loading: groupsLoading } = useAccountGroupCatalog()
const modal = useTemplateRef('modal')
const allAccounts = shallowRef<Account[]>([])
const accounts = computed(() => allAccounts.value.filter(a => a.authenticationKind === 'oauth'))
const states = shallowRef<Record<string, InspectionState>>({})
const search = shallowRef('')
const busy = shallowRef('')
const loading = shallowRef(false)
const failed = shallowRef(false)
const rules = shallowRef<InspectionRules>()
const draft = ref<InspectionRules>()
const ruleFields = computed(() => [
  {
    key: 'intervalMinutes',
    label: t('navigation.ops.intervalMinutes'),
    max: 1440,
  },
  {
    key: 'retryMinutes',
    label: t('navigation.ops.retryMinutes'),
    max: 1440,
  },
  {
    key: 'failureThreshold',
    label: t('navigation.ops.failureThreshold'),
    max: 20,
  },
  {
    key: 'cooldownMinutes',
    label: t('navigation.ops.cooldownMinutes'),
    max: 10080,
  },
  {
    key: 'refreshLimit',
    label: t('navigation.ops.refreshLimit'),
    max: 20,
  },
  {
    key: 'maxBackoffMinutes',
    label: t('navigation.ops.maxBackoffMinutes'),
    max: 10080,
  },
  {
    key: 'concurrency',
    label: t('navigation.ops.concurrency'),
    max: 16,
  },
] as const)
const now = useStatusClock()
const loginAccount = shallowRef<Account>()
const confirmText = computed(() => ({
  resume_budget: [
    t('navigation.ops.resume'),
    t('navigation.ops.resumeHint'),
  ],
  remove: [
    t('navigation.ops.remove'),
    t('navigation.ops.removeHint'),
  ],
  cooldown: [
    t('navigation.ops.cool'),
    t('navigation.ops.coolHint'),
  ],
  confirm_logout: [
    t('navigation.ops.confirmLogout'),
    t('navigation.ops.confirmLogoutHint'),
  ],
}))
const confirmation = shallowRef<{ account: Account, action: keyof typeof confirmText.value }>()
function elapsed(since: string) {
  const seconds = Math.max(0, Math.floor((now.value.getTime() - Date.parse(since)) / 1000))
  return [
    Math.floor(seconds / 3600),
    Math.floor(seconds / 60) % 60,
    seconds % 60,
  ].map(n => String(n).padStart(2, '0')).join(':')
}
const historyId = shallowRef('')
const controller = new AbortController()
let generation = 0
let timer: ReturnType<typeof setInterval>
const loginOnly = shallowRef(useRoute().query.review === 'login')
const filter = shallowRef(loginOnly.value ? 'all' : 'managed')
const loginCount = computed(() => accounts.value.filter(requiresAuthorization).length)
function needsAttention(a: Account) {
  const state = states.value[a.id]
  return !!state?.cooldown || a.status === 'error' || state?.recovery.exhausted || (a.enabled && (a.outboundProxySummary?.enabled === false
    || state?.history[0]?.result === 'forbidden' || (state?.failures ?? 0) >= (rules.value?.failureThreshold ?? 2)))
}
function healthy(a: Account) {
  const state = states.value[a.id]
  return a.enabled && state?.enabled && state.history[0]?.result === 'ok' && !state.pending && !needsAttention(a)
}
function active(a: Account) {
  const recovery = states.value[a.id]?.recovery
  return recovery && (recovery.queuedRevision != null || recovery.history[0]?.result === 'running' || recovery.verifying)
}
const managed = computed(() => accounts.value.filter(a => states.value[a.id]))
const stats = computed(() => [
  {
    label: t('navigation.ops.managed'),
    count: managed.value.length,
  },
  {
    label: t('navigation.ops.healthy'),
    count: managed.value.filter(healthy).length,
  },
  {
    label: t('navigation.ops.attentionOnly'),
    count: managed.value.filter(needsAttention).length,
  },
  {
    label: t('navigation.ops.active'),
    count: managed.value.filter(active).length,
  },
])
const filters = computed(() => [
  {
    label: t('navigation.ops.managed'),
    value: 'managed',
  },
  {
    label: t('navigation.ops.healthy'),
    value: 'healthy',
  },
  {
    label: t('navigation.ops.attentionOnly'),
    value: 'attention',
  },
  {
    label: t('navigation.ops.paused'),
    value: 'paused',
  },
  {
    label: t('navigation.ops.available'),
    value: 'available',
  },
  {
    label: t('common.status.all'),
    value: 'all',
  },
])
const rows = computed(() => accounts.value.filter((a) => {
  const state = states.value[a.id]
  if (loginOnly.value && !requiresAuthorization(a))
    return false
  if (filter.value === 'available' && state)
    return false
  if (filter.value !== 'available' && filter.value !== 'all' && !state)
    return false
  if (filter.value === 'healthy' && !healthy(a))
    return false
  if (filter.value === 'attention' && !needsAttention(a))
    return false
  if (filter.value === 'paused' && state?.enabled && !state.cooldown)
    return false
  return [
    a.id,
    a.email,
    a.name,
    a.status,
    a.outboundProxySummary?.name,
    state?.history[0]?.result,
    recoveryLabel(a),
  ]
    .join(' ')
    .toLowerCase()
    .includes(search.value.trim().toLowerCase())
}))
const selected = computed(() => accounts.value.find(a => a.id === historyId.value))
const history = computed(() => {
  const state = states.value[historyId.value]
  return state
    ? [
        ...state.history,
        ...state.recovery.history,
      ].sort((a, b) => Date.parse(b.at) - Date.parse(a.at))
    : []
})
function recoveryLabel(a: Account) {
  const state = states.value[a.id]
  if (!state)
    return t('navigation.ops.available')
  const r = state.recovery
  if (r.history[0]?.result === 'running')
    return t('navigation.ops.running')
  if (r.verifying)
    return t('navigation.ops.verifying')
  if (r.exhausted)
    return t('navigation.ops.exhausted')
  if (!state.enabled)
    return t('navigation.ops.paused')
  if (!r.enabled)
    return t('navigation.ops.recoveryOff')
  if (!a.enabled || a.outboundProxySummary?.enabled === false || !a.hasRefreshToken)
    return t('navigation.ops.blocked')
  if (r.queuedRevision != null)
    return t('navigation.ops.queued')
  if (r.cooldownUntil && Date.parse(r.cooldownUntil) > Date.now()) {
    return t('navigation.ops.cooldown', {
      time: time(r.cooldownUntil),
    })
  }
  if (r.authFailures)
    return t('navigation.ops.authCount', { count: r.authFailures, limit: rules.value?.failureThreshold })
  return verdict(state.history[0])
}
const columns = computed(() => [
  t('navigation.ops.account'),
  t('navigation.ops.state'),
  t('navigation.ops.expiry'),
  t('navigation.ops.switches'),
  t('navigation.ops.last'),
  t('navigation.ops.recovery'),
  t('navigation.ops.actions'),
])
const sources = computed<Record<string, string>>(() => ({
  manual: t('navigation.ops.manual'),
  scheduled: t('navigation.ops.scheduled'),
  authorized: t('navigation.ops.authorized'),
  refreshed: t('navigation.ops.refreshed'),
  auto_refresh: t('navigation.ops.autoRefresh'),
}))

function time(value?: string | null) {
  return value
    ? new Date(value).toLocaleString(locale.value, {
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
      })
    : '—'
}

function verdict(event?: Inspection) {
  if (!event)
    return t('navigation.ops.never')
  const labels: Record<string, string> = {
    ok: t('navigation.ops.passed', { count: event.models }),
    unauthorized: t('navigation.ops.unauthorized'),
    forbidden: t('navigation.ops.forbidden'),
    running: t('navigation.ops.running'),
    interrupted: t('navigation.ops.interrupted'),
    superseded: t('navigation.ops.superseded'),
    refreshed: t('navigation.ops.renewed'),
    timeout: t('common.errors.timeout'),
    rate_limited: t('common.status.rateLimited'),
    banned: t('accounts.fields.accountUnavailable'),
    expired: t('accounts.fields.credentialsHaveExpired'),
    invalid: t('accounts.fields.invalidCredentials'),
    disabled: t('navigation.ops.inactive'),
    account_disabled: t('navigation.ops.accountDisabled'),
    proxy_disabled: t('navigation.ops.proxyDisabled'),
    unavailable: t('navigation.ops.unavailable'),
    empty: t('navigation.ops.empty'),
    conflict: t('accounts.actions.staleSelection'),
  }
  if (event.source === 'auto_refresh' && ![
    'refreshed',
    'running',
    'interrupted',
    'superseded',
  ].includes(event.result)) {
    return t('navigation.ops.refreshFailed', { code: event.result })
  }
  return labels[event.result] ?? `${t('navigation.ops.failed')} · ${event.result}`
}

async function load(silent = false) {
  const current = ++generation
  loading.value = true
  const options = { signal: controller.signal, silent }
  try {
    const [first, snapshot, currentRules] = await Promise.all([
      getAccounts({ page: 1, pageSize: 100, provider: 'openai' }, options),
      getInspections(options),
      getInspectionRules(options),
    ])
    const items = [...first.items]
    for (let page = 2; page <= first.page.totalPages; page++) {
      if (current !== generation)
        return
      items.push(...(await getAccounts({ page, pageSize: first.page.pageSize, provider: 'openai' }, options)).items)
    }
    if (current !== generation)
      return
    allAccounts.value = items.filter(a => a.provider === 'openai')
    states.value = snapshot
    rules.value = currentRules
    failed.value = false
  }
  catch {
    if (current === generation)
      failed.value = true
  }
  finally {
    if (current === generation)
      loading.value = false
  }
}

async function saveRules() {
  if (busy.value || !draft.value)
    return
  busy.value = 'rules'
  try {
    draft.value.maxBackoffMinutes = Math.max(draft.value.maxBackoffMinutes, draft.value.cooldownMinutes)
    rules.value = await saveInspectionRules(draft.value)
    draft.value = undefined
    notification.success({
      message: t('navigation.ops.rulesSaved'),
    })
    await load(true)
  }
  finally {
    busy.value = ''
  }
}

async function perform(a: Account, action: InspectionAction | 'refresh') {
  if (busy.value)
    return
  busy.value = a.id
  try {
    if (action === 'refresh') {
      await refreshAccount({ accountId: a.id })
      notification.success({
        message: t('navigation.ops.renewed'),
      })
    }
    else {
      await runInspection(a.id, action)
      confirmation.value = undefined
      if (action === 'enable' && filter.value === 'available')
        filter.value = 'managed'
    }
  }
  catch {
    // 请求层已展示错误，仍须读取操作后的凭据状态
    if (action === 'cooldown')
      confirmation.value = undefined
  }
  finally {
    if (!controller.signal.aborted)
      await load(true)
    busy.value = ''
  }
}

onMounted(() => {
  void load()
  timer = setInterval(() => {
    if (!document.hidden && !busy.value && !loading.value && !loginAccount.value)
      void load(true)
  }, 30_000)
})
onScopeDispose(() => {
  generation++
  controller.abort()
  clearInterval(timer)
})
</script>

<template>
  <div class="flex h-page min-h-min! w-full flex-none! flex-col gap-4">
    <ZPageHeader :title="t('navigation.ops.title')" :description="t('navigation.ops.description')" />
    <div class="grid grid-cols-2 gap-3 lg:grid-cols-4">
      <ZCard v-for="stat in stats" :key="stat.label">
        <div class="flex items-center justify-between gap-2">
          <span class="text-z-sm text-z-text-secondary">{{ stat.label }}</span>
          <strong class="text-xl tabular-nums">{{ stat.count }}</strong>
        </div>
      </ZCard>
    </div>
    <ZCard>
      <template #header>
        <div class="flex flex-wrap items-center gap-3">
          <ZInput v-model="search" clearable class="max-w-64" :placeholder="t('navigation.ops.search')" :aria-label="t('navigation.ops.search')" />
          <ZCheckbox v-model="loginOnly" :label="t('navigation.monitor.pendingLogin', { count: loginCount })" @update:model-value="$event && (filter = 'all')" />
          <ZButton class="ml-auto" :loading="loading" @click="load()">
            <template #icon>
              <RefreshCw class="size-4" />
            </template>
            {{ t('common.actions.refresh') }}
          </ZButton>
          <ZButton :disabled="!!busy || failed || !rules" @click="rules && (draft = { ...rules })">
            {{ t('navigation.ops.rules') }}
          </ZButton>
          <ZButton @click="filter = 'available'; loginOnly = false; search = ''">
            {{ t('navigation.ops.addExisting') }}
          </ZButton>
          <a href="https://session.ameng2027.xyz/" target="_blank" rel="noopener noreferrer" class="text-z-sm text-z-primary hover:underline">
            Session Studio ↗
          </a>
          <Sub2ApiImport
            :accounts="allAccounts"
            :groups="groups"
            :disabled="!!busy || failed || loading || groupsLoading"
            @migrate="(entry, source, ids) => modal?.openMigration(entry, source, ids)"
            @reauthorize="account => modal?.reauthorize(account)"
          />
          <ZButton type="primary" @click="modal?.openOpenAI()">
            <template #icon>
              <Plus class="size-4" />
            </template>
            {{ t('navigation.ops.add') }}
          </ZButton>
        </div>
      </template>
      <div class="mb-3 flex flex-wrap items-center justify-between gap-3">
        <div class="overflow-x-auto">
          <ZSegmented v-model="filter" :options="filters" />
        </div>
        <span v-if="rules" class="text-z-xs text-z-text-secondary">{{ t('navigation.ops.ruleSummary', { interval: rules.intervalMinutes, threshold: rules.failureThreshold, concurrency: rules.concurrency }) }}</span>
      </div>
      <p v-if="loginOnly || loginCount" class="mb-3 text-z-sm text-z-text-secondary">
        {{ t('navigation.monitor.renewal') }}
      </p>
      <p v-if="failed" role="alert" class="text-z-error-text">
        {{ t('navigation.ops.loadFailed') }}
      </p>
      <div class="overflow-x-auto">
        <table class="w-full whitespace-nowrap text-left text-z-sm">
          <thead class="text-z-text-secondary">
            <tr>
              <th v-for="column in columns" :key="column" class="px-3 py-3 font-medium">
                {{ column }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="a in rows" :key="a.id" class="border-t border-z-border-secondary">
              <td class="px-3 py-4">
                <div class="max-w-64 truncate font-medium">
                  {{ a.name || a.email || a.id }}
                </div>
                <div class="text-z-xs text-z-text-secondary">
                  {{ a.outboundProxySummary?.name || t('navigation.ops.deployment') }}
                </div>
              </td>
              <td class="px-3" :class="{ 'text-z-error-text': a.status === 'error' }">
                <AccountStatusBadge
                  :status="a.status"
                  :error-reason="a.errorReason"
                  :quota="a.quota"
                  :rate-limit-recovery-display="a.quota.rateLimitRecoveryDisplay"
                  :rate-limit-reason="a.quota.rateLimitReason"
                  :protection-rules="a.quota.protectionRules"
                  :recovery-probe-required="a.quota.recoveryProbeRequired"
                  :next-refresh-at="a.nextRefreshAt"
                  :next-refresh-at-display="a.nextRefreshAtDisplay"
                />
                <div v-if="a.outboundProxySummary?.enabled === false" class="text-z-xs text-z-warning-text">
                  {{ t('navigation.ops.proxyHint') }}
                </div>
                <div v-else-if="!a.enabled && !states[a.id]?.cooldown" class="text-z-xs text-z-text-secondary">
                  {{ t('navigation.ops.manualHint') }}
                </div>
                <div v-if="requiresAuthorization(a)" class="text-z-xs text-z-error-text">
                  {{ t('navigation.ops.needsLogin') }}
                </div>
                <div v-if="!a.hasRefreshToken" class="text-z-xs text-z-warning-text">
                  {{ t('navigation.ops.noRefresh') }}
                </div>
              </td>
              <td class="px-3">
                {{ time(a.accessTokenExpiresAt) }}
                <div class="text-z-xs text-z-text-secondary">
                  {{ t('navigation.ops.renew') }} {{ time(a.nextRefreshAt) }}
                </div>
              </td>
              <td class="px-3">
                <div v-if="states[a.id]?.cooldown" class="text-z-sm text-z-warning-text">
                  <template v-if="states[a.id].cooldown?.startedAt">
                    <strong class="tabular-nums">{{ t('navigation.ops.cooling') }} · {{ elapsed(states[a.id].cooldown!.startedAt!) }}</strong>
                    <div class="text-z-xs text-z-text-secondary">
                      {{ time(states[a.id].cooldown?.startedAt) }}
                    </div>
                  </template>
                  <span v-else>{{ t('navigation.ops.logoutPending') }}</span>
                </div>
                <div v-else-if="states[a.id]" class="grid gap-1">
                  <div class="flex items-center gap-2">
                    <ZSwitch :model-value="!!states[a.id]?.enabled" :aria-label="`${a.name} ${t('navigation.ops.auto')}`" :disabled="!!busy || failed" @update:model-value="perform(a, $event ? 'enable' : 'pause')" />
                    {{ t('navigation.ops.auto') }}
                  </div>
                  <div class="flex items-center gap-2">
                    <ZSwitch :model-value="states[a.id].recovery.enabled" :aria-label="`${a.name} ${t('navigation.ops.autoRefresh')}`" :disabled="!!busy || failed || (!a.hasRefreshToken && !states[a.id].recovery.enabled)" @update:model-value="perform(a, $event ? 'enable_recovery' : 'pause_recovery')" />
                    {{ t('navigation.ops.autoRefresh') }}
                  </div>
                </div>
                <span v-else>—</span>
              </td>
              <td class="px-3">
                <ZButton size="small" variant="text" :disabled="!states[a.id]" @click="historyId = a.id">
                  {{ verdict(states[a.id]?.history[0]) }}
                </ZButton>
                <div class="text-z-xs text-z-text-secondary" :class="{ 'text-z-error-text': rules && states[a.id]?.failures >= rules.failureThreshold }">
                  {{ time(states[a.id]?.history[0]?.at) }}
                  <span v-if="states[a.id]?.failures"> · {{ t('navigation.ops.failures', { count: states[a.id]?.failures }) }}</span>
                </div>
                <span class="text-z-xs text-z-text-secondary">{{ t('navigation.ops.next') }} · {{ states[a.id]?.pending ? t('navigation.ops.pending') : time(states[a.id]?.nextAt) }}</span>
              </td>
              <td class="px-3">
                <span v-if="states[a.id]?.cooldown" class="text-z-text-secondary">{{ t('navigation.ops.opsPaused') }}</span>
                <template v-else-if="states[a.id]">
                  <div :class="{ 'text-z-error-text': states[a.id].recovery.exhausted }">
                    {{ recoveryLabel(a) }}
                  </div>
                  <div class="text-z-xs text-z-text-secondary">
                    {{ t('navigation.ops.budget', { count: states[a.id].recovery.failures, limit: rules?.refreshLimit }) }}
                  </div>
                  <div v-if="states[a.id].recovery.history[0]" class="text-z-xs text-z-text-secondary">
                    {{ time(states[a.id].recovery.history[0].at) }} · {{ verdict(states[a.id].recovery.history[0]) }}
                  </div>
                </template>
                <span v-else>—</span>
              </td>
              <td class="px-3">
                <ZButton v-if="!states[a.id]" size="small" type="primary" :disabled="!!busy || failed" @click="perform(a, 'enable')">
                  {{ t('navigation.ops.addExisting') }}
                </ZButton>
                <template v-else-if="states[a.id].cooldown">
                  <ZButton v-if="states[a.id].cooldown?.startedAt" size="small" type="primary" :disabled="!!busy || failed" @click="loginAccount = a">
                    {{ t('accounts.actions.reauthorize') }}
                  </ZButton>
                  <ZButton v-else size="small" :disabled="!!busy || failed" @click="confirmation = { account: a, action: 'confirm_logout' }">
                    {{ t('navigation.ops.confirmLogout') }}
                  </ZButton>
                </template>
                <div v-else class="flex max-w-80 flex-wrap items-center gap-1">
                  <ZButton v-if="a.provider === 'openai'" size="small" :disabled="!!busy || failed" @click="confirmation = { account: a, action: 'cooldown' }">
                    {{ t('navigation.ops.cool') }}
                  </ZButton>
                  <ZButton size="small" :loading="busy === a.id" :disabled="!!busy || failed" @click="perform(a, 'inspect')">
                    {{ t('navigation.ops.inspect') }}
                  </ZButton>
                  <ZButton size="small" :disabled="!!busy || failed || !a.capabilities.credentialRefresh || !a.hasRefreshToken" @click="perform(a, 'refresh')">
                    {{ t('accounts.actions.refreshToken') }}
                  </ZButton>
                  <ZButton size="small" :type="requiresAuthorization(a) ? 'primary' : 'default'" :disabled="!!busy || failed || !a.capabilities.reauthorize" @click="modal?.reauthorize(a)">
                    {{ t('accounts.actions.reauthorize') }}
                  </ZButton>
                  <ZButton v-if="states[a.id].recovery.exhausted" size="small" :disabled="!!busy || failed || states[a.id].recovery.verifying" @click="confirmation = { account: a, action: 'resume_budget' }">
                    {{ t('navigation.ops.resume') }}
                  </ZButton>
                  <ZButton size="small" variant="text" :disabled="!!busy || failed" @click="confirmation = { account: a, action: 'remove' }">
                    {{ t('navigation.ops.remove') }}
                  </ZButton>
                </div>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <p v-if="!rows.length && !failed" class="py-8 text-center text-z-text-secondary">
        {{ loading ? t('common.status.loading') : t('navigation.ops.none') }}
      </p>
    </ZCard>
    <AccountCreateModal ref="modal" :groups="groups" :groups-loading="groupsLoading" :reload="load" />
    <CredentialRelogin v-if="loginAccount" :account="loginAccount" @close="loginAccount = undefined; load(true)" />
    <ZDialog v-if="confirmation" :model-value="true" :title="confirmation.account.name" :description="confirmText[confirmation.action][1]" width="28rem" @update:model-value="!busy && (confirmation = undefined)">
      <template #footer>
        <ZButton :disabled="!!busy" @click="confirmation = undefined">
          {{ t('common.actions.cancel') }}
        </ZButton>
        <ZButton type="primary" :loading="!!busy" @click="perform(confirmation.account, confirmation.action)">
          {{ confirmText[confirmation.action][0] }}
        </ZButton>
      </template>
    </ZDialog>
    <ZDialog v-if="draft" :model-value="true" :title="t('navigation.ops.rules')" :description="t('navigation.ops.rulesHint')" width="34rem" @update:model-value="!busy && (draft = undefined)">
      <div class="grid gap-4 sm:grid-cols-2">
        <ZFormItem v-for="field in ruleFields" :key="field.key" :label="field.label">
          <ZInputNumber
            v-model="draft[field.key]" :min="field.key === 'maxBackoffMinutes' ? draft.cooldownMinutes : 1" :max="field.max"
            :value-on-clear="rules?.[field.key]" step-strictly :disabled="!!busy" :aria-label="field.label"
          />
        </ZFormItem>
      </div>
      <template #footer>
        <ZButton :disabled="!!busy" @click="draft = undefined">
          {{ t('common.actions.cancel') }}
        </ZButton>
        <ZButton type="primary" :loading="busy === 'rules'" @click="saveRules">
          {{ t('common.actions.save') }}
        </ZButton>
      </template>
    </ZDialog>
    <ZDialog v-if="selected" :model-value="true" :title="t('navigation.ops.history')" :description="selected.name" @update:model-value="historyId = ''">
      <div class="max-h-96 overflow-y-auto">
        <div v-for="event in history" :key="event.at" class="flex flex-wrap justify-between gap-3 py-2 text-z-sm">
          <span>{{ time(event.at) }}</span>
          <span>{{ sources[event.source] }}</span>
          <span>{{ verdict(event) }}</span>
          <span v-if="event.elapsedMs">{{ event.elapsedMs }} ms</span>
        </div>
        <p v-if="!history.length">
          {{ t('navigation.ops.never') }}
        </p>
      </div>
    </ZDialog>
  </div>
</template>

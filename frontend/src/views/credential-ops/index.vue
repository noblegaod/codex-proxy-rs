<script setup lang="ts">
import type { Account, Inspection, InspectionRules, InspectionState } from '@/api'
import { ZButton, ZCard, ZCheckbox, ZDialog, ZFormItem, ZInput, ZInputNumber, ZPageHeader, ZSwitch } from '@codex-proxy/ui'
import { Plus, RefreshCw } from '@lucide/vue'
import { computed, onMounted, onScopeDispose, ref, shallowRef, useTemplateRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute } from 'vue-router'
import { getAccounts, getInspectionRules, getInspections, refreshAccount, runInspection, saveInspectionRules } from '@/api'
import { useAccountGroupCatalog } from '@/composables/useAccountGroupCatalog'
import { notification } from '@/plugins/notification'
import AccountCreateModal from '../accounts/components/account-create-modal/index.vue'
import AccountStatusBadge from '../accounts/components/account-status-badge/index.vue'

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
] as const)
const historyId = shallowRef('')
const controller = new AbortController()
let generation = 0
let timer: ReturnType<typeof setInterval>
const attentionOnly = shallowRef(false)
const loginOnly = shallowRef(useRoute().query.review === 'login')
const loginCount = computed(() => accounts.value.filter(requiresAuthorization).length)
function needsAttention(a: Account) {
  return a.status === 'error' || (a.enabled && (a.outboundProxySummary?.enabled === false
    || (rules.value && (states.value[a.id]?.failures ?? 0) >= rules.value.failureThreshold)))
}
const rows = computed(() => accounts.value.filter(a => (!loginOnly.value || requiresAuthorization(a)) && (!attentionOnly.value || needsAttention(a))
  && `${a.name} ${a.email ?? ''}`.toLowerCase().includes(search.value.trim().toLowerCase())))
const selected = computed(() => accounts.value.find(a => a.id === historyId.value))
const columns = computed(() => [
  t('navigation.ops.account'),
  t('navigation.ops.state'),
  t('navigation.ops.expiry'),
  t('navigation.ops.auto'),
  t('navigation.ops.last'),
  t('navigation.ops.next'),
  t('navigation.ops.actions'),
])
const sources = computed<Record<string, string>>(() => ({
  manual: t('navigation.ops.manual'),
  scheduled: t('navigation.ops.scheduled'),
  authorized: t('navigation.ops.authorized'),
  refreshed: t('navigation.ops.refreshed'),
}))
const attention = computed(() => accounts.value.filter(needsAttention).length)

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

async function perform(a: Account, action: 'enable' | 'pause' | 'inspect' | 'refresh') {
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
    }
  }
  catch {
    // 请求层已展示错误，仍须读取操作后的凭据状态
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
    if (!document.hidden && !busy.value && !loading.value)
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
    <ZCard>
      <template #header>
        <div class="flex flex-wrap items-center gap-3">
          <ZInput v-model="search" clearable class="max-w-64" :placeholder="t('navigation.ops.search')" :aria-label="t('navigation.ops.search')" />
          <ZCheckbox v-model="loginOnly" :label="t('navigation.monitor.pendingLogin', { count: loginCount })" />
          <ZCheckbox v-model="attentionOnly" :label="t('navigation.ops.attentionOnly')" />
          <span class="text-z-sm text-z-text-secondary">{{ t('navigation.ops.counts', { total: accounts.length, attention }) }}</span>
          <ZButton class="ml-auto" :loading="loading" @click="load()">
            <template #icon>
              <RefreshCw class="size-4" />
            </template>
            {{ t('common.actions.refresh') }}
          </ZButton>
          <ZButton :disabled="!!busy || failed || !rules" @click="rules && (draft = { ...rules })">
            {{ t('navigation.ops.rules') }}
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
                <div v-else-if="!a.enabled" class="text-z-xs text-z-text-secondary">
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
                <ZSwitch :model-value="!!states[a.id]?.enabled" :aria-label="`${a.name} ${t('navigation.ops.auto')}`" :disabled="!!busy || failed" @update:model-value="perform(a, $event ? 'enable' : 'pause')" />
              </td>
              <td class="px-3">
                <ZButton size="small" variant="text" @click="historyId = a.id">
                  {{ verdict(states[a.id]?.history[0]) }}
                </ZButton>
                <div class="text-z-xs text-z-text-secondary" :class="{ 'text-z-error-text': rules && states[a.id]?.failures >= rules.failureThreshold }">
                  {{ time(states[a.id]?.history[0]?.at) }}
                  <span v-if="states[a.id]?.failures"> · {{ t('navigation.ops.failures', { count: states[a.id]?.failures }) }}</span>
                </div>
              </td>
              <td class="px-3">
                {{ states[a.id]?.pending ? t('navigation.ops.pending') : time(states[a.id]?.nextAt) }}
              </td>
              <td class="px-3">
                <div class="flex items-center gap-2">
                  <ZButton size="small" :loading="busy === a.id" :disabled="!!busy || failed" @click="perform(a, 'inspect')">
                    {{ t('navigation.ops.inspect') }}
                  </ZButton>
                  <ZButton size="small" :disabled="!!busy || failed || !a.capabilities.credentialRefresh || !a.hasRefreshToken" @click="perform(a, 'refresh')">
                    {{ t('accounts.actions.refreshToken') }}
                  </ZButton>
                  <ZButton size="small" :type="requiresAuthorization(a) ? 'primary' : 'default'" :disabled="!!busy || failed || !a.capabilities.reauthorize" @click="modal?.reauthorize(a)">
                    {{ t('accounts.actions.reauthorize') }}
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
    <ZDialog v-if="draft" :model-value="true" :title="t('navigation.ops.rules')" :description="t('navigation.ops.rulesHint')" width="34rem" @update:model-value="!busy && (draft = undefined)">
      <div class="grid gap-4 sm:grid-cols-2">
        <ZFormItem v-for="field in ruleFields" :key="field.key" :label="field.label">
          <ZInputNumber
            v-model="draft[field.key]" :min="1" :max="field.max"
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
        <div v-for="event in states[historyId]?.history" :key="event.at" class="flex flex-wrap justify-between gap-3 py-2 text-z-sm">
          <span>{{ time(event.at) }}</span>
          <span>{{ sources[event.source] }}</span>
          <span>{{ verdict(event) }}</span>
        </div>
        <p v-if="!states[historyId]?.history.length">
          {{ t('navigation.ops.never') }}
        </p>
      </div>
    </ZDialog>
  </div>
</template>

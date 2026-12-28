<script setup lang="ts">
import type { Account, BindingAction, BindingPage, BindingView, SessionBinding } from '@/api'
import { ZButton, ZCard, ZDialog, ZInput, ZPageHeader, ZPagination, ZSegmented, ZSelect } from '@codex-proxy/ui'
import { computed, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { changeSessionBinding, getAccountQuota, getSessionBindings } from '@/api'
import { usageErrorReason } from '@/components/usage-records-table/errors'
import { useApiKeyCatalog } from '@/composables/useApiKeyCatalog'
import AccountQuotaWindowDetails from '@/views/accounts/components/AccountQuotaWindowDetails.vue'

const { t, locale } = useI18n({ useScope: 'global' })
const names = computed<Record<string, string>>(() => ({
  sessions: t('navigation.bindings.sessions'),
  users: t('navigation.bindings.users'),
  accounts: t('navigation.bindings.accounts'),
  issues: t('navigation.bindings.issues'),
  active: t('navigation.bindings.active'),
  paused: t('navigation.bindings.paused'),
  protected: t('navigation.bindings.protected'),
  attention: t('navigation.bindings.attention'),
  frozen: t('navigation.bindings.frozen'),
  terminated: t('navigation.bindings.terminated'),
  expired: t('navigation.bindings.expired'),
  disabled: t('navigation.bindings.disabled'),
  authorization: t('navigation.bindings.authorization'),
  pending: t('navigation.bindings.pending'),
  proxy: t('navigation.bindings.proxy'),
  quota: t('navigation.bindings.quota'),
  unknown: t('navigation.bindings.unknown'),
  new: t('navigation.bindings.new'),
  reuse: t('navigation.bindings.reuse'),
  branch: t('navigation.bindings.branch'),
  compatibility: t('navigation.bindings.compatibility'),
  pause: t('navigation.bindings.pause'),
  resume: t('navigation.bindings.resume'),
  freeze: t('navigation.bindings.freeze'),
  unfreeze: t('navigation.bindings.unfreeze'),
  terminate: t('navigation.bindings.terminate'),
}))
const label = (name: string) => names.value[name] ?? name
const { keys, loadKeys } = useApiKeyCatalog()
void loadKeys()
const entrances = computed(() => keys.value.map(k => ({ value: k.id, label: k.name || k.prefix })))
const view = ref<BindingView>('sessions')
const page = ref(1)
const user = ref('')
const keyId = ref('')
const account = shallowRef<SessionBinding>()
const data = shallowRef<BindingPage>()
const detail = shallowRef<BindingPage>()
const quotaAccount = shallowRef<Account>()
async function inspectQuota(accountId: string) {
  const response = await getAccountQuota({ accountId })
  quotaAccount.value = response.account
}
const loading = ref(false)
const failure = ref('')
const busy = ref(false)
const notice = ref('')
const pending = shallowRef<{ row: SessionBinding, action: BindingAction }>()
const reason = ref('')
const tabs = computed(() => [
  'sessions',
  'users',
  'accounts',
  'issues',
].map(value => ({
  value,
  label: label(value),
})))
const outcomes = computed<Record<string, string>>(() => ({
  running: t('navigation.monitor.running'),
  succeeded: t('navigation.monitor.succeeded'),
  failed: t('navigation.monitor.failed'),
  incomplete: t('navigation.monitor.incomplete'),
  cancelled: t('navigation.monitor.cancelled'),
}))
const format = (n: number) => n.toLocaleString(locale.value)
function time(v: string | null) {
  return v
    ? new Date(v).toLocaleString(locale.value, {
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
      })
    : '—'
}
const userName = (r: SessionBinding) => [r.user, r.userId && `U${r.userId}`].filter(Boolean).join(' · ')
function subject(r: SessionBinding) {
  return [
    r.accountName,
    userName(r),
    r.root?.slice(0, 12),
  ].filter(Boolean).join(' / ')
}
const summary = computed(() => view.value === 'users' || view.value === 'accounts')
const columns = computed(() => [
  view.value !== 'accounts' && t('navigation.monitor.user'),
  view.value !== 'users' && t('navigation.monitor.routed'),
  summary.value
    ? t('navigation.bindings.count')
    : t('navigation.bindings.session'),
  t('navigation.bindings.requests'),
  'Token',
  t('navigation.bindings.activity'),
  t('navigation.bindings.status'),
  t('navigation.bindings.actions'),
].filter(Boolean))
const warnings = computed(() => ({
  freeze: t('navigation.bindings.freezeHint'),
  terminate: t('navigation.bindings.terminateHint'),
  pause: t('navigation.bindings.accountScope'),
  unfreeze: t('navigation.bindings.resumeHint'),
  resume: t('navigation.bindings.resumeHint'),
}))
let current: AbortController | undefined
async function load() {
  current?.abort()
  const controller = new AbortController()
  current = controller
  loading.value = true
  failure.value = ''
  try {
    const id = user.value.trim().replace(/^u/i, '')
    const result = await getSessionBindings({
      view: view.value,
      page: page.value,
      userId: id || undefined,
      keyId: keyId.value || undefined,
      accountId: account.value?.accountId || undefined,
    }, { signal: controller.signal })
    if (!controller.signal.aborted)
      data.value = result
  }
  catch {
    if (!controller.signal.aborted) {
      failure.value = t('navigation.bindings.failed')
      data.value = undefined
    }
  }
  finally {
    if (!controller.signal.aborted)
      loading.value = false
  }
}
watch([view, keyId, account, user], () => {
  page.value = 1
}, { flush: 'sync' })
watch([view, keyId, account, user, page], (_v, _old, cleanup) => {
  current?.abort()
  data.value = undefined
  const timer = setTimeout(load, 160)
  cleanup(() => {
    clearTimeout(timer)
    current?.abort()
  })
}, { immediate: true })
function reset() {
  account.value = undefined
  user.value = ''
  keyId.value = ''
}
async function inspect(row: SessionBinding) {
  if (!row.root) {
    if (view.value === 'accounts')
      account.value = row
    if (view.value === 'users')
      user.value = row.userId || ''
    view.value = 'sessions'
    return
  }
  const snapshot = await getSessionBindings({ root: row.root, view: 'sessions', page: 1 })
  if (!snapshot.items.length) {
    failure.value = t('navigation.bindings.startOver')
    return
  }
  detail.value = snapshot
}
function ask(row: SessionBinding, action: BindingAction) {
  reason.value = ''
  notice.value = ''
  pending.value = { row, action }
}
async function save() {
  if (!pending.value || busy.value || !reason.value.trim())
    return
  const { row, action } = pending.value
  const target = row.root || row.accountId
  if (!target)
    return
  busy.value = true
  try {
    await changeSessionBinding({
      target,
      action,
      revision: row.revision,
      reason: reason.value.trim(),
    })
    pending.value = undefined
    notice.value = t('navigation.bindings.saved')
    await load()
  }
  catch {
    pending.value = undefined
    await load()
    failure.value = t('navigation.bindings.failed')
  }
  finally { busy.value = false }
}
</script>

<template>
  <div class="grid w-full min-w-0 flex-none! auto-rows-max grid-cols-1 gap-3">
    <ZPageHeader :title="t('navigation.bindings.title')" :description="t('navigation.bindings.description')">
      <template #actions>
        <ZButton @click="$router.push('/credential-ops')">
          {{ t('navigation.ops.title') }}
        </ZButton>
        <ZButton @click="$router.push('/proxies')">
          {{ t('navigation.proxies') }}
        </ZButton>
      </template>
    </ZPageHeader>
    <ZCard>
      <div class="flex flex-wrap items-center gap-3">
        <div class="overflow-x-auto">
          <ZSegmented v-model="view" :options="tabs" :aria-label="t('navigation.bindings.title')" />
        </div>
        <div class="w-48">
          <ZInput v-model="user" clearable :placeholder="t('navigation.bindings.filter')" :aria-label="t('navigation.bindings.filter')" />
        </div>
        <div class="w-52">
          <ZSelect v-model="keyId" clearable filterable :options="entrances" :placeholder="t('navigation.monitor.all_key')" :aria-label="t('navigation.monitor.all_key')" />
        </div>
        <ZButton v-if="account || user || keyId" @click="reset">
          {{ account?.accountName }} {{ t('navigation.bindings.clear') }}
        </ZButton>
        <ZButton :loading="loading" class="ml-auto" @click="load">
          {{ t('common.actions.refresh') }}
        </ZButton>
      </div>
      <p v-if="failure" role="alert" class="mt-3 text-z-error-text">
        {{ failure }}
      </p>
      <p v-else-if="notice" role="status" class="mt-3 text-z-success-text">
        {{ notice }}
      </p>
    </ZCard>
    <ZCard>
      <div class="mb-4 flex items-center justify-between gap-2">
        <h2 class="font-semibold">
          {{ label(view) }} · {{ data?.total ?? '—' }}
        </h2>
        <span v-if="view === 'accounts'" class="text-z-xs text-z-text-secondary">{{ t('navigation.bindings.accountScope') }}</span>
      </div>
      <div class="overflow-x-auto">
        <table class="w-full text-left text-z-sm whitespace-nowrap tabular-nums">
          <thead>
            <tr class="bg-z-fill-quaternary text-z-xs text-z-text-secondary">
              <th v-for="col in columns" :key="String(col)" class="px-3 py-3 font-medium">
                {{ col }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="r in data?.items" :key="r.root || r.accountId || r.userId || ''" class="border-b border-z-split">
              <td v-if="view !== 'accounts'" class="max-w-60 truncate px-3 py-3 font-medium" :title="userName(r)">
                {{ userName(r) }}
              </td>
              <td v-if="view !== 'users'" class="max-w-60 truncate px-3 py-3" :title="subject(r)">
                {{ r.accountName }} <span class="text-z-xs text-z-text-secondary">{{ r.proxy }}</span>
              </td>
              <td class="px-3 py-3">
                <template v-if="summary">
                  {{ r.sessions }} · {{ view === 'users' ? t('navigation.bindings.accounts') : t('navigation.bindings.users') }} {{ view === 'users' ? r.accounts : r.users }}
                </template>
                <template v-else>
                  <code>{{ r.root?.slice(0, 12) }}</code> <span class="text-z-xs text-z-text-secondary">{{ r.compatibility ? t('navigation.bindings.compatibility') : r.keyName }}</span>
                </template>
              </td>
              <td class="px-3 py-3">
                {{ format(r.requests) }} / <span :class="{ 'text-z-error-text': r.errors }">{{ format(r.errors) }}</span>
              </td>
              <td class="px-3 py-3">
                {{ format(r.tokens) }}
              </td>
              <td class="px-3 py-3">
                {{ time(r.lastAt) }}
              </td>
              <td class="px-3 py-3">
                <span :class="r.status === 'active' ? 'text-z-success-text' : 'text-z-warning-text'">{{ label(r.status) }}</span>
              </td>
              <td class="px-3 py-2">
                <div class="flex gap-1">
                  <ZButton size="small" @click="inspect(r)">
                    {{ t('navigation.bindings.detail') }}
                  </ZButton>
                  <ZButton v-if="view === 'accounts' && r.accountId" size="small" @click="inspectQuota(r.accountId)">
                    {{ t('accounts.quota.quotaDetails') }}
                  </ZButton>
                  <ZButton v-if="view === 'accounts'" size="small" @click="ask(r, r.paused ? 'resume' : 'pause')">
                    {{ r.paused ? t('navigation.bindings.resume') : t('navigation.bindings.pause') }}
                  </ZButton>
                  <template v-if="!summary && !['terminated', 'expired'].includes(r.status)">
                    <ZButton size="small" @click="ask(r, r.frozen ? 'unfreeze' : 'freeze')">
                      {{ r.frozen ? t('navigation.bindings.unfreeze') : t('navigation.bindings.freeze') }}
                    </ZButton>
                    <ZButton size="small" :disabled="!!r.running" @click="ask(r, 'terminate')">
                      {{ t('navigation.bindings.terminate') }}
                    </ZButton>
                  </template>
                </div>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <p v-if="!data?.items.length" class="py-14 text-center text-z-text-secondary">
        {{ loading || !data && !failure ? t('common.status.loading') : failure || t('navigation.bindings.empty') }}
      </p>
      <ZPagination v-if="data && data.total > 50" v-model:current-page="page" :page-size="50" :page-sizes="[50]" :total="data.total" />
    </ZCard>
    <ZDialog v-if="detail?.items[0]" :model-value="true" :title="t('navigation.bindings.detail')" :description="subject(detail.items[0])" width="48rem" @update:model-value="detail = undefined">
      <div class="flex flex-wrap gap-4 text-z-sm">
        <span>{{ t('navigation.bindings.created') }} · {{ time(detail.items[0].createdAt) }}</span>
        <span>{{ t('navigation.bindings.expiry') }} · {{ time(detail.items[0].expiresAt) }}</span>
        <span>{{ t('navigation.bindings.branch') }} · {{ detail.items[0].branches }}</span>
        <span>{{ t('navigation.monitor.running') }} · {{ detail.items[0].running }}</span>
        <span>{{ detail.items[0].keyName }} · {{ detail.items[0].proxy }}</span>
      </div>
      <h3 class="mt-5 mb-2 font-semibold">
        {{ t('navigation.bindings.recent') }}
      </h3>
      <div class="max-h-80 overflow-auto">
        <div v-for="r in detail.recent" :key="r.requestId" class="flex items-center gap-3 border-b border-z-split py-2 text-z-sm whitespace-nowrap">
          <span>{{ time(r.startedAt) }}</span><span>{{ label(r.kind) }}</span>
          <code :title="r.requestId">…{{ r.requestId.slice(-10) }}</code><span>{{ r.actor }}</span><span>{{ outcomes[r.outcome] ?? t('navigation.bindings.unknown') }}</span>
          <span>{{ usageErrorReason(r.errorKind) || r.errorKind }}</span><span class="ml-auto">{{ r.tokens ?? '—' }} Token</span>
        </div>
      </div>
    </ZDialog>
    <ZDialog v-if="quotaAccount" :model-value="true" :title="quotaAccount.name" :description="t('accounts.capacity.concurrentRequestsLimit', { value: quotaAccount.capacity.usedSlots ?? '—', value2: quotaAccount.capacity.totalSlots ?? '—' })" width="26rem" @update:model-value="quotaAccount = undefined">
      <AccountQuotaWindowDetails :label="null" :windows="quotaAccount.quota.windows" :show-consumption="false" />
    </ZDialog>
    <ZDialog v-if="pending" :model-value="true" :title="label(pending.action)" :description="subject(pending.row)" width="30rem" @update:model-value="!busy && (pending = undefined)">
      <p class="mb-4 text-z-sm">
        {{ warnings[pending.action] }}
      </p>
      <ZInput v-model="reason" :placeholder="t('navigation.bindings.reason')" :aria-label="t('navigation.bindings.reason')" :maxlength="160" />
      <template #footer>
        <ZButton :disabled="busy" @click="pending = undefined">
          {{ t('common.actions.cancel') }}
        </ZButton>
        <ZButton type="primary" :loading="busy" :disabled="!reason.trim()" @click="save">
          {{ label(pending.action) }}
        </ZButton>
      </template>
    </ZDialog>
  </div>
</template>

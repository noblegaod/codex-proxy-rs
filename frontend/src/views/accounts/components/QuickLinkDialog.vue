<script setup lang="ts">
import type { Account, Sub2ApiLink } from '@/api'
import { ZButton, ZDialog } from '@codex-proxy/ui'
import { CheckCircle2, Copy, ExternalLink } from '@lucide/vue'
import { onMounted, onScopeDispose, ref, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { getAccountImportTask, prepareSub2ApiLink } from '@/api'
import { useCopyText } from '@/composables/useCopyText'
import { errorMessage } from '@/utils/operation'

const props = defineProps<{ ids: string[], tasks: string[], account?: Account }>()
const emit = defineEmits<{ close: [], changed: [] }>()
const { t } = useI18n({ useScope: 'global' })
const copy = useCopyText()
const results = ref<Sub2ApiLink[]>([])
const failures = ref<Record<string, string>>({})
const busy = ref(false)
const waiting = ref(!!props.tasks.length)
const skipped = ref(false)
const notice = ref('')
const linked = ref<Record<string, number>>({})
const target = 'https://sub2api2.qidiandev.cn'
const monitor = `${target}/admin/account-monitor`
const relayWindow = shallowRef<Window | null>(null)
let active = ''
let sent = false
let ready = false
let code = ''
let expiry: ReturnType<typeof setTimeout>
let timer: ReturnType<typeof setTimeout>
const controller = new AbortController()
const pending = new Set(props.tasks)
const prepared = new Set<string>()
async function prepare(ids: string[]) {
  busy.value = true
  try {
    for (const id of new Set(ids)) {
      if (controller.signal.aborted)
        return
      delete failures.value[id]
      try {
        const result = await prepareSub2ApiLink(id)
        const previous = results.value.findIndex(row => row.accountId === id)
        if (previous < 0)
          results.value.push(result)
        else results.value[previous] = result
        prepared.add(id)
      }
      catch (e) {
        failures.value[id] = errorMessage(e, t('accounts.quickLink.error'))
      }
    }
    emit('changed')
  }
  finally { busy.value = false }
}
async function followImports() {
  waiting.value = true
  notice.value = ''
  try {
    for (const taskId of pending) {
      const task = await getAccountImportTask({ taskId }, { signal: controller.signal, silent: true })
      if (!task.finishedAt)
        continue
      const ids: string[] = []
      for (const item of task.items) {
        if (item.provider === 'openai' && item.status === 'succeeded')
          ids.push(...item.accountIds)
        else skipped.value = true
      }
      if (ids.length)
        await prepare(ids.filter(id => !prepared.has(id)))
      pending.delete(taskId)
    }
    waiting.value = !!pending.size
    if (waiting.value && !controller.signal.aborted)
      timer = setTimeout(followImports, 1500)
  }
  catch (e) {
    waiting.value = false
    if (!controller.signal.aborted)
      notice.value = errorMessage(e, t('accounts.quickLink.error'))
  }
}

function transfer() {
  if (!ready || sent || !code || !relayWindow.value)
    return
  relayWindow.value.postMessage({ type: 'cpr:pair', code }, target)
  sent = true
}
function receive(event: MessageEvent) {
  if (event.origin !== target || !relayWindow.value || event.source !== relayWindow.value)
    return
  if (event.data?.type === 'sub2api:ready') {
    ready = true
    transfer()
  }
  if (sent && event.data?.type === 'sub2api:linked' && event.data.accountId === active && Number.isSafeInteger(event.data.id)) {
    linked.value[active] = event.data.id
    code = ''
    active = ''
    relayWindow.value = null
  }
}
async function connect(row: Sub2ApiLink, manual: boolean) {
  if (busy.value)
    return
  busy.value = true
  active = row.accountId
  ready = false
  sent = false
  notice.value = ''
  code = ''
  clearTimeout(expiry)
  relayWindow.value = manual
    ? null
    : window.open(`${monitor}?connect=cpr`, '_blank')
  try {
    const next = await prepareSub2ApiLink(row.accountId, true)
    if (controller.signal.aborted)
      return
    if (!next.code) {
      notice.value = t(next.enabled ? 'accounts.quickLink.routing' : 'accounts.quickLink.disabled')
      return
    }
    code = next.code
    expiry = setTimeout(() => {
      code = ''
    }, 300000)
    if (manual)
      await copy(code)
    else if (!relayWindow.value)
      notice.value = t('accounts.quickLink.popup')
    else transfer()
  }
  catch (e) {
    notice.value = errorMessage(e, t('accounts.quickLink.error'))
  }
  finally { busy.value = false }
}
onMounted(() => {
  window.addEventListener('message', receive)
  if (props.tasks.length)
    void followImports()
  else if (!props.account)
    void prepare(props.ids)
})
onScopeDispose(() => {
  controller.abort()
  clearTimeout(timer)
  clearTimeout(expiry)
  code = ''
  window.removeEventListener('message', receive)
})
</script>

<template>
  <ZDialog :model-value="true" :title="t('accounts.quickLink.entry')" :description="results.length ? undefined : account?.name" width="36rem" @update:model-value="emit('close')">
    <div class="grid gap-3">
      <p class="text-z-sm text-z-text-secondary">
        {{ t('accounts.quickLink.hint') }}
      </p>
      <p v-if="waiting || busy" class="text-z-sm" role="status">
        {{ waiting ? t('accounts.quickLink.waiting') : t('common.status.loading') }}
      </p>
      <p v-if="skipped" class="text-z-warning-text">
        {{ t('accounts.quickLink.skipped') }}
      </p>
      <p v-if="notice" class="text-z-warning-text" role="alert">
        {{ notice }}
      </p>
      <ZButton v-if="!waiting && pending.size" :disabled="busy" @click="followImports">
        {{ t('common.actions.refresh') }}
      </ZButton>
      <template v-if="account && !results.length && !Object.keys(failures).length">
        <p class="text-z-sm">
          {{ t('accounts.quickLink.limit') }}
        </p>
        <ZButton type="primary" :loading="busy" @click="prepare(ids)">
          {{ t('accounts.quickLink.prepare') }}
        </ZButton>
      </template>
      <div v-for="(reason, id) in failures" :key="id" class="grid gap-2 rounded-z bg-z-fill-quaternary p-3">
        <p class="text-z-error-text">
          {{ reason }}
        </p>
        <code class="text-z-xs">{{ id }}</code>
        <ZButton :disabled="busy || waiting" @click="prepare([String(id)])">
          {{ t('common.actions.refresh') }}
        </ZButton>
      </div>
      <div v-for="r in results" :key="r.accountId" class="grid gap-3 rounded-z bg-z-fill-quaternary p-4">
        <strong class="break-all">{{ r.name }}</strong>
        <div class="grid grid-cols-[auto_1fr_auto] items-center gap-x-3 gap-y-2 text-z-sm">
          <span>{{ t('accounts.quickLink.group') }}</span><span class="min-w-0 break-all">{{ r.groupName }}</span><span class="text-z-success-text">{{ r.groupCreated ? t('accounts.quickLink.created') : t('accounts.quickLink.reuse') }}</span>
          <span>{{ t('accounts.quickLink.key') }}</span><span class="min-w-0 break-all">{{ r.keyName }}</span><span class="text-z-success-text">{{ r.keyCreated ? t('accounts.quickLink.created') : t('accounts.quickLink.reuse') }}</span>
        </div>
        <template v-if="!r.enabled || !r.routingReady">
          <p class="text-z-warning-text">
            {{ !r.enabled ? t('accounts.quickLink.disabled') : t('accounts.quickLink.routing') }}
          </p>
          <div class="flex gap-2">
            <ZButton v-if="!r.routingReady" @click="$router.push('/settings#session-routing')">
              {{ t('navigation.monitor.settings') }}
            </ZButton>
            <ZButton :disabled="busy || waiting" @click="prepare([r.accountId])">
              {{ t('common.actions.refresh') }}
            </ZButton>
          </div>
        </template>
        <a v-else-if="linked[r.accountId]" class="flex items-center gap-2 text-z-success-text" :href="`${monitor}?account_id=${linked[r.accountId]}`" target="_blank" rel="noopener">
          <CheckCircle2 class="size-4" />{{ t('accounts.quickLink.connected') }} #{{ linked[r.accountId] }} · {{ t('accounts.quickLink.view') }}
        </a>
        <template v-else>
          <div class="flex flex-wrap gap-2">
            <ZButton type="primary" :disabled="busy || waiting" @click="connect(r, false)">
              <ExternalLink class="size-4" />{{ t('accounts.quickLink.open') }}
            </ZButton>
            <ZButton :disabled="busy || waiting" @click="connect(r, true)">
              <Copy class="size-4" />{{ t('accounts.quickLink.copy') }}
            </ZButton>
          </div>
          <p class="text-z-xs text-z-text-secondary">
            {{ t('accounts.quickLink.codeHint') }}
          </p>
        </template>
      </div>
    </div>
    <template #footer>
      <ZButton @click="emit('close')">
        {{ t('common.actions.close') }}
      </ZButton>
    </template>
  </ZDialog>
</template>

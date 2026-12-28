<script setup lang="ts">
import type { Account } from '@/api'
import { ZButton, ZDialog, ZFormItem, ZSelect } from '@codex-proxy/ui'
import { computed, onScopeDispose, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { useCopyText } from '@/composables/useCopyText'
import { useProxyCatalog } from '@/composables/useProxyCatalog'
import { notification } from '@/plugins/notification'
import { countryName, proxyExitLocation } from '@/utils/proxyLocation'
import { openAiFlowState, useAccountAuthorization } from '../accounts/components/account-create-modal/useAccountAuthorization'

const props = defineProps<{ account: Account }>()
const emit = defineEmits<{ close: [] }>()
const { t } = useI18n({ useScope: 'global' })
const { proxies, loading } = useProxyCatalog()
const copy = useCopyText()
const proxyId = shallowRef(props.account.outboundProxyId ?? '')
const selected = computed(() => proxies.value.find(p => p.enabled && p.id === proxyId.value))
const options = computed(() => proxies.value.filter(p => p.enabled).map((p) => {
  const location = proxyExitLocation(p)
  return {
    value: p.id,
    label: [
      p.endpoint,
      location && countryName(location.country),
      p.lastTest?.exitIpv4,
      t('accounts.proxy.boundAccounts', { count: p.accountCount }),
    ].filter(Boolean).join(' · '),
  }
}))
const command = computed(() => {
  const p = selected.value
  if (!p || !/^(?:https?|socks5h?):\/\/[\w.:[\]-]+\/?$/u.test(p.endpoint))
    return ''
  const auth = p.hasAuthentication && p.endpoint.startsWith('socks5')
    ? ' --socks-auth'
    : ''
  return `python3 cpr-login.py '${window.location.origin}' --proxy '${p.endpoint}'${auth}`
})
const authorization = useAccountAuthorization(async () => {
  notification.success({
    message: t('navigation.ops.resumed'),
  })
  emit('close')
})
const { view, callback, busy } = authorization
const phase = shallowRef<'idle' | 'connecting' | 'waiting' | 'failed'>('idle')
const working = computed(() => busy.value || phase.value === 'connecting' || phase.value === 'waiting')
const controller = new AbortController()
let timer: ReturnType<typeof setTimeout>
onScopeDispose(() => {
  controller.abort()
  clearTimeout(timer)
})

function local(path: string, body: string) {
  return fetch(`http://127.0.0.1:1455/cpr/${path}`, {
    method: 'POST',
    body,
    credentials: 'omit',
    referrerPolicy: 'no-referrer',
    redirect: 'error',
    cache: 'no-store',
    signal: AbortSignal.any([
      controller.signal,
      AbortSignal.timeout(10000),
    ]),
  })
}

async function wait(state: string) {
  if (view.value.status === 'expired') {
    phase.value = 'idle'
    return
  }
  try {
    const response = await local('wait', state)
    if (response.status === 202) {
      timer = setTimeout(wait, 1500, state)
      return
    }
    if (!response.ok)
      throw new Error()
    callback.value = await response.text()
  }
  catch {
    phase.value = 'failed'
    return
  }
  phase.value = 'idle'
  if (!controller.signal.aborted && callback.value && !view.value.callbackError)
    await authorization.complete()
}

async function login() {
  const proxy = selected.value
  if (!proxy || working.value)
    return
  authorization.reset()
  phase.value = 'connecting'
  try {
    if (!(await local('ready', proxy.endpoint)).ok)
      throw new Error()
    const { id, name, provider } = props.account
    await authorization.start({
      start: {
        provider,
        name,
        accountId: id,
        outboundProxyId: proxy.id,
        resumeAfterLogin: true,
      },
    })
    const url = view.value.flow?.authorizationUrl
    if (!url || controller.signal.aborted) {
      phase.value = 'idle'
      return
    }
    const state = openAiFlowState(url)
    if (!state || !(await local('open', JSON.stringify({ url, proxy: proxy.endpoint }))).ok)
      throw new Error()
    phase.value = 'waiting'
    void wait(state)
  }
  catch {
    phase.value = 'failed'
  }
}
</script>

<template>
  <ZDialog :model-value="true" :title="t('navigation.ops.restart')" :description="account.email || account.name" width="36rem" @update:model-value="!busy && emit('close')">
    <div class="grid gap-3 text-z-sm">
      <ZFormItem :label="t('accounts.proxy.outboundTunnel')" required>
        <ZSelect v-model="proxyId" filterable :options="options" :disabled="loading || working" :aria-label="t('accounts.proxy.outboundTunnel')" @update:model-value="authorization.reset(); phase = 'idle'" />
      </ZFormItem>
      <p>{{ t('navigation.ops.proxyLoginHint') }}</p>
      <div v-if="command" class="rounded-z bg-z-bg-layout p-3">
        <div class="mb-2 flex items-center justify-between gap-2">
          <span>{{ t('navigation.ops.prepareHelper') }}</span>
          <ZButton size="small" @click="copy(command)">
            {{ t('common.actions.copy') }}
          </ZButton>
        </div>
        <code class="break-all">{{ command }}</code>
      </div>
      <p v-if="phase === 'failed' || view.callbackError" role="alert" class="text-z-error-text">
        {{ view.callbackError || t('navigation.ops.helperFailed') }}
      </p>
      <p v-else-if="phase === 'waiting' || view.status === 'completing'" role="status" class="text-z-primary-text">
        {{ view.status === 'completing' ? t('navigation.ops.checkingLogin') : t('navigation.ops.waitingLogin') }}
      </p>
    </div>
    <template #footer>
      <ZButton :disabled="busy" @click="emit('close')">
        {{ t('common.actions.cancel') }}
      </ZButton>
      <ZButton v-if="callback && !view.callbackError && view.status !== 'expired'" type="primary" :loading="busy" @click="authorization.complete()">
        {{ t('navigation.ops.retryVerification') }}
      </ZButton>
      <ZButton v-else type="primary" :disabled="!command || working" :loading="working" @click="login">
        {{ t('navigation.ops.loginThroughProxy') }}
      </ZButton>
    </template>
  </ZDialog>
</template>

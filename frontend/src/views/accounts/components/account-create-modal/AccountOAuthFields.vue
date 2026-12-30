<script setup lang="ts">
import type { AccountAuthorizationView } from './useAccountAuthorization'

import { ZButton, ZForm, ZFormItem, ZIconButton, ZScrollbar, ZTextarea } from '@codex-proxy/ui'
import { Copy, KeyRound } from '@lucide/vue'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useCopyText } from '@/composables/useCopyText'
import { useStatusClock } from '../account-status-badge/useStatusClock'
import { openAiFlowState } from './useAccountAuthorization'

const props = defineProps<{
  openai: boolean
  manualCallbackOnly?: boolean
  panelTitle: string
  panelDescription: string
  callbackLabel: string
  callbackPlaceholder: string
  disabled: boolean
  authorization: AccountAuthorizationView
}>()

const emit = defineEmits<{ regenerate: [] }>()

const { t } = useI18n({ useScope: 'global' })

const callback = defineModel<string>({ required: true })
const copyWithToast = useCopyText()
const authUrl = computed(() => props.authorization.flow?.authorizationUrl ?? '')
const now = useStatusClock()
const remaining = computed(() => {
  const flow = props.authorization.flow
  if (!flow)
    return ''
  const seconds = Math.max(0, Math.floor((Date.parse(flow.expiresAt) - now.value.getTime()) / 1000))
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
})
const officialUrl = computed(() => {
  if (!props.openai || props.authorization.status !== 'waiting' || !openAiFlowState(authUrl.value))
    return ''
  return authUrl.value
})
const origin = window.location.origin
const local = ref<'idle' | 'connecting' | 'waiting' | 'failed' | 'received'>('idle')

watch([
  officialUrl,
  callback,
  () => local.value === 'connecting' || local.value === 'waiting',
], ([url, value, active], _, cleanup) => {
  if (!url || value || !active) {
    if (active || (!url && !value))
      local.value = 'idle'
    return
  }
  const state = openAiFlowState(url)
  if (!state)
    return
  const controller = new AbortController()
  let timer: ReturnType<typeof setTimeout>
  cleanup(() => {
    controller.abort()
    clearTimeout(timer)
  })
  async function poll() {
    try {
      // 只在本机传递当前流程标识，不使用附带 CPR 会话的 API 客户端。
      const response = await fetch('http://127.0.0.1:1455/cpr/wait', {
        method: 'POST',
        body: state,
        signal: AbortSignal.any([
          controller.signal,
          AbortSignal.timeout(10000),
        ]),
        credentials: 'omit',
        referrerPolicy: 'no-referrer',
        redirect: 'error',
        cache: 'no-store',
      })
      if (controller.signal.aborted)
        return
      if (response.status === 202) {
        local.value = 'waiting'
        timer = setTimeout(poll, 1500)
        return
      }
      const result = response.status === 200
        ? await response.text()
        : ''
      if (!controller.signal.aborted && !callback.value && officialUrl.value === url) {
        if (result.startsWith('http://127.0.0.1:1455/auth/callback?')) {
          callback.value = result
          local.value = 'received'
        }
        else {
          local.value = 'failed'
        }
      }
    }
    catch {
      if (!controller.signal.aborted)
        local.value = 'failed'
    }
  }
  void poll()
})
</script>

<template>
  <div class="flex flex-col gap-4">
    <div class="rounded-z bg-z-fill-quaternary px-4 py-3">
      <div class="flex items-start gap-3">
        <div
          class="mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-z bg-z-bg-container text-z-primary-text"
        >
          <KeyRound class="size-4" />
        </div>
        <div class="min-w-0 flex-1">
          <p class="m-0 text-z font-bold text-z-text">
            {{ panelTitle }}
          </p>
          <p class="m-0 mt-1 text-z-sm leading-[1.55] font-medium text-z-text-secondary">
            {{ openai && !manualCallbackOnly ? t('navigation.ops.guide') : panelDescription }}
          </p>
        </div>
      </div>
    </div>

    <ZButton
      v-if="!manualCallbackOnly"
      class="self-start"
      :loading="authorization.status === 'starting'"
      :disabled="disabled"
      @click="emit('regenerate')"
    >
      {{ authUrl ? t('accounts.onboarding.regenerateAuthorizationLink') : t('accounts.onboarding.generateAuthorizationLink') }}
    </ZButton>

    <div v-if="!manualCallbackOnly && officialUrl && !callback" class="flex flex-col items-start gap-2 text-z-sm">
      <ZButton v-if="local === 'waiting' || local === 'connecting'" size="small" @click="local = 'idle'">
        {{ t('navigation.ops.stopLocal') }}
      </ZButton>
      <ZButton v-else size="small" @click="local = 'connecting'">
        {{ t('navigation.ops.local') }}
      </ZButton>
      <span v-if="local === 'waiting'" role="status" class="text-z-success-text">{{ t('navigation.ops.localReady') }}</span>
      <span v-else-if="local === 'connecting'" role="status">{{ t('common.status.loading') }}</span>
      <span v-else-if="local === 'failed'" role="alert" class="text-z-warning-text">{{ t('navigation.ops.localFailed') }}</span>
      <span v-else class="text-z-text-secondary">{{ t('navigation.ops.localHint', { origin }) }}</span>
    </div>
    <a
      v-if="officialUrl && local !== 'received'"
      class="self-start font-medium text-z-primary-text underline"
      :href="officialUrl" target="_blank" rel="noopener noreferrer" referrerpolicy="no-referrer"
    >
      {{ t('navigation.ops.browser') }}
    </a>
    <p v-if="openai && authorization.status === 'expired'" role="alert" class="text-z-sm text-z-warning-text">
      {{ t('accounts.onboarding.authorizationExpired') }}
    </p>
    <p v-else-if="openai && authorization.status === 'waiting'" class="text-z-sm text-z-text-secondary">
      {{ t('navigation.ops.remaining', { time: remaining }) }}
    </p>
    <ZForm v-if="!manualCallbackOnly && authUrl && (!openai || authorization.status !== 'expired')">
      <ZFormItem :label="t('accounts.onboarding.authorizationLink')">
        <template #extra>
          <ZIconButton
            size="small"
            :aria-label="t('accounts.onboarding.copyLink')"
            :disabled="disabled"
            @click="copyWithToast(authUrl, { successText: t('accounts.onboarding.authorizationLinkCopied') })"
          >
            <Copy class="size-3.5" />
          </ZIconButton>
        </template>
        <ZScrollbar :key="authorization.flow?.flowId" max-height="92px" :inert="authorization.status === 'starting'">
          <div class="rounded-z bg-(--z-input-bg) px-3.5 py-3 shadow-z-tertiary">
            <pre
              class="m-0 whitespace-pre-wrap wrap-break-word font-mono text-z-sm leading-[1.6] font-emphasis text-z-text-secondary"
              v-text="authUrl"
            />
          </div>
        </ZScrollbar>
      </ZFormItem>
    </ZForm>

    <ZForm v-if="authorization.flow && (!openai || authorization.status !== 'expired')">
      <ZFormItem :label="callbackLabel" required>
        <ZTextarea
          v-if="local !== 'received' || authorization.callbackError"
          v-model="callback"
          autocomplete="off"
          :spellcheck="false"
          :aria-label="callbackLabel"
          :rows="4"
          :placeholder="callbackPlaceholder"
          :disabled="disabled"
        />
        <p v-if="openai && callback.trim()" role="status" class="mt-2 text-z-sm" :class="authorization.callbackError ? 'text-z-error-text' : 'text-z-success-text'">
          {{ authorization.callbackError || t('navigation.ops.matched') }}
        </p>
      </ZFormItem>
    </ZForm>
  </div>
</template>

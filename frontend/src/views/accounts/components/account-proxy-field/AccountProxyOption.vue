<script setup lang="ts">
import type { SelectOption } from '@codex-proxy/ui/select'
import type { OutboundProxyRecord, OutboundProxyTest } from '@/api'
import { ZTag, ZTooltip } from '@codex-proxy/ui'
import { useElementVisibility } from '@vueuse/core'
import { computed, shallowRef, useTemplateRef, watchEffect } from 'vue'
import { useI18n } from 'vue-i18n'
import { countryFlagUrl, countryName, proxyExitLocation, proxyExitUnavailableLabel } from '@/utils/proxyLocation'
import AccountProxyTestBadge from './AccountProxyTestBadge.vue'

export interface ProxyOption extends SelectOption {
  proxy?: OutboundProxyRecord
}

const props = defineProps<{
  bindings?: string
  option: ProxyOption
  result?: OutboundProxyTest | null
  inOption?: boolean
  disabled?: boolean
}>()
const emit = defineEmits<{ visible: [proxyId: string] }>()
const { t } = useI18n({ useScope: 'global' })
const visible = useElementVisibility(useTemplateRef('root'))
watchEffect(() => {
  const proxy = props.option.proxy
  if (visible.value && proxy?.accountCount)
    emit('visible', proxy.id)
})
const muted = computed(() => props.disabled || props.option.disabled)
const location = computed(() => props.option.proxy && proxyExitLocation(props.option.proxy))
const country = computed(() => location.value?.country)
const region = computed(() => location.value
  ? `${countryName(location.value.country)} · ${location.value.city}`
  : props.option.proxy && proxyExitUnavailableLabel(props.option.proxy))
const flag = computed(() => country.value && countryFlagUrl(country.value))
const countLabel = computed(() => t('accounts.proxy.boundAccounts', { count: props.option.proxy?.accountCount }))
const countAnchor = shallowRef<HTMLElement>()

// 浮层与数字分开挂载，避免浮层截获下拉项的选择点击
function showCount(event: Event) {
  countAnchor.value = event.currentTarget as HTMLElement
}
</script>

<template>
  <span ref="root" class="@container flex min-w-0 flex-1 items-center gap-2">
    <img v-if="country && flag" :src="flag" :alt="countryName(country)" class="size-4.5 shrink-0" loading="lazy" decoding="async">
    <span class="flex min-w-0 flex-1 items-center gap-x-2 gap-y-0.5 @max-xs:flex-wrap">
      <span class="min-w-0 truncate" :class="{ 'max-w-1/2 shrink-0': option.description || option.proxy }">{{ option.label }}</span>
      <span v-if="option.description" class="min-w-0 truncate font-normal @max-xs:text-z-xs" :class="[muted ? 'text-z-text-disabled' : 'text-z-text-tertiary', { '@max-xs:hidden': option.proxy && !inOption, '@max-xs:order-last @max-xs:w-full': option.proxy && inOption }]">
        {{ option.description }}
      </span>
      <span v-if="option.proxy" class="min-w-0 truncate text-z-xs @max-xs:flex-1 @xs:max-w-1/4 @xs:shrink-0">{{ region }}</span>
      <span v-if="option.proxy" class="min-w-0 truncate text-z-xs font-normal text-z-text-secondary @max-xs:w-full">
        {{ option.proxy.accountCount ? bindings : t('proxies.assignment.noAccounts') }}
      </span>
    </span>
    <span v-if="option.proxy || result?.success" class="flex shrink-0 items-center gap-2 @max-xs:flex-col @max-xs:items-end @max-xs:gap-0">
      <component
        :is="inOption ? 'span' : 'button'" v-if="option.proxy"
        :type="inOption ? undefined : 'button'" :disabled="!inOption && disabled"
        class="pointer-events-auto inline-flex rounded-z border-0 bg-transparent p-0 focus-visible:outline-2 focus-visible:outline-z-control-outline"
        :class="inOption ? 'cursor-inherit' : 'cursor-help'"
        @pointerenter="$event.pointerType !== 'touch' && showCount($event)" @pointerleave="countAnchor = undefined"
        @focus="showCount" @blur="countAnchor = undefined" @click="!inOption && showCount($event)"
      >
        <ZTag
          size="small" :disabled="muted" class="min-w-5! justify-center tabular-nums @max-xs:min-h-4! @max-xs:py-0!"
          :class="{ 'bg-z-purple-container-strong! text-z-purple-on-container!': !muted }"
        >
          <span class="sr-only">{{ countLabel }}</span>
          <span aria-hidden="true">{{ option.proxy.accountCount }}</span>
        </ZTag>
      </component>
      <ZTooltip
        v-if="countAnchor" visible virtual-triggering :trigger="[]" :virtual-ref="countAnchor" placement="top" effect="light" :offset="6"
        :content="bindings ? `${countLabel} · ${bindings}` : countLabel" popper-class="px-3! py-2!" @update:visible="!$event && (countAnchor = undefined)"
      />
      <AccountProxyTestBadge class="pointer-events-auto" :result="result" :in-option="inOption" />
    </span>
  </span>
</template>

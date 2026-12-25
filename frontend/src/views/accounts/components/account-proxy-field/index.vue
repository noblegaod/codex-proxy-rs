<script setup lang="ts">
import type { ProxyOption } from './AccountProxyOption.vue'
import { ZFormItem, ZIconButton, ZSelect } from '@codex-proxy/ui'
import { Wifi } from '@lucide/vue'

import { computed, shallowReactive, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { getProxyAccounts } from '@/api'
import { useProxyCatalog } from '@/composables/useProxyCatalog'
import AccountProxyOption from './AccountProxyOption.vue'
import { useAccountProxyTest } from './useAccountProxyTest'

const props = withDefaults(defineProps<{ accountId?: string, currentProxyId?: string | null, endpoint?: string | null, disabled?: boolean, preserve?: boolean, formProp: string }>(), { preserve: true })

const { t } = useI18n({ useScope: 'global' })

const mode = defineModel<string>('mode', { required: true })
const proxyId = defineModel<string>('proxyId', { required: true })
const { proxies, loading, loadProxies } = useProxyCatalog()
// 已选项和下拉项共享可见代理的查询，目录刷新后重新读取绑定
const bindings = shallowReactive(new Map<string, string>())
let controller: AbortController
watch(proxies, (_current, _previous, onCleanup) => {
  bindings.clear()
  controller = new AbortController()
  onCleanup(() => controller.abort())
}, { immediate: true })

async function loadBindings(proxyId: string) {
  if (bindings.has(proxyId))
    return
  const { signal } = controller
  bindings.set(proxyId, t('common.status.loading'))
  try {
    const names: string[] = []
    for (let page = 1; ; page++) {
      const result = await getProxyAccounts({ proxyId, page, pageSize: 200 }, { signal, silent: true })
      if (signal.aborted)
        return
      names.push(...result.items.map(account => account.name))
      if (page >= result.page.totalPages)
        break
    }
    bindings.set(proxyId, names.join(' · '))
  }
  catch {
    if (!signal.aborted)
      bindings.set(proxyId, t('common.status.failed'))
  }
}

// 按绑定 ID 识别代理，避免相同脱敏地址下的不同认证配置被误认
const currentSelection = computed(() => props.currentProxyId || (props.endpoint ? 'preserve' : 'deployment'))
const options = computed<ProxyOption[]>(() => [
  ...(props.preserve && !props.accountId
    ? [
        {
          label: t('accounts.proxy.keepCurrent'),
          value: 'preserve',
          description: t('accounts.proxy.keepExisting'),
        },
      ]
    : []),
  ...(props.preserve && props.accountId && props.endpoint && !proxies.value.some(proxy => proxy.id === props.currentProxyId)
    ? [
        { label: props.endpoint, value: currentSelection.value },
      ]
    : []),
  {
    label: t('accounts.proxy.deploymentDefault'),
    value: 'deployment',
    description: t('accounts.proxy.deploymentDefaultHelp'),
  },
  ...proxies.value.map(proxy => ({
    proxy,
    label: `${proxy.name.trim() || proxy.endpoint}${!proxy.enabled
      ? t('accounts.proxy.disabledSuffix')
      : proxy.lastTest?.success
        ? ''
        : proxy.lastTest
          ? t('accounts.proxy.testFailed')
          : t('accounts.proxy.notTested')}`,
    value: proxy.id,
    description: proxy.name.trim()
      ? proxy.endpoint
      : undefined,
    disabled: !proxy.enabled,
  })),
])
const selection = computed({
  get: () => mode.value === 'proxy'
    ? proxyId.value
    : mode.value === 'preserve' && props.accountId
      ? currentSelection.value
      : mode.value,
  set: (value: string) => {
    // 显示已绑定代理，未改选择时仍省略写入，保留禁用代理及仅地址配置
    const nextMode = props.preserve && props.accountId && value === currentSelection.value
      ? 'preserve'
      : value === 'preserve' || value === 'deployment'
        ? value
        : 'proxy'
    mode.value = nextMode
    proxyId.value = nextMode === 'proxy'
      ? value
      : ''
  },
})
const selectedOption = computed(() => options.value.find(option => option.value === selection.value))
const selectedProxy = computed(() => selectedOption.value?.proxy)
// 目录刷新只禁用测试入口，不改变目标，避免清除版本冲突提示
const testTarget = computed(() => {
  if (props.disabled)
    return null
  // 禁用代理的账号使用部署默认出口，不把该代理自身的测试结果当成账号出口
  if (selection.value === 'deployment' || selectedProxy.value?.enabled === false)
    return 'deployment' as const
  return selectedProxy.value ?? null
})
const { result, defaultResult, testing, test } = useAccountProxyTest({
  target: () => testTarget.value,
  accountId: () => props.accountId,
  onConflict: loadProxies,
  onTested: (record) => {
    proxies.value = proxies.value.map(proxy => proxy.id === record.id
      ? record
      : proxy)
  },
})
// 代理复用目录中的最近测试，部署默认出口结果只保留在当前账号的编辑过程
function optionTest(option?: ProxyOption) {
  if (option?.value === 'deployment')
    return defaultResult.value
  return option?.proxy?.enabled ? option.proxy.lastTest : null
}
const selectedTest = computed(() => result.value ?? (testTarget.value === 'deployment'
  ? defaultResult.value
  : optionTest(selectedOption.value)))
const testHint = computed(() => selectedProxy.value?.enabled === false
  ? t('accounts.proxy.disabledUsesDefault')
  : selection.value !== 'deployment' && !selectedProxy.value
    ? t('accounts.proxy.selectToTest')
    : null)
</script>

<template>
  <ZFormItem :prop="formProp" :show-message="false" :label="t('accounts.proxy.outboundTunnel')">
    <div class="grid w-full min-w-0 gap-1.5">
      <div class="flex min-w-0 gap-2">
        <div class="relative min-w-0 flex-1">
          <!-- ZSelect 只有下拉项插槽，保留触发按钮和箭头，选中内容与下拉项共用布局 -->
          <ZSelect
            v-model="selection" class="w-full" :class="{ '[&_[role=combobox]+div]:invisible': selectedOption }"
            :options="options" :disabled="disabled || loading" :aria-label="t('accounts.proxy.outboundTunnel')"
          >
            <template #option="{ option }">
              <AccountProxyOption :option="option" :result="optionTest(option)" :bindings="bindings.get(option.value)" in-option @visible="loadBindings" />
            </template>
          </ZSelect>
          <AccountProxyOption
            v-if="selectedOption"
            class="pointer-events-none absolute inset-y-0 right-9 left-3.5 text-z leading-none font-emphasis"
            :class="disabled || loading ? 'text-z-text-disabled' : 'text-z-text'"
            :option="selectedOption" :bindings="bindings.get(selectedOption.value)" :result="selectedTest" :disabled="disabled || loading" @visible="loadBindings"
          />
        </div>
        <ZIconButton class="shrink-0" :disabled="testing || loading || !testTarget" :aria-label="t('accounts.proxy.testExit')" @click="test">
          <Wifi class="size-4" />
        </ZIconButton>
      </div>
      <p v-if="testHint" class="m-0 text-z-xs text-z-text-secondary">
        {{ testHint }}
      </p>
    </div>
  </ZFormItem>
</template>

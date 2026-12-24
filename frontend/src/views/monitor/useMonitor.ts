import type { MonitorRequest, MonitorSnapshot } from '@/api'
import { computed, onMounted, onScopeDispose, shallowRef, watch } from 'vue'
import { getAccounts, getLiveMonitor } from '@/api'
import { requiresAuthorization } from '../credential-ops/renewal'

export function isFailure(row: MonitorRequest) {
  return row.stage === 'failed' || row.stage === 'incomplete' || row.stage === 'rejected'
}

export function isQueued(row: MonitorRequest) {
  return row.stage === 'key_queue' || row.stage === 'account_queue'
}

export function useMonitor() {
  const minutes = shallowRef(15)
  const auto = shallowRef(true)
  const snapshot = shallowRef<MonitorSnapshot>()
  const loading = shallowRef(false)
  const stale = shallowRef(false)
  const logins = shallowRef<number>()
  const unavailable = shallowRef(false)
  let lastCheck = 0
  let checking = false
  const lifetime = new AbortController()
  let controller: AbortController | undefined
  let timer: ReturnType<typeof setInterval>

  // 授权状态与请求采样独立；每分钟仅检查异常账号，不触发巡检或令牌刷新。
  async function checkAuthorization() {
    if (checking || Date.now() - lastCheck < 60_000)
      return
    checking = true
    lastCheck = Date.now()
    const { signal } = lifetime
    try {
      let count = 0
      for (let page = 1; !signal.aborted; page++) {
        const result = await getAccounts({
          provider: 'openai',
          status: 'error',
          page,
          pageSize: 100,
        }, { signal, silent: true })
        count += result.items.filter(requiresAuthorization).length
        if (page >= result.page.totalPages)
          break
      }
      logins.value = count
      unavailable.value = false
    }
    catch {
      if (!signal.aborted)
        unavailable.value = true
    }
    finally {
      checking = false
    }
  }

  async function refresh() {
    controller?.abort()
    controller = new AbortController()
    const { signal } = controller
    loading.value = true
    void checkAuthorization()
    try {
      const result = await getLiveMonitor(minutes.value, { signal, silent: true })
      if (!signal.aborted) {
        snapshot.value = result
        stale.value = false
      }
    }
    catch {
      if (!signal.aborted)
        stale.value = true
    }
    finally {
      if (!signal.aborted)
        loading.value = false
    }
  }

  function tick() {
    if (auto.value && !loading.value && !document.hidden)
      void refresh()
  }

  watch(minutes, () => {
    snapshot.value = undefined
    void refresh()
  })
  watch(auto, tick)
  onMounted(() => {
    tick()
    timer = setInterval(tick, 5000)
    document.addEventListener('visibilitychange', tick)
  })
  onScopeDispose(() => {
    clearInterval(timer)
    document.removeEventListener('visibilitychange', tick)
    controller?.abort()
    lifetime.abort()
  })

  const requests = computed(() => (snapshot.value?.requests ?? []).slice().sort((a, b) =>
    Number(b.finishedAt === null) - Number(a.finishedAt === null) || b.startedAt - a.startedAt))
  return {
    requests,
    minutes,
    snapshot,
    loading,
    stale,
    auto,
    logins,
    unavailable,
    refresh,
  }
}

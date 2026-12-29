//! 停止登记并排空在途执行，超时后取消剩余执行，等待终态、费用和并发释放交接

use super::{LiveRequest, LiveSnapshot};
use crate::{engine::ModelRequestId, lifecycle::CancellationToken};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::SystemTime,
};

#[derive(Default)]
pub(super) struct ExecutionDrain {
    state: Mutex<State>,
    pub(super) draining: CancellationToken,
    drained: CancellationToken,
}

#[derive(Default)]
struct State {
    closing: bool,
    active: HashMap<ModelRequestId, (CancellationToken, Arc<LiveRequest>)>,
    recent: VecDeque<(SystemTime, Arc<LiveRequest>)>,
    evicted_at: Option<SystemTime>,
}

pub(super) struct ExecutionGuard {
    drain: Arc<ExecutionDrain>,
    request_id: ModelRequestId,
}

impl ExecutionDrain {
    pub(super) fn register(
        self: &Arc<Self>,
        request_id: &ModelRequestId,
        cancellation: &CancellationToken,
        live: Arc<LiveRequest>,
    ) -> Option<ExecutionGuard> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closing {
            return None;
        }
        let previous = state
            .active
            .insert(request_id.clone(), (cancellation.clone(), live));
        debug_assert!(previous.is_none(), "model request IDs must be unique");
        Some(ExecutionGuard {
            drain: Arc::clone(self),
            request_id: request_id.clone(),
        })
    }

    pub(super) fn snapshot(&self, since: SystemTime) -> LiveSnapshot {
        // 只在锁内复制引用，逐条读取、序列化时不阻塞登记和退出。
        let (rows, evicted_at) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rows = state
                .active
                .values()
                .map(|(_, row)| Arc::clone(row))
                .chain(
                    state
                        .recent
                        .iter()
                        .rev()
                        .take_while(|(at, _)| *at >= since)
                        .map(|(_, row)| Arc::clone(row)),
                )
                .collect::<Vec<_>>();
            (rows, state.evicted_at)
        };
        LiveSnapshot {
            requests: rows
                .iter()
                .map(|row| row.snapshot())
                .filter(|row| row.finished_at.is_none() || row.started_at >= since)
                .collect(),
            evicted_at,
        }
    }

    pub(super) async fn close(&self, cancel: bool) {
        // 关入口与获取在途集合共用一次加锁，唤醒执行任务时不持锁
        let (empty, active) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.closing = true;
            let active = if cancel {
                state
                    .active
                    .values()
                    .map(|(cancel, _)| cancel.clone())
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            (state.active.is_empty(), active)
        };
        self.draining.cancel();
        if empty {
            self.drained.cancel();
        }
        for cancellation in active {
            cancellation.cancel();
        }
        self.drained.cancelled().await;
    }
}

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        let mut state = self
            .drain
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, row)) = state.active.remove(&self.request_id) {
            row.close();
            if state.recent.len() >= 2000 {
                state.evicted_at = state.recent.pop_front().map(|(at, _)| at);
            }
            state.recent.push_back((SystemTime::now(), row));
        }
        if state.closing && state.active.is_empty() {
            drop(state);
            self.drain.drained.cancel();
        }
    }
}

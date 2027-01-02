use std::sync::Arc;

use serde::Serialize;
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkGateState {
    pub busy: bool,
    pub accepting: bool,
    pub source: String,
    pub work_id: String,
}

impl WorkGateState {
    fn idle() -> Self {
        Self {
            busy: false,
            accepting: true,
            source: String::new(),
            work_id: String::new(),
        }
    }
}

#[derive(Clone)]
pub struct DeviceWorkGate {
    semaphore: Arc<Semaphore>,
    state: watch::Sender<WorkGateState>,
}

impl Default for DeviceWorkGate {
    fn default() -> Self {
        let (state, _) = watch::channel(WorkGateState::idle());
        Self {
            semaphore: Arc::new(Semaphore::new(1)),
            state,
        }
    }
}

impl DeviceWorkGate {
    pub fn subscribe(&self) -> watch::Receiver<WorkGateState> {
        self.state.subscribe()
    }

    pub fn current(&self) -> WorkGateState {
        self.state.borrow().clone()
    }

    pub fn begin_drain(&self) {
        self.state.send_modify(|state| {
            state.accepting = false;
            if !state.busy {
                state.busy = true;
                state.source = "node-control".to_string();
                state.work_id = "draining".to_string();
            }
        });
    }

    pub fn resume(&self) {
        self.state.send_modify(|state| {
            state.accepting = true;
            if state.source == "node-control" {
                *state = WorkGateState::idle();
            }
        });
    }

    pub fn is_accepting(&self) -> bool {
        self.state.borrow().accepting
    }

    /// Wait for the current work to end. Use this after `begin_drain`, when
    /// `acquire` would wait for the gate to accept work again.
    pub async fn wait_until_drained(&self) {
        let permit = self
            .semaphore
            .acquire()
            .await
            .expect("device work gate never closes");
        drop(permit);
    }

    pub async fn acquire(&self, source: &str, work_id: &str) -> WorkPermit {
        let mut updates = self.subscribe();
        loop {
            while !updates.borrow_and_update().accepting {
                updates
                    .changed()
                    .await
                    .expect("device work gate never closes");
            }
            let permit = self
                .semaphore
                .clone()
                .acquire_owned()
                .await
                .expect("device work gate never closes");
            let accepted = self.state.send_if_modified(|state| {
                if !state.accepting {
                    return false;
                }
                *state = WorkGateState {
                    busy: true,
                    accepting: true,
                    source: source.to_string(),
                    work_id: work_id.to_string(),
                };
                true
            });
            if accepted {
                return WorkPermit {
                    gate: self.clone(),
                    _permit: permit,
                };
            }
            drop(permit);
        }
    }

    pub fn try_acquire(&self, source: &str, work_id: &str) -> Option<WorkPermit> {
        if !self.is_accepting() {
            return None;
        }
        let permit = self.semaphore.clone().try_acquire_owned().ok()?;
        let accepted = self.state.send_if_modified(|state| {
            if !state.accepting {
                return false;
            }
            *state = WorkGateState {
                busy: true,
                accepting: true,
                source: source.to_string(),
                work_id: work_id.to_string(),
            };
            true
        });
        if !accepted {
            return None;
        }
        Some(WorkPermit {
            gate: self.clone(),
            _permit: permit,
        })
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn try_reserve_update(&self) -> Option<WorkPermit> {
        let permit = self.semaphore.clone().try_acquire_owned().ok()?;
        self.state.send_modify(|state| {
            state.busy = true;
            state.source = "node-update".to_string();
            state.work_id = "updating".to_string();
        });
        Some(WorkPermit {
            gate: self.clone(),
            _permit: permit,
        })
    }
}

pub struct WorkPermit {
    gate: DeviceWorkGate,
    _permit: OwnedSemaphorePermit,
}

impl Drop for WorkPermit {
    fn drop(&mut self) {
        self.gate.state.send_modify(|state| {
            if state.accepting {
                *state = WorkGateState::idle();
            } else {
                state.busy = true;
                state.source = "node-control".to_string();
                state.work_id = "draining".to_string();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serializes_relay_work() {
        let gate = DeviceWorkGate::default();
        let first = gate.acquire("relay", "tool-1").await;
        assert_eq!(gate.current().source, "relay");

        let waiting_gate = gate.clone();
        let waiter = tokio::spawn(async move {
            let _permit = waiting_gate.acquire("relay", "graph-1").await;
            waiting_gate.current()
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());

        drop(first);
        let state = waiter.await.expect("waiter completes");
        assert_eq!(state.source, "relay");
        assert_eq!(state.work_id, "graph-1");
    }

    #[tokio::test]
    async fn drain_stays_busy_after_active_work_finishes() {
        let gate = DeviceWorkGate::default();
        let active = gate.acquire("relay", "tool-1").await;
        gate.begin_drain();
        assert!(!gate.is_accepting());
        assert_eq!(gate.current().source, "relay");
        drop(active);
        assert_eq!(gate.current().source, "node-control");
        assert_eq!(gate.current().work_id, "draining");
        gate.resume();
        assert!(!gate.current().busy);
        assert!(gate.is_accepting());
    }

    #[tokio::test]
    async fn queued_acquire_does_not_start_during_drain() {
        let gate = DeviceWorkGate::default();
        let active = gate.acquire("relay", "active").await;
        let queued_gate = gate.clone();
        let queued = tokio::spawn(async move { queued_gate.acquire("relay", "queued").await });
        tokio::task::yield_now().await;
        gate.begin_drain();
        drop(active);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            !queued.is_finished(),
            "queued work must not start while draining"
        );
        gate.resume();
        drop(queued.await.unwrap());
    }

    #[tokio::test]
    async fn waiting_for_a_drain_ends_with_the_active_work() {
        let limit = std::time::Duration::from_secs(5);
        let gate = DeviceWorkGate::default();
        let active = gate.acquire("relay", "active").await;
        let queued_gate = gate.clone();
        let queued = tokio::spawn(async move { queued_gate.acquire("relay", "queued").await });
        tokio::task::yield_now().await;
        gate.begin_drain();

        let drained = gate.wait_until_drained();
        tokio::pin!(drained);
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut drained)
            .await
            .expect_err("active work is still running");
        drop(active);
        tokio::time::timeout(limit, drained)
            .await
            .expect("active work ended");

        assert!(!queued.is_finished(), "queued work must not start");
        assert!(!gate.is_accepting());
        assert_eq!(gate.current().work_id, "draining");
        tokio::time::timeout(limit, gate.wait_until_drained())
            .await
            .expect("an idle gate is already drained");
        queued.abort();
    }

    #[test]
    fn immediate_acquire_rejects_busy_and_draining_gate() {
        let gate = DeviceWorkGate::default();
        let active = gate
            .try_acquire("relay", "asr-stream-1")
            .expect("idle gate accepts live ASR");
        assert!(gate.try_acquire("relay", "asr-stream-2").is_none());
        drop(active);

        gate.begin_drain();
        assert!(gate.try_acquire("relay", "asr-stream-3").is_none());
    }

    #[test]
    fn update_waits_for_active_work_and_keeps_the_gate_reserved() {
        let gate = DeviceWorkGate::default();
        let active = gate.try_acquire("relay", "graph-1").unwrap();
        assert!(gate.try_reserve_update().is_none());

        gate.begin_drain();
        drop(active);
        let update = gate.try_reserve_update().unwrap();
        assert!(!gate.is_accepting());
        gate.resume();
        assert_eq!(gate.current().work_id, "updating");
        assert!(gate.try_acquire("relay", "graph-2").is_none());

        drop(update);
        assert!(gate.try_acquire("relay", "graph-2").is_some());
    }
}

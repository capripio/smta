use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::parser::VmtaConfig;

const RATE_WINDOW: StdDuration = StdDuration::from_secs(3600);

#[derive(Debug)]
pub struct VmtaRotator {
    vmtas: Vec<Arc<VmtaConfig>>,
    domain_pins: HashMap<String, String>, // domain -> vmta name
    counters: Vec<AtomicUsize>,
    weighted_index: Vec<usize>, // expanded by weight
    global_counter: AtomicUsize,
    send_log: Vec<Mutex<VecDeque<Instant>>>, // per-vmta timestamps within the last hour
    connection_slots: Vec<Option<Arc<Semaphore>>>, // per-vmta max_connections cap
}

impl VmtaRotator {
    pub fn new(
        vmtas: HashMap<String, VmtaConfig>,
        domain_pins: HashMap<String, String>,
    ) -> Self {
        let vmtas: Vec<Arc<VmtaConfig>> = vmtas
            .into_values()
            .filter(|v| v.enabled)
            .map(Arc::new)
            .collect();

        let counters = vmtas.iter().map(|_| AtomicUsize::new(0)).collect();
        let send_log = vmtas.iter().map(|_| Mutex::new(VecDeque::new())).collect();
        let connection_slots = vmtas
            .iter()
            .map(|v| v.max_connections.map(|n| Arc::new(Semaphore::new(n.max(1) as usize))))
            .collect();

        // Build weighted index
        let mut weighted_index = Vec::new();
        for (i, vmta) in vmtas.iter().enumerate() {
            let weight = vmta.weight.unwrap_or(1) as usize;
            for _ in 0..weight {
                weighted_index.push(i);
            }
        }

        Self {
            vmtas,
            domain_pins,
            counters,
            weighted_index,
            global_counter: AtomicUsize::new(0),
            send_log,
            connection_slots,
        }
    }

    /// Drops send timestamps older than the rate window and reports whether `idx` still
    /// has budget left under its configured `max_msg_rate`.
    fn is_within_rate(&self, idx: usize) -> bool {
        let Some(max_rate) = self.vmtas[idx].max_msg_rate else {
            return true;
        };
        let mut log = self.send_log[idx].lock().unwrap();
        let cutoff = Instant::now() - RATE_WINDOW;
        while log.front().is_some_and(|t| *t < cutoff) {
            log.pop_front();
        }
        (log.len() as u32) < max_rate
    }

    /// Records an outbound send attempt against a VMTA's hourly rate budget. Call this
    /// once per real delivery attempt (not for informational/labelling picks).
    pub fn record_send(&self, vmta_name: &str) {
        if let Some(idx) = self.vmtas.iter().position(|v| v.name == vmta_name) {
            self.send_log[idx].lock().unwrap().push_back(Instant::now());
        }
    }

    /// Acquires a concurrency slot for the given VMTA if `max_connections` is configured,
    /// waiting for one to free up if the cap is currently exhausted. Returns `None` when
    /// the VMTA has no cap configured (unlimited) or is unknown.
    pub async fn acquire_connection_slot(&self, vmta_name: &str) -> Option<OwnedSemaphorePermit> {
        let idx = self.vmtas.iter().position(|v| v.name == vmta_name)?;
        let sem = self.connection_slots[idx].as_ref()?.clone();
        sem.acquire_owned().await.ok()
    }

    /// Pick a VMTA for sending. Domain pins take priority, else weighted round-robin;
    /// either path skips VMTAs that are currently over their configured `max_msg_rate`,
    /// falling back to rotation (or `None` if every VMTA is at capacity).
    pub fn pick(&self, domain: &str) -> Option<&VmtaConfig> {
        if self.vmtas.is_empty() {
            return None;
        }

        // Check domain pin
        if let Some(pinned_name) = self.domain_pins.get(domain) {
            if let Some(idx) = self
                .vmtas
                .iter()
                .position(|v| &v.name == pinned_name && v.enabled)
            {
                if self.is_within_rate(idx) {
                    return Some(self.vmtas[idx].as_ref());
                }
                // Pinned VMTA is at its rate cap — fall through to weighted rotation
                // rather than stalling delivery entirely.
            }
        }

        // Weighted round-robin, skipping any VMTA currently over its rate limit.
        if self.weighted_index.is_empty() {
            return None;
        }
        let len = self.weighted_index.len();
        for _ in 0..len {
            let idx = self.global_counter.fetch_add(1, Ordering::Relaxed) % len;
            let vmta_idx = self.weighted_index[idx];
            if self.is_within_rate(vmta_idx) {
                self.counters[vmta_idx].fetch_add(1, Ordering::Relaxed);
                return Some(self.vmtas[vmta_idx].as_ref());
            }
        }
        None
    }

    pub fn stats(&self) -> Vec<VmtaStat> {
        self.vmtas
            .iter()
            .enumerate()
            .map(|(i, v)| VmtaStat {
                name: v.name.clone(),
                ip: v.ip.clone(),
                enabled: v.enabled,
                messages_sent: self.counters[i].load(Ordering::Relaxed) as u64,
                weight: v.weight.unwrap_or(1),
                max_msg_rate: v.max_msg_rate,
            })
            .collect()
    }
}

#[derive(Debug, serde::Serialize)]
pub struct VmtaStat {
    pub name: String,
    pub ip: String,
    pub enabled: bool,
    pub messages_sent: u64,
    pub weight: u32,
    pub max_msg_rate: Option<u32>,
}

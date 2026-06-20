use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::config::parser::VmtaConfig;

#[derive(Debug)]
pub struct VmtaRotator {
    vmtas: Vec<Arc<VmtaConfig>>,
    domain_pins: HashMap<String, String>, // domain -> vmta name
    counters: Vec<AtomicUsize>,
    weighted_index: Vec<usize>, // expanded by weight
    global_counter: AtomicUsize,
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
        }
    }

    /// Pick a VMTA for sending. Domain pins take priority, else weighted round-robin.
    pub fn pick(&self, domain: &str) -> Option<&VmtaConfig> {
        if self.vmtas.is_empty() {
            return None;
        }

        // Check domain pin
        if let Some(pinned_name) = self.domain_pins.get(domain) {
            if let Some(vmta) = self.vmtas.iter().find(|v| &v.name == pinned_name && v.enabled) {
                return Some(vmta.as_ref());
            }
        }

        // Weighted round-robin
        if self.weighted_index.is_empty() {
            return None;
        }
        let idx = self.global_counter.fetch_add(1, Ordering::Relaxed) % self.weighted_index.len();
        let vmta_idx = self.weighted_index[idx];
        self.counters[vmta_idx].fetch_add(1, Ordering::Relaxed);
        Some(self.vmtas[vmta_idx].as_ref())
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

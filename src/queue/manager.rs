use anyhow::Result;
use chrono::{Duration, Utc};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use crate::config::PmtaConfig;
use crate::queue::store::{MessageStatus, QueueStore, QueuedMessage};
use crate::smtp::client::SmtpClient;
use crate::vmta::rotation::VmtaRotator;

const DOMAIN_RATE_WINDOW: StdDuration = StdDuration::from_secs(3600);
/// How long to wait before retrying a message that couldn't even be attempted
/// because its VMTA or domain was at its configured rate/connection cap.
const THROTTLE_BACKOFF_SECS: i64 = 30;

type DomainRateLog = Mutex<HashMap<String, VecDeque<Instant>>>;

pub struct QueueManager {
    store: Arc<QueueStore>,
    config: Arc<PmtaConfig>,
    rotator: Arc<VmtaRotator>,
    domain_rate_log: Arc<DomainRateLog>,
}

impl QueueManager {
    pub fn new(
        store: Arc<QueueStore>,
        config: Arc<PmtaConfig>,
        rotator: Arc<VmtaRotator>,
    ) -> Self {
        Self { store, config, rotator, domain_rate_log: Arc::new(Mutex::new(HashMap::new())) }
    }

    pub async fn run(&self, mut shutdown: mpsc::Receiver<()>) {
        info!("Queue manager started");
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    if let Err(e) = self.process_due_messages().await {
                        error!("Queue processing error: {}", e);
                    }
                }
                _ = shutdown.recv() => {
                    info!("Queue manager shutting down");
                    break;
                }
            }
        }
    }

    async fn process_due_messages(&self) -> Result<()> {
        let batch_size = self.config.global.queue_threads * 10;
        let messages = self.store.fetch_due(batch_size)?;

        if messages.is_empty() {
            return Ok(());
        }

        info!("Processing {} queued messages", messages.len());

        let mut handles = Vec::new();
        for msg in messages {
            let store = Arc::clone(&self.store);
            let config = Arc::clone(&self.config);
            let rotator = Arc::clone(&self.rotator);
            let domain_rate_log = Arc::clone(&self.domain_rate_log);
            let handle = tokio::spawn(async move {
                Self::deliver_message(msg, store, config, rotator, domain_rate_log).await
            });
            handles.push(handle);
        }

        for handle in handles {
            if let Err(e) = handle.await {
                error!("Delivery task panicked: {:?}", e);
            }
        }
        Ok(())
    }

    async fn deliver_message(
        msg: QueuedMessage,
        store: Arc<QueueStore>,
        config: Arc<PmtaConfig>,
        rotator: Arc<VmtaRotator>,
        domain_rate_log: Arc<DomainRateLog>,
    ) {
        // Check suppression
        match store.is_suppressed(&msg.to) {
            Ok(true) => {
                warn!("Skipping suppressed recipient: {}", msg.to);
                let _ = store.update_status(
                    &msg.id, MessageStatus::Suppressed, msg.retry_count,
                    Utc::now(), Some("Recipient suppressed"),
                );
                return;
            }
            Err(e) => error!("Suppression check failed: {}", e),
            _ => {}
        }

        // Domain-level rate cap
        if !Self::check_domain_rate(&config, &domain_rate_log, &msg.domain) {
            warn!("Domain {} at its configured rate cap, deferring {}", msg.domain, msg.id);
            let _ = store.requeue(&msg.id, Utc::now() + Duration::seconds(THROTTLE_BACKOFF_SECS));
            return;
        }

        // Pick a VMTA for this domain (skips VMTAs currently over their rate cap)
        let picked = rotator.pick(&msg.domain).map(|v| (v.name.clone(), v.ip.clone()));
        let Some((vmta_name, vmta_ip)) = picked else {
            warn!("No VMTA available (rate limited or none configured) for {}, deferring {}", msg.domain, msg.id);
            let _ = store.requeue(&msg.id, Utc::now() + Duration::seconds(THROTTLE_BACKOFF_SECS));
            return;
        };

        // Respect the VMTA's max_connections concurrency cap, if any
        let _permit = rotator.acquire_connection_slot(&vmta_name).await;
        rotator.record_send(&vmta_name);

        let client = SmtpClient::new(Some(vmta_ip));
        match client.send(&msg).await {
            Ok(_) => {
                info!("Delivered {} to {}", msg.id, msg.to);
                let _ = store.update_status(
                    &msg.id, MessageStatus::Delivered, msg.retry_count,
                    Utc::now(), None,
                );
            }
            Err(e) => {
                let err_str = e.to_string();
                let smtp_code = Self::extract_smtp_code(&err_str);
                Self::handle_delivery_failure(msg, store, config, smtp_code, &err_str).await;
            }
        }
    }

    /// Drops domain send timestamps older than the rate window and reports whether
    /// `domain` still has budget left under its configured `max_msg_rate`, recording
    /// this attempt if so. Domains with no configured rate are always allowed.
    fn check_domain_rate(config: &PmtaConfig, domain_rate_log: &DomainRateLog, domain: &str) -> bool {
        let Some(max_rate) = config.domains.get(domain).and_then(|d| d.max_msg_rate) else {
            return true;
        };
        let mut map = domain_rate_log.lock().unwrap();
        let log = map.entry(domain.to_string()).or_default();
        let cutoff = Instant::now() - DOMAIN_RATE_WINDOW;
        while log.front().is_some_and(|t| *t < cutoff) {
            log.pop_front();
        }
        if (log.len() as u32) < max_rate {
            log.push_back(Instant::now());
            true
        } else {
            false
        }
    }

    async fn handle_delivery_failure(
        msg: QueuedMessage,
        store: Arc<QueueStore>,
        config: Arc<PmtaConfig>,
        smtp_code: Option<u16>,
        error: &str,
    ) {
        let is_hard = smtp_code.map(|c| config.bounce.hard_bounce_codes.contains(&c)).unwrap_or(false);
        let max_retries = config.max_retries_for_domain(&msg.domain);
        let new_retry_count = msg.retry_count + 1;

        if is_hard || new_retry_count >= max_retries {
            let status = if is_hard { MessageStatus::HardBounce } else { MessageStatus::Failed };
            warn!("Message {} permanently failed (code={:?}, retries={})", msg.id, smtp_code, new_retry_count);

            if is_hard && config.bounce.suppress_on_hard {
                let _ = store.add_suppression(&msg.to, error);
            }

            let _ = store.update_status(&msg.id, status, new_retry_count, Utc::now(), Some(error));
        } else {
            // Soft bounce / transient — schedule retry
            let intervals = config.domains.get(&msg.domain)
                .and_then(|d| d.retry_minutes.clone())
                .unwrap_or_else(|| config.default_retry_intervals());

            let delay_mins = intervals
                .get(msg.retry_count as usize)
                .copied()
                .unwrap_or(480);

            let next_retry = Utc::now() + Duration::minutes(delay_mins as i64);
            warn!("Message {} soft failed, retry {} in {} min", msg.id, new_retry_count, delay_mins);

            let _ = store.update_status(
                &msg.id, MessageStatus::SoftBounce, new_retry_count,
                next_retry, Some(error),
            );
        }
    }

    fn extract_smtp_code(error: &str) -> Option<u16> {
        let re = regex::Regex::new(r"\b([45]\d{2})\b").ok()?;
        re.captures(error)?
            .get(1)?
            .as_str()
            .parse()
            .ok()
    }
}

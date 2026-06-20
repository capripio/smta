use anyhow::Result;
use chrono::{Duration, Utc};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use crate::config::PmtaConfig;
use crate::queue::store::{MessageStatus, QueueStore, QueuedMessage};
use crate::smtp::client::SmtpClient;
use crate::vmta::rotation::VmtaRotator;

pub struct QueueManager {
    store: Arc<QueueStore>,
    config: Arc<PmtaConfig>,
    rotator: Arc<VmtaRotator>,
}

impl QueueManager {
    pub fn new(
        store: Arc<QueueStore>,
        config: Arc<PmtaConfig>,
        rotator: Arc<VmtaRotator>,
    ) -> Self {
        Self { store, config, rotator }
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
            let handle = tokio::spawn(async move {
                Self::deliver_message(msg, store, config, rotator).await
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

        // Pick VMTA IP for this domain
        let source_ip = rotator.pick(&msg.domain).map(|v| v.ip.clone());

        let client = SmtpClient::new(source_ip);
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
                .get(new_retry_count as usize)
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

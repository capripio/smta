use anyhow::Result;
use chrono::Utc;
use std::sync::Arc;
use tracing::{info, warn};
use uuid::Uuid;

use crate::queue::store::{BounceRecord, QueueStore};

/// Parses ARF (Abuse Reporting Format) FBL emails and suppresses recipients
pub struct FblProcessor {
    store: Arc<QueueStore>,
}

impl FblProcessor {
    pub fn new(store: Arc<QueueStore>) -> Self {
        Self { store }
    }

    /// Process a raw ARF email body
    pub fn process(&self, raw_email: &str) -> Result<FblResult> {
        let report = parse_arf(raw_email)?;

        info!(
            "Processing FBL complaint: original_rcpt={:?}, feedback_type={}",
            report.original_rcpt, report.feedback_type
        );

        if let Some(ref rcpt) = report.original_rcpt {
            // Suppress the recipient
            self.store.add_suppression(rcpt, "FBL complaint")?;
            info!("Suppressed {} due to FBL complaint", rcpt);

            // Log the bounce
            if let Some(ref msg_id) = report.original_message_id {
                let record = BounceRecord {
                    id: Uuid::new_v4().to_string(),
                    message_id: msg_id.clone(),
                    recipient: rcpt.clone(),
                    bounce_type: "fbl".to_string(),
                    smtp_code: 0,
                    reason: format!("FBL: {}", report.feedback_type),
                    occurred_at: Utc::now(),
                };
                self.store.log_bounce(&record)?;
            }
        } else {
            warn!("FBL email had no identifiable recipient");
        }

        Ok(report)
    }
}

#[derive(Debug)]
pub struct FblResult {
    pub feedback_type: String,
    pub original_rcpt: Option<String>,
    pub original_message_id: Option<String>,
    pub user_agent: Option<String>,
}

fn parse_arf(raw: &str) -> Result<FblResult> {
    let mut feedback_type = "abuse".to_string();
    let mut original_rcpt: Option<String> = None;
    let mut original_message_id: Option<String> = None;
    let mut user_agent: Option<String> = None;
    // The top-level report headers (ending at the first blank line) include their own
    // "To:" — the feedback-loop report's own address, not the complaining recipient.
    // Only trust a bare "To:" fallback once we're past that header block, so it can
    // only match a "To:" belonging to an embedded/forwarded part of the report.
    let mut past_top_level_headers = false;

    for line in raw.lines() {
        let line = line.trim();
        if !past_top_level_headers && line.is_empty() {
            past_top_level_headers = true;
        }
        if let Some(val) = header_value(line, "Feedback-Type:") {
            feedback_type = val.to_string();
        } else if let Some(val) = header_value(line, "Original-Rcpt-To:") {
            original_rcpt = Some(clean_email(val));
        } else if let Some(val) = header_value(line, "Original-Message-ID:") {
            original_message_id = Some(val.trim_matches('<').trim_matches('>').to_string());
        } else if let Some(val) = header_value(line, "User-Agent:") {
            user_agent = Some(val.to_string());
        }
        // Also scan the forwarded original message for To: header if no Original-Rcpt-To
        if past_top_level_headers && original_rcpt.is_none() {
            if let Some(val) = header_value(line, "To:") {
                original_rcpt = Some(clean_email(val));
            }
        }
    }

    Ok(FblResult {
        feedback_type,
        original_rcpt,
        original_message_id,
        user_agent,
    })
}

fn header_value<'a>(line: &'a str, header: &str) -> Option<&'a str> {
    if line.to_lowercase().starts_with(&header.to_lowercase()) {
        Some(line[header.len()..].trim())
    } else {
        None
    }
}

fn clean_email(s: &str) -> String {
    s.trim()
        .trim_start_matches("mailto:")
        .trim_matches('<')
        .trim_matches('>')
        .to_string()
}

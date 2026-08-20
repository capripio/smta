#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use smta_rs::bounce::classifier::{BounceClassifier, BounceType};
    use smta_rs::bounce::fbl::FblProcessor;
    use smta_rs::config::PmtaConfig;
    use smta_rs::queue::store::{MessageStatus, QueueStore, QueuedMessage};
    use smta_rs::vmta::rotation::VmtaRotator;
    use smta_rs::config::parser::VmtaConfig;

    fn make_store() -> Arc<QueueStore> {
        Arc::new(QueueStore::in_memory().expect("in-memory store"))
    }

    fn make_config() -> Arc<PmtaConfig> {
        Arc::new(PmtaConfig::default())
    }

    // ── Queue Store ──────────────────────────────────────────────────────────

    #[test]
    fn test_enqueue_and_fetch() {
        let store = make_store();
        let msg = QueuedMessage::new(
            "sender@example.com".into(),
            "recipient@gmail.com".into(),
            "primary".into(),
            "Subject: Test\r\n\r\nHello".into(),
        );
        store.enqueue(&msg).unwrap();

        let due = store.fetch_due(10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].to, "recipient@gmail.com");
    }

    #[test]
    fn test_status_update() {
        let store = make_store();
        let msg = QueuedMessage::new(
            "a@b.com".into(), "c@d.com".into(), "primary".into(), "body".into(),
        );
        let id = msg.id.clone();
        store.enqueue(&msg).unwrap();
        store
            .update_status(
                &id, MessageStatus::Delivered, 0,
                chrono::Utc::now(), None,
            )
            .unwrap();

        // Should not appear in due queue anymore
        let due = store.fetch_due(10).unwrap();
        assert!(due.is_empty());
    }

    #[test]
    fn test_suppression() {
        let store = make_store();
        store.add_suppression("bad@spam.com", "hard bounce").unwrap();
        assert!(store.is_suppressed("bad@spam.com").unwrap());
        assert!(!store.is_suppressed("good@legit.com").unwrap());
    }

    #[test]
    fn test_fetch_due_claims_message_as_sending() {
        let store = make_store();
        let msg = QueuedMessage::new(
            "a@b.com".into(), "c@d.com".into(), "primary".into(), "body".into(),
        );
        store.enqueue(&msg).unwrap();

        let due = store.fetch_due(10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].status, MessageStatus::Sending);

        // A slow/hung delivery must not be re-fetched by the next poll tick.
        let due_again = store.fetch_due(10).unwrap();
        assert!(due_again.is_empty());
    }

    #[test]
    fn test_queue_depth() {
        let store = make_store();
        for i in 0..3 {
            let msg = QueuedMessage::new(
                "s@e.com".into(),
                format!("r{}@d.com", i),
                "primary".into(),
                "body".into(),
            );
            store.enqueue(&msg).unwrap();
        }
        let depth = store.queue_depth().unwrap();
        assert_eq!(depth.get("primary").copied().unwrap_or(0), 3);
    }

    // ── Bounce Classifier ────────────────────────────────────────────────────

    #[test]
    fn test_hard_bounce_classification() {
        let config = make_config();
        let classifier = BounceClassifier::from_config(&config);
        assert_eq!(classifier.classify(550), BounceType::Hard);
        assert_eq!(classifier.classify(554), BounceType::Hard);
    }

    #[test]
    fn test_soft_bounce_classification() {
        let config = make_config();
        let classifier = BounceClassifier::from_config(&config);
        assert_eq!(classifier.classify(421), BounceType::Soft);
        assert_eq!(classifier.classify(452), BounceType::Soft);
    }

    #[test]
    fn test_classify_from_error_string() {
        let config = make_config();
        let classifier = BounceClassifier::from_config(&config);
        let (bounce_type, code) = classifier.classify_from_error("550 5.1.1 User unknown");
        assert_eq!(bounce_type, BounceType::Hard);
        assert_eq!(code, Some(550));
    }

    // ── VMTA Rotation ────────────────────────────────────────────────────────

    #[test]
    fn test_vmta_round_robin() {
        let mut vmtas = HashMap::new();
        for name in &["v1", "v2", "v3"] {
            vmtas.insert(
                name.to_string(),
                VmtaConfig {
                    ip: "1.2.3.4".into(),
                    name: name.to_string(),
                    max_msg_rate: None,
                    max_connections: None,
                    weight: Some(1),
                    enabled: true,
                },
            );
        }
        let rotator = VmtaRotator::new(vmtas, HashMap::new());
        // Should always return some VMTA
        for _ in 0..9 {
            assert!(rotator.pick("example.com").is_some());
        }
    }

    #[test]
    fn test_vmta_domain_pin() {
        let mut vmtas = HashMap::new();
        vmtas.insert("pinned".to_string(), VmtaConfig {
            ip: "10.0.0.1".into(),
            name: "pinned".to_string(),
            max_msg_rate: None,
            max_connections: None,
            weight: Some(1),
            enabled: true,
        });
        let mut pins = HashMap::new();
        pins.insert("yahoo.com".to_string(), "pinned".to_string());
        let rotator = VmtaRotator::new(vmtas, pins);
        let picked = rotator.pick("yahoo.com").expect("should pick pinned");
        assert_eq!(picked.name, "pinned");
    }

    // ── FBL Processor ───────────────────────────────────────────────────────

    #[test]
    fn test_fbl_suppresses_recipient() {
        let store = make_store();
        let fbl = FblProcessor::new(Arc::clone(&store));
        let arf = r#"From: fbl@isp.com
To: fbl@mail.example.com
Subject: FBL Report

Feedback-Type: abuse
Original-Rcpt-To: victim@isp.com
Original-Message-ID: <abc123@mail.example.com>
User-Agent: ISP FBL/1.0
"#;
        let result = fbl.process(arf).unwrap();
        assert_eq!(result.original_rcpt, Some("victim@isp.com".to_string()));
        assert!(store.is_suppressed("victim@isp.com").unwrap());
    }

    #[test]
    fn test_fbl_fallback_ignores_outer_to_header() {
        let store = make_store();
        let fbl = FblProcessor::new(Arc::clone(&store));
        // No Original-Rcpt-To: the top-level "To:" here is the report's own address,
        // not the recipient who complained — that only shows up in the embedded
        // original message further down.
        let arf = r#"From: fbl@isp.com
To: abuse-desk@mail.example.com
Subject: FBL Report

Feedback-Type: abuse
User-Agent: ISP FBL/1.0

--boundary
Content-Type: message/rfc822

From: sender@mail.example.com
To: victim@isp.com
Subject: Original message
"#;
        let result = fbl.process(arf).unwrap();
        assert_eq!(result.original_rcpt, Some("victim@isp.com".to_string()));
    }

    // ── Config ───────────────────────────────────────────────────────────────

    #[test]
    fn test_default_config_validates() {
        let config = PmtaConfig::default();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_retry_intervals() {
        let config = PmtaConfig::default();
        let intervals = config.default_retry_intervals();
        assert!(!intervals.is_empty());
        assert_eq!(intervals[0], 5); // first retry in 5 min
    }
}

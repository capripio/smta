use crate::config::PmtaConfig;

#[derive(Debug, Clone, PartialEq)]
pub enum BounceType {
    Hard,
    Soft,
    Unknown,
}

pub struct BounceClassifier {
    hard_codes: Vec<u16>,
    soft_codes: Vec<u16>,
}

impl BounceClassifier {
    pub fn from_config(config: &PmtaConfig) -> Self {
        Self {
            hard_codes: config.bounce.hard_bounce_codes.clone(),
            soft_codes: config.bounce.soft_bounce_codes.clone(),
        }
    }

    pub fn classify(&self, smtp_code: u16) -> BounceType {
        if self.hard_codes.contains(&smtp_code) {
            BounceType::Hard
        } else if self.soft_codes.contains(&smtp_code) {
            BounceType::Soft
        } else if smtp_code >= 500 {
            BounceType::Hard
        } else if smtp_code >= 400 {
            BounceType::Soft
        } else {
            BounceType::Unknown
        }
    }

    pub fn classify_from_error(&self, error: &str) -> (BounceType, Option<u16>) {
        let code = Self::extract_code(error);
        let bounce_type = code.map(|c| self.classify(c)).unwrap_or(BounceType::Unknown);
        (bounce_type, code)
    }

    fn extract_code(error: &str) -> Option<u16> {
        let re = regex::Regex::new(r"\b([45]\d{2})\b").ok()?;
        re.captures(error)?
            .get(1)?
            .as_str()
            .parse()
            .ok()
    }

    /// Common bounce reason descriptions
    pub fn describe(smtp_code: u16) -> &'static str {
        match smtp_code {
            421 => "Service temporarily unavailable",
            450 => "Mailbox unavailable (temporary)",
            451 => "Local error in processing",
            452 => "Insufficient system storage",
            521 => "Server does not accept mail",
            550 => "Mailbox unavailable (permanent)",
            551 => "User not local",
            552 => "Message too large",
            553 => "Mailbox name invalid",
            554 => "Transaction failed / spam",
            _ => "Unknown",
        }
    }
}

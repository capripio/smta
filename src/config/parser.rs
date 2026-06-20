use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PmtaConfig {
    pub global: GlobalConfig,
    pub vmtas: HashMap<String, VmtaConfig>,
    pub domains: HashMap<String, DomainConfig>,
    pub smtp: SmtpServerConfig,
    pub api: ApiConfig,
    pub bounce: BounceConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GlobalConfig {
    pub spool_dir: String,
    pub log_dir: String,
    pub max_workers: usize,
    pub queue_threads: usize,
    pub max_msg_rate: Option<u32>,  // msgs/hour global
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VmtaConfig {
    pub ip: String,
    pub name: String,
    pub max_msg_rate: Option<u32>,   // msgs/hour
    pub max_connections: Option<u32>,
    pub weight: Option<u32>,         // for weighted round-robin
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DomainConfig {
    pub max_msg_rate: Option<u32>,
    pub max_connections: Option<u32>,
    pub retry_minutes: Option<Vec<u32>>,
    pub max_retries: Option<u32>,
    pub vmta: Option<String>,        // pin domain to VMTA
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SmtpServerConfig {
    pub listen_addr: String,
    pub listen_port: u16,
    pub submission_port: Option<u16>,
    pub hostname: String,
    pub max_message_size: usize,     // bytes
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ApiConfig {
    pub listen_addr: String,
    pub listen_port: u16,
    pub auth_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BounceConfig {
    pub fbl_inbox: Option<String>,   // email address for FBL reports
    pub hard_bounce_codes: Vec<u16>, // e.g. [550, 551, 552, 553, 554]
    pub soft_bounce_codes: Vec<u16>, // e.g. [421, 450, 451, 452]
    pub suppress_on_hard: bool,
}

impl Default for PmtaConfig {
    fn default() -> Self {
        let mut vmtas = HashMap::new();
        vmtas.insert(
            "default".to_string(),
            VmtaConfig {
                ip: "0.0.0.0".to_string(),
                name: "default".to_string(),
                max_msg_rate: Some(10000),
                max_connections: Some(100),
                weight: Some(1),
                enabled: true,
            },
        );

        Self {
            global: GlobalConfig {
                spool_dir: "/var/spool/smta-rs".to_string(),
                log_dir: "/var/log/smta-rs".to_string(),
                max_workers: 8,
                queue_threads: 4,
                max_msg_rate: None,
            },
            vmtas,
            domains: HashMap::new(),
            smtp: SmtpServerConfig {
                listen_addr: "0.0.0.0".to_string(),
                listen_port: 25,
                submission_port: Some(587),
                hostname: "localhost".to_string(),
                max_message_size: 52_428_800, // 50MB
                tls_cert: None,
                tls_key: None,
            },
            api: ApiConfig {
                listen_addr: "127.0.0.1".to_string(),
                listen_port: 8080,
                auth_token: None,
            },
            bounce: BounceConfig {
                fbl_inbox: None,
                hard_bounce_codes: vec![550, 551, 552, 553, 554, 521],
                soft_bounce_codes: vec![421, 450, 451, 452],
                suppress_on_hard: true,
            },
        }
    }
}

impl PmtaConfig {
    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self> {
        let content = std::fs::read_to_string(path.as_ref())
            .with_context(|| format!("Failed to read config: {}", path.as_ref().display()))?;
        let config: Self = toml::from_str(&content)
            .with_context(|| "Failed to parse config file")?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        if self.vmtas.is_empty() {
            anyhow::bail!("At least one VMTA must be configured");
        }
        for (name, vmta) in &self.vmtas {
            if vmta.ip.is_empty() {
                anyhow::bail!("VMTA '{}' has no IP configured", name);
            }
        }
        Ok(())
    }

    pub fn get_domain_config(&self, domain: &str) -> Option<&DomainConfig> {
        self.domains.get(domain)
    }

    pub fn default_retry_intervals(&self) -> Vec<u32> {
        vec![5, 15, 30, 60, 120, 240, 480]
    }

    pub fn max_retries_for_domain(&self, domain: &str) -> u32 {
        self.domains
            .get(domain)
            .and_then(|d| d.max_retries)
            .unwrap_or(7)
    }
}

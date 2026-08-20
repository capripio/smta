use anyhow::Result;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tracing::{error, info};

use crate::config::PmtaConfig;
use crate::queue::store::{QueueStore, QueuedMessage};
use crate::vmta::rotation::VmtaRotator;

pub struct SmtpServer {
    config: Arc<PmtaConfig>,
    store: Arc<QueueStore>,
    rotator: Arc<VmtaRotator>,
}

impl SmtpServer {
    pub fn new(
        config: Arc<PmtaConfig>,
        store: Arc<QueueStore>,
        rotator: Arc<VmtaRotator>,
    ) -> Self {
        Self { config, store, rotator }
    }

    pub async fn run(&self, mut shutdown: mpsc::Receiver<()>) -> Result<()> {
        let addr = format!(
            "{}:{}",
            self.config.smtp.listen_addr, self.config.smtp.listen_port
        );
        let listener = TcpListener::bind(&addr).await?;
        info!("SMTP server listening on {}", addr);

        loop {
            tokio::select! {
                accept = listener.accept() => {
                    match accept {
                        Ok((stream, peer)) => {
                            info!("SMTP connection from {}", peer);
                            let store = Arc::clone(&self.store);
                            let config = Arc::clone(&self.config);
                            let rotator = Arc::clone(&self.rotator);
                            tokio::spawn(async move {
                                if let Err(e) = handle_session(stream, store, config, rotator).await {
                                    error!("SMTP session error: {}", e);
                                }
                            });
                        }
                        Err(e) => error!("Accept error: {}", e),
                    }
                }
                _ = shutdown.recv() => {
                    info!("SMTP server shutting down");
                    break;
                }
            }
        }
        Ok(())
    }
}

async fn handle_session(
    stream: TcpStream,
    store: Arc<QueueStore>,
    config: Arc<PmtaConfig>,
    rotator: Arc<VmtaRotator>,
) -> Result<()> {
    let hostname = config.smtp.hostname.clone();
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    // State
    let mut from: Option<String> = None;
    let mut recipients: Vec<String> = Vec::new();
    let mut data_mode = false;
    let mut data_rejected = false;
    let mut raw_message = String::new();

    // Greeting
    writer.write_all(format!("220 {} ESMTP smta-rs\r\n", hostname).as_bytes()).await?;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }

        let cmd = line.trim_end().to_uppercase();

        if data_mode {
            if line.trim_end() == "." {
                // End of DATA
                if data_rejected {
                    // Already told the client "552" when the size cap was hit; just
                    // reset state now that the terminator has finally arrived.
                } else if let (Some(f), true) = (&from, !recipients.is_empty()) {
                    for to in &recipients {
                        let domain = to.split('@').nth(1).unwrap_or("unknown").to_string();
                        let vmta_name = rotator
                            .pick(&domain)
                            .map(|v| v.name.clone())
                            .unwrap_or_else(|| "default".to_string());

                        let msg = QueuedMessage::new(
                            f.clone(),
                            to.clone(),
                            vmta_name,
                            raw_message.clone(),
                        );
                        if let Err(e) = store.enqueue(&msg) {
                            error!("Enqueue failed: {}", e);
                        }
                    }
                    info!("Enqueued {} messages from {}", recipients.len(), f);
                    writer.write_all(b"250 OK: Message queued\r\n").await?;
                }
                data_mode = false;
                data_rejected = false;
                from = None;
                recipients.clear();
                raw_message.clear();
            } else if !data_rejected {
                // Unstuff leading dots
                let body_line = if line.starts_with("..") {
                    &line[1..]
                } else {
                    &line
                };
                raw_message.push_str(body_line);
                if raw_message.len() > config.smtp.max_message_size {
                    writer.write_all(b"552 Message too large\r\n").await?;
                    data_rejected = true;
                    raw_message.clear();
                }
            }
            // else: message already rejected for size — silently drain remaining
            // DATA lines until the client sends the terminating "." so the session
            // stays in sync instead of misparsing body text as SMTP commands.
            continue;
        }

        if cmd.starts_with("EHLO") || cmd.starts_with("HELO") {
            writer.write_all(
                format!("250-{}\r\n250-SIZE {}\r\n250 STARTTLS\r\n",
                    hostname, config.smtp.max_message_size).as_bytes()
            ).await?;
        } else if cmd.starts_with("MAIL FROM:") {
            let addr = extract_address(&line[10..]);
            from = Some(addr);
            writer.write_all(b"250 OK\r\n").await?;
        } else if cmd.starts_with("RCPT TO:") {
            let addr = extract_address(&line[8..]);
            recipients.push(addr);
            writer.write_all(b"250 OK\r\n").await?;
        } else if cmd == "DATA" {
            if from.is_none() || recipients.is_empty() {
                writer.write_all(b"503 Bad sequence\r\n").await?;
            } else {
                data_mode = true;
                writer.write_all(b"354 Start mail input; end with <CRLF>.<CRLF>\r\n").await?;
            }
        } else if cmd == "RSET" {
            from = None;
            recipients.clear();
            raw_message.clear();
            writer.write_all(b"250 OK\r\n").await?;
        } else if cmd == "QUIT" {
            writer.write_all(b"221 Bye\r\n").await?;
            break;
        } else if cmd == "NOOP" {
            writer.write_all(b"250 OK\r\n").await?;
        } else {
            writer.write_all(b"500 Unknown command\r\n").await?;
        }
    }
    Ok(())
}

fn extract_address(s: &str) -> String {
    let s = s.trim();
    if let (Some(start), Some(end)) = (s.find('<'), s.find('>')) {
        s[start + 1..end].to_string()
    } else {
        s.trim_matches(':').trim().to_string()
    }
}

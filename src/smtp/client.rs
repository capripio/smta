use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tracing::{debug, info};

use crate::queue::store::QueuedMessage;

pub struct SmtpClient {
    pub source_ip: Option<String>,
}

impl SmtpClient {
    pub fn new(source_ip: Option<String>) -> Self {
        Self { source_ip }
    }

    pub async fn send(&self, msg: &QueuedMessage) -> Result<()> {
        let mx = self.resolve_mx(&msg.domain).await?;
        debug!("Connecting to MX {} for domain {}", mx, msg.domain);

        let addr = format!("{}:25", mx);
        let stream = TcpStream::connect(&addr)
            .await
            .with_context(|| format!("Failed to connect to {}", addr))?;

        self.smtp_conversation(stream, msg, &mx).await?;
        info!("Message {} delivered to {}", msg.id, msg.to);
        Ok(())
    }

    async fn smtp_conversation(
        &self,
        stream: TcpStream,
        msg: &QueuedMessage,
        hostname: &str,
    ) -> Result<()> {
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);

        // Read greeting
        let greeting = Self::read_response(&mut reader).await?;
        Self::expect_code(&greeting, 220)?;

        // EHLO
        writer.write_all(format!("EHLO {}\r\n", hostname).as_bytes()).await?;
        let ehlo = Self::read_response(&mut reader).await?;
        Self::expect_code(&ehlo, 250)?;

        // MAIL FROM
        writer
            .write_all(format!("MAIL FROM:<{}>\r\n", msg.from).as_bytes())
            .await?;
        let mail_from = Self::read_response(&mut reader).await?;
        Self::expect_code(&mail_from, 250)?;

        // RCPT TO
        writer
            .write_all(format!("RCPT TO:<{}>\r\n", msg.to).as_bytes())
            .await?;
        let rcpt_to = Self::read_response(&mut reader).await?;
        Self::expect_code(&rcpt_to, 250)?;

        // DATA
        writer.write_all(b"DATA\r\n").await?;
        let data_resp = Self::read_response(&mut reader).await?;
        Self::expect_code(&data_resp, 354)?;

        // Message body — dot-stuff lines starting with '.'
        for line in msg.raw_message.lines() {
            if line.starts_with('.') {
                writer.write_all(b".").await?;
            }
            writer.write_all(line.as_bytes()).await?;
            writer.write_all(b"\r\n").await?;
        }
        writer.write_all(b".\r\n").await?;

        let data_ok = Self::read_response(&mut reader).await?;
        Self::expect_code(&data_ok, 250)?;

        // QUIT
        writer.write_all(b"QUIT\r\n").await?;
        Ok(())
    }

    async fn read_response(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> Result<String> {
        let mut full = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.context("SMTP read error")?;
            if line.is_empty() {
                anyhow::bail!("Connection closed unexpectedly");
            }
            // Continuation line: "250-..."  Final line: "250 ..."
            let is_last = line.len() >= 4 && line.as_bytes()[3] == b' ';
            full.push_str(&line);
            if is_last {
                break;
            }
        }
        Ok(full)
    }

    fn expect_code(response: &str, expected: u16) -> Result<()> {
        let code: u16 = response
            .get(..3)
            .and_then(|s| s.parse().ok())
            .with_context(|| format!("Malformed SMTP response: {}", response))?;
        if code != expected {
            anyhow::bail!("SMTP error {}: {}", code, response.trim());
        }
        Ok(())
    }

    async fn resolve_mx(&self, domain: &str) -> Result<String> {
        // Production: use hickory-dns / trust-dns for real MX lookup.
        // For now: connect directly to domain on port 25 (works for most hosts).
        Ok(domain.to_string())
    }
}

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MessageStatus {
    Queued,
    Sending,
    Delivered,
    SoftBounce,
    HardBounce,
    Failed,
    Suppressed,
}

impl MessageStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Delivered => "delivered",
            Self::SoftBounce => "soft_bounce",
            Self::HardBounce => "hard_bounce",
            Self::Failed => "failed",
            Self::Suppressed => "suppressed",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "sending" => Self::Sending,
            "delivered" => Self::Delivered,
            "soft_bounce" => Self::SoftBounce,
            "hard_bounce" => Self::HardBounce,
            "failed" => Self::Failed,
            "suppressed" => Self::Suppressed,
            _ => Self::Queued,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: String,
    pub from: String,
    pub to: String,
    pub domain: String,
    pub vmta: String,
    pub raw_message: String,
    pub status: MessageStatus,
    pub retry_count: u32,
    pub next_retry_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_error: Option<String>,
}

impl QueuedMessage {
    pub fn new(from: String, to: String, vmta: String, raw_message: String) -> Self {
        let domain = to.split('@').nth(1).unwrap_or("unknown").to_string();
        Self {
            id: Uuid::new_v4().to_string(),
            from,
            to,
            domain,
            vmta,
            raw_message,
            status: MessageStatus::Queued,
            retry_count: 0,
            next_retry_at: Utc::now(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BounceRecord {
    pub id: String,
    pub message_id: String,
    pub recipient: String,
    pub bounce_type: String,
    pub smtp_code: u16,
    pub reason: String,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct QueueStore {
    conn: Arc<Mutex<Connection>>,
}

impl QueueStore {
    pub fn new<P: AsRef<Path>>(db_path: P) -> Result<Self> {
        let conn = Connection::open(db_path)
            .context("Failed to open SQLite database")?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.initialize_schema()?;
        Ok(store)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()
            .context("Failed to open in-memory SQLite")?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.initialize_schema()?;
        Ok(store)
    }

    fn initialize_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                from_addr TEXT NOT NULL,
                to_addr TEXT NOT NULL,
                domain TEXT NOT NULL,
                vmta TEXT NOT NULL,
                raw_message TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'queued',
                retry_count INTEGER NOT NULL DEFAULT 0,
                next_retry_at TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_error TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_messages_status ON messages(status);
            CREATE INDEX IF NOT EXISTS idx_messages_next_retry ON messages(next_retry_at);
            CREATE INDEX IF NOT EXISTS idx_messages_domain ON messages(domain);
            CREATE INDEX IF NOT EXISTS idx_messages_vmta ON messages(vmta);

            CREATE TABLE IF NOT EXISTS bounce_log (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                recipient TEXT NOT NULL,
                bounce_type TEXT NOT NULL,
                smtp_code INTEGER NOT NULL,
                reason TEXT NOT NULL,
                occurred_at TEXT NOT NULL,
                FOREIGN KEY (message_id) REFERENCES messages(id)
            );

            CREATE TABLE IF NOT EXISTS suppression_list (
                email TEXT PRIMARY KEY,
                reason TEXT NOT NULL,
                added_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS retry_log (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                attempt INTEGER NOT NULL,
                smtp_code INTEGER,
                response TEXT,
                attempted_at TEXT NOT NULL
            );
            "#,
        )
        .context("Failed to initialize schema")?;
        Ok(())
    }

    pub fn enqueue(&self, msg: &QueuedMessage) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"INSERT INTO messages
               (id, from_addr, to_addr, domain, vmta, raw_message, status,
                retry_count, next_retry_at, created_at, updated_at, last_error)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)"#,
            params![
                msg.id, msg.from, msg.to, msg.domain, msg.vmta, msg.raw_message,
                msg.status.as_str(), msg.retry_count,
                msg.next_retry_at.to_rfc3339(), msg.created_at.to_rfc3339(),
                msg.updated_at.to_rfc3339(), msg.last_error
            ],
        )?;
        Ok(())
    }

    /// Fetches due messages and atomically claims them (status -> Sending) so that a
    /// slow or hung delivery attempt can't be picked up again by the next poll tick.
    pub fn fetch_due(&self, limit: usize) -> Result<Vec<QueuedMessage>> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();

        let mut messages = {
            let mut stmt = conn.prepare(
                r#"SELECT id, from_addr, to_addr, domain, vmta, raw_message, status,
                          retry_count, next_retry_at, created_at, updated_at, last_error
                   FROM messages
                   WHERE status IN ('queued','soft_bounce')
                     AND next_retry_at <= ?1
                   ORDER BY next_retry_at ASC
                   LIMIT ?2"#,
            )?;
            let rows = stmt.query_map(params![now, limit as i64], Self::row_to_message)?;
            rows.map(|r| r.context("Row mapping error"))
                .collect::<Result<Vec<_>>>()?
        };

        let claimed_at = Utc::now().to_rfc3339();
        for msg in messages.iter_mut() {
            conn.execute(
                "UPDATE messages SET status = 'sending', updated_at = ?1 WHERE id = ?2",
                params![claimed_at, msg.id],
            )?;
            msg.status = MessageStatus::Sending;
        }

        Ok(messages)
    }

    /// Reverts a claimed (Sending) message back to Queued without touching retry_count
    /// or last_error — used when delivery couldn't even be attempted (e.g. rate limited).
    pub fn requeue(&self, id: &str, next_retry_at: DateTime<Utc>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"UPDATE messages SET status='queued', next_retry_at=?1, updated_at=?2
               WHERE id=?3"#,
            params![next_retry_at.to_rfc3339(), Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    pub fn update_status(
        &self,
        id: &str,
        status: MessageStatus,
        retry_count: u32,
        next_retry_at: DateTime<Utc>,
        last_error: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"UPDATE messages SET status=?1, retry_count=?2,
               next_retry_at=?3, updated_at=?4, last_error=?5
               WHERE id=?6"#,
            params![
                status.as_str(), retry_count,
                next_retry_at.to_rfc3339(), Utc::now().to_rfc3339(),
                last_error, id
            ],
        )?;
        Ok(())
    }

    pub fn log_bounce(&self, record: &BounceRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"INSERT INTO bounce_log (id, message_id, recipient, bounce_type, smtp_code, reason, occurred_at)
               VALUES (?1,?2,?3,?4,?5,?6,?7)"#,
            params![
                record.id, record.message_id, record.recipient,
                record.bounce_type, record.smtp_code, record.reason,
                record.occurred_at.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn add_suppression(&self, email: &str, reason: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"INSERT OR REPLACE INTO suppression_list (email, reason, added_at)
               VALUES (?1, ?2, ?3)"#,
            params![email, reason, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn is_suppressed(&self, email: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM suppression_list WHERE email = ?1",
            params![email],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn queue_depth(&self) -> Result<HashMap<String, u64>> {
        use std::collections::HashMap;
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT vmta, COUNT(*) FROM messages WHERE status IN ('queued','soft_bounce') GROUP BY vmta"
        )?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
        })?;
        for row in rows {
            let (vmta, count) = row?;
            map.insert(vmta, count);
        }
        Ok(map)
    }

    pub fn get_bounce_log(&self, limit: usize) -> Result<Vec<BounceRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"SELECT id, message_id, recipient, bounce_type, smtp_code, reason, occurred_at
               FROM bounce_log ORDER BY occurred_at DESC LIMIT ?1"#,
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(BounceRecord {
                id: row.get(0)?,
                message_id: row.get(1)?,
                recipient: row.get(2)?,
                bounce_type: row.get(3)?,
                smtp_code: row.get::<_, u16>(4)?,
                reason: row.get(5)?,
                occurred_at: {
                    let s: String = row.get(6)?;
                    DateTime::parse_from_rfc3339(&s)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now())
                },
            })
        })?;
        rows.map(|r| r.context("Bounce row error")).collect()
    }

    fn row_to_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueuedMessage> {
        let next_retry_str: String = row.get(8)?;
        let created_str: String = row.get(9)?;
        let updated_str: String = row.get(10)?;

        Ok(QueuedMessage {
            id: row.get(0)?,
            from: row.get(1)?,
            to: row.get(2)?,
            domain: row.get(3)?,
            vmta: row.get(4)?,
            raw_message: row.get(5)?,
            status: MessageStatus::from_str(&row.get::<_, String>(6)?),
            retry_count: row.get::<_, u32>(7)?,
            next_retry_at: DateTime::parse_from_rfc3339(&next_retry_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            created_at: DateTime::parse_from_rfc3339(&created_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            updated_at: DateTime::parse_from_rfc3339(&updated_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            last_error: row.get(11)?,
        })
    }
}

use std::collections::HashMap;

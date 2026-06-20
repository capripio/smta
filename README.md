# ⚡ SuperMTA

**High-performance bulk email MTA built in Rust.**

Send millions of emails with multi-IP rotation, smart retry logic, bounce processing, and a REST API — all in a single Linux binary.

---

## Table of Contents

- [What is SuperMTA?](#what-is-supermta)
- [Features](#features)
- [Quick Start](#quick-start)
- [Configuration](#configuration)
- [REST API](#rest-api)
- [Architecture](#architecture)
- [Testing](#testing)
- [CLI Reference](#cli-reference)
- [Running as a System Service](#running-as-a-system-service)
- [Roadmap](#roadmap)
- [Contributing](#contributing)
- [Author](#author)

---

## What is SuperMTA?

SuperMTA is a modern, open-source Mail Transfer Agent (MTA) written in Rust, designed for high-volume transactional and bulk email delivery. It gives you full control over your email infrastructure — no SaaS middleman, no per-email fees, no black-box rate limiting.

Whether you're sending 10,000 or 10,000,000 emails per day, SuperMTA handles the hard parts: virtual IP rotation, exponential retry backoff, hard/soft bounce classification, FBL complaint processing, and Prometheus-compatible metrics — all configurable via a single TOML file.

### Why SuperMTA?

| | SuperMTA | Traditional MTAs | SaaS ESPs |
|--|---------|-----------------|-----------|
| **Performance** | Async Tokio runtime | Thread-per-connection | Good |
| **IP rotation** | Weighted round-robin | Manual | Managed |
| **REST API** | Built-in | None | Good |
| **Cost** | Free / self-hosted | Free / self-hosted | Per-email |
| **Config** | Single TOML file | Complex | Dashboard |
| **Bounce handling** | Automatic | Manual | Managed |
| **Binary size** | ~8 MB | Heavy | — |

---

## Features

- **SMTP Intake Server** — Receive mail from your application on port 25 or 587
- **Async SMTP Delivery** — Deliver to destination mail servers over native async TCP
- **Virtual MTA (VMTA) Routing** — Multiple sending IPs with weighted round-robin and per-domain pinning
- **Persistent Queue** — SQLite-backed message queue that survives restarts; no messages lost
- **Smart Retry Logic** — Configurable exponential backoff with per-domain retry schedules
- **Bounce Classification** — Automatic hard/soft bounce detection from SMTP response codes
- **FBL Processing** — Parse ARF-format Feedback Loop complaint emails and auto-suppress complainers
- **Suppression List** — Hard-bounced and FBL-reported addresses are automatically blocked
- **REST API** — HTTP API for queue monitoring, VMTA stats, message injection, and bounce logs
- **Prometheus Metrics** — `/metrics` endpoint for Grafana dashboards and alerting
- **Structured Logging** — JSON or human-readable logs via `tracing`, compatible with Datadog and ELK
- **Graceful Shutdown** — Clean SIGTERM handling; in-flight deliveries complete before exit

---

## Quick Start

### Prerequisites

- Linux (Ubuntu 20.04+ / Debian 11+ / RHEL 8+)
- Rust 1.80+ — install via [rustup](https://rustup.rs)
- `libsqlite3-dev`

### Installation

```bash
# Install system dependencies
sudo apt install libsqlite3-dev

# Install Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.cargo/env

# Clone and build
git clone https://github.com/capripio/supermta.git
cd supermta
cargo build --release

# Verify
./target/release/smta-rs --version
```

### First Run

```bash
# Create required directories
sudo mkdir -p /etc/smta-rs /var/spool/smta-rs /var/log/smta-rs

# Copy the example config and edit it
sudo cp config/smta.conf /etc/smta-rs/smta.conf
sudo nano /etc/smta-rs/smta.conf   # Set your server IP and hostname

# Start SuperMTA
sudo ./target/release/smta-rs
```

SuperMTA starts three services immediately:

- SMTP server on port `25` (and `587` for submission)
- REST API on `http://127.0.0.1:8080`
- Queue manager polling every 5 seconds

### Send Your First Email

**Via SMTP:**

```
EHLO yourhost
MAIL FROM:<sender@yourdomain.com>
RCPT TO:<recipient@example.com>
DATA
Subject: Test from SuperMTA

Hello from SuperMTA!
.
QUIT
```

**Via REST API:**

```bash
curl -X POST http://localhost:8080/send \
  -H "Content-Type: application/json" \
  -d '{
    "from": "sender@yourdomain.com",
    "to": ["recipient@example.com"],
    "raw_message": "Subject: Hello\r\nFrom: sender@yourdomain.com\r\nTo: recipient@example.com\r\n\r\nHello from SuperMTA!"
  }'
```

---

## Configuration

SuperMTA is configured via a single TOML file at `/etc/smta-rs/smta.conf`.

### Minimal Config

```toml
[global]
spool_dir     = "/var/spool/smta-rs"
log_dir       = "/var/log/smta-rs"
max_workers   = 8
queue_threads = 4

[smtp]
listen_addr      = "0.0.0.0"
listen_port      = 25
hostname         = "mail.yourdomain.com"
max_message_size = 10485760   # 10 MB

[api]
listen_addr = "127.0.0.1"
listen_port = 8080

[bounce]
hard_bounce_codes = [521, 550, 551, 552, 553, 554]
soft_bounce_codes = [421, 450, 451, 452]
suppress_on_hard  = true

[vmtas.main]
ip              = "YOUR_SERVER_IP"
name            = "main"
max_msg_rate    = 10000
max_connections = 100
weight          = 1
enabled         = true
```

### Multi-IP Setup

```toml
# Two main IPs sharing traffic equally
[vmtas.ip-a]
ip = "203.0.113.10"
name = "ip-a"
max_msg_rate = 50000
max_connections = 200
weight = 1
enabled = true

[vmtas.ip-b]
ip = "203.0.113.11"
name = "ip-b"
max_msg_rate = 50000
max_connections = 200
weight = 1
enabled = true

# Warm-up IP excluded from rotation
[vmtas.warmup]
ip = "203.0.113.12"
name = "warmup"
max_msg_rate = 500
max_connections = 10
weight = 0
enabled = true

# Per-domain tuning
[domains."gmail.com"]
max_msg_rate    = 2000
max_connections = 10
retry_minutes   = [5, 15, 30, 60, 120, 240, 480]
max_retries     = 7

[domains."yahoo.com"]
max_msg_rate    = 1000
max_connections = 5
vmta            = "ip-b"   # Pin Yahoo to a specific IP
```

For the full configuration reference see [CONFIGURATION.md](docs/CONFIGURATION.md).

---

## REST API

The built-in REST API runs on `http://127.0.0.1:8080` by default.

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/status` | Health check — server version and current time |
| `GET` | `/queue` | Queue depth total and per-VMTA breakdown |
| `GET` | `/vmtas` | VMTA list with messages sent, weight, and rate limits |
| `POST` | `/send` | Inject a message directly via API |
| `GET` | `/bounces` | Last 100 bounce records with SMTP codes and reasons |
| `GET` | `/metrics` | Prometheus-compatible text metrics |

### GET /status

```json
{
  "status": "ok",
  "version": "0.1.0",
  "time": "2024-11-15T14:23:01Z"
}
```

### GET /queue

```json
{
  "total": 4821,
  "by_vmta": {
    "ip-a": 2410,
    "ip-b": 2411
  }
}
```

### GET /vmtas

```json
{
  "vmtas": [
    {
      "name": "ip-a",
      "ip": "203.0.113.10",
      "enabled": true,
      "messages_sent": 142891,
      "weight": 1,
      "max_msg_rate": 50000
    }
  ]
}
```

### POST /send

```bash
curl -X POST http://localhost:8080/send \
  -H "Content-Type: application/json" \
  -d '{
    "from": "noreply@yourdomain.com",
    "to": ["alice@gmail.com", "bob@yahoo.com"],
    "raw_message": "Subject: Hello\r\n\r\nHello!",
    "vmta": "ip-a"
  }'
```

```json
{
  "queued": 2,
  "ids": [
    "f47ac10b-58cc-4372-a567-0e02b2c3d479",
    "550e8400-e29b-41d4-a716-446655440000"
  ]
}
```

### GET /metrics

```
# HELP smta_queue_depth Messages pending delivery
# TYPE smta_queue_depth gauge
smta_queue_depth{vmta="ip-a"} 2410
smta_queue_depth{vmta="ip-b"} 2411

# HELP smta_messages_sent Total messages sent per VMTA
# TYPE smta_messages_sent counter
smta_messages_sent{vmta="ip-a",ip="203.0.113.10"} 142891
smta_messages_sent{vmta="ip-b",ip="203.0.113.11"} 141204
```

---

## Architecture

```
┌──────────────────────────────────────────────────────────┐
│                        SuperMTA                          │
│                                                          │
│   ┌──────────────┐  ┌──────────────┐  ┌──────────────┐  │
│   │ SMTP Server  │  │  Queue Mgr   │  │  REST API    │  │
│   │ port 25/587  │  │  5s poll,    │  │  Axum,       │  │
│   │              │  │  retry,      │  │  port 8080   │  │
│   └──────┬───────┘  │  backoff     │  └──────────────┘  │
│          │          └──────┬───────┘                     │
│          └────────┬────────┘                             │
│                   ▼                                      │
│   ┌──────────────────────────────────┐                   │
│   │         SQLite Queue Store       │                   │
│   │  messages, bounce_log,           │                   │
│   │  suppression_list, retry_log     │                   │
│   └─────────────────┬────────────────┘                   │
│                     ▼                                    │
│   ┌──────────────────────────────────┐                   │
│   │          VMTA Rotator            │                   │
│   │  Weighted round-robin +          │                   │
│   │  per-domain pinning              │                   │
│   └──────┬──────────┬───────────┬───┘                   │
└──────────┼──────────┼───────────┼───────────────────────┘
           ▼          ▼           ▼
        IP 1       IP 2        IP 3
     SMTP Client  SMTP Client  SMTP Client
           │          │           │
           └──────────┴───────────┘
                      │
             Destination Mail Servers
```

### Project Structure

```
supermta/
├── src/
│   ├── main.rs              # Entry point, CLI, service wiring, graceful shutdown
│   ├── lib.rs               # Library root
│   ├── config/
│   │   └── parser.rs        # TOML config → typed structs
│   ├── smtp/
│   │   ├── server.rs        # SMTP intake server (port 25/587)
│   │   └── client.rs        # Async outbound SMTP delivery
│   ├── queue/
│   │   ├── store.rs         # SQLite persistence
│   │   └── manager.rs       # Retry scheduler and delivery orchestration
│   ├── vmta/
│   │   └── rotation.rs      # Weighted round-robin + domain pinning
│   ├── bounce/
│   │   ├── classifier.rs    # SMTP code → Hard/Soft bounce
│   │   └── fbl.rs           # ARF Feedback Loop parser
│   └── api/
│       ├── server.rs        # Axum HTTP server
│       └── routes.rs        # REST handlers + Prometheus metrics
├── tests/
│   └── integration_test.rs  # 12 integration tests
└── config/
    └── smta.conf            # Example configuration
```

---

## Testing

```bash
# Run all tests
cargo test

# Run with output visible
cargo test -- --nocapture

# Run a specific test
cargo test test_vmta_round_robin
```

### Test Coverage

| Test | What it verifies |
|------|-----------------|
| `test_enqueue_and_fetch` | Messages are persisted and retrieved correctly |
| `test_status_update` | Delivered messages are removed from the active queue |
| `test_suppression` | Suppressed addresses are blocked from future sends |
| `test_queue_depth` | Per-VMTA queue depth is counted accurately |
| `test_hard_bounce_classification` | 5xx codes classify as hard bounce |
| `test_soft_bounce_classification` | 4xx codes classify as soft bounce |
| `test_classify_from_error_string` | SMTP code extracted from error message string |
| `test_vmta_round_robin` | Round-robin always returns a valid VMTA |
| `test_vmta_domain_pin` | Domain-pinned VMTA is always selected |
| `test_fbl_suppresses_recipient` | FBL complaint triggers recipient suppression |
| `test_default_config_validates` | Default config passes validation |
| `test_retry_intervals` | Retry intervals are configured correctly |

---

## CLI Reference

```
smta-rs [OPTIONS]

Options:
  -c, --config <FILE>      Config file path [default: /etc/smta-rs/smta.conf]
  -d, --db <FILE>          SQLite queue database path [default: /var/spool/smta-rs/queue.db]
      --log-format <FMT>   Log format: text or json [default: text]
  -h, --help               Print help
  -V, --version            Print version
```

**Examples:**

```bash
# Custom paths
smta-rs --config /opt/smta/smta.conf --db /opt/smta/queue.db

# JSON logging for log aggregators (Datadog, Splunk, ELK)
smta-rs --log-format json

# Verbose debug logging
RUST_LOG=debug smta-rs --config ./config/smta.conf --db /tmp/smta-dev.db
```

---

## Running as a System Service

```ini
# /etc/systemd/system/smta-rs.service
[Unit]
Description=SuperMTA — High-performance bulk email MTA
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=smta
Group=smta
ExecStart=/usr/local/bin/smta-rs \
  --config /etc/smta-rs/smta.conf \
  --db /var/spool/smta-rs/queue.db \
  --log-format json
Restart=on-failure
RestartSec=5
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

```bash
# Create a dedicated user and install
sudo useradd -r -s /bin/false smta
sudo cp target/release/smta-rs /usr/local/bin/

# Enable and start
sudo systemctl daemon-reload
sudo systemctl enable --now smta-rs
sudo systemctl status smta-rs
```

---

## Roadmap

- [ ] DKIM signing — per-domain cryptographic signing with `ed25519-dalek`
- [ ] Real MX lookup — DNS resolution via `hickory-dns`
- [ ] STARTTLS intake — TLS upgrade on inbound SMTP connections
- [ ] Per-VMTA rate limiter — Token bucket algorithm for precise rate enforcement
- [ ] Web dashboard — Browser-based queue monitor and VMTA control panel
- [ ] Docker image — Official `Dockerfile` and `docker-compose.yml`
- [ ] Webhook callbacks — HTTP POST on delivery, bounce, or complaint events
- [ ] Horizontal scaling — Shared PostgreSQL queue for multi-server deployments

---

## Contributing

Contributions are welcome. Here's how to get started:

```bash
# Fork and clone
git clone https://github.com/capripio/supermta.git
cd supermta

# Create a feature branch
git checkout -b feature/your-feature-name

# Make changes, run checks
cargo test
cargo clippy -- -D warnings
cargo fmt

# Submit a pull request
```

Please follow these guidelines:

- Write tests for new features
- Keep code formatted with `cargo fmt`
- Pass `cargo clippy` with no warnings
- Update the config guide if adding new config options

---

## License

This project is licensed under the **MIT License** — see the [LICENSE](LICENSE) file for details.

---

## Author

**Asif**

- Website: [masif.me](https://masif.me)
- GitHub: [@capripio](https://github.com/capripio)

---

## Acknowledgements

SuperMTA is built on the Rust async ecosystem:

- [Tokio](https://tokio.rs/) — Async runtime
- [Axum](https://github.com/tokio-rs/axum) — REST API framework
- [rusqlite](https://github.com/rusqlite/rusqlite) — SQLite bindings
- [tracing](https://github.com/tokio-rs/tracing) — Structured logging
- [clap](https://github.com/clap-rs/clap) — CLI argument parsing
- [serde](https://serde.rs/) — Serialization / deserialization

---

> If SuperMTA is useful to you, please star the repository — it helps others find the project.
>
> Made with Rust by [Asif](https://masif.me)

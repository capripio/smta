# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

SuperMTA (`smta-rs`) is a high-performance bulk email MTA written in Rust: an async SMTP intake server, a persistent SQLite-backed delivery queue, weighted multi-IP (VMTA) outbound rotation, bounce/FBL processing, and a REST API — all in one binary, configured from a single TOML file. See README.md for the full feature list, config reference, and REST API examples.

## Commands

```bash
cargo build --release        # release binary at target/release/smta-rs
cargo test                   # run all tests (integration_test.rs; no unit tests live in src/)
cargo test -- --nocapture    # run tests with stdout/stderr visible
cargo test test_vmta_round_robin   # run a single test by name (works for any test fn name)
cargo clippy -- -D warnings  # lint, warnings treated as errors (required by CONTRIBUTING guidelines)
cargo fmt                    # format
```

Run locally against the example config without installing system paths:

```bash
RUST_LOG=debug cargo run -- --config ./config/smta.conf --db /tmp/smta-dev.db
```

There is no unit-test module inside any `src/` file — all test coverage lives in `tests/integration_test.rs` and exercises the library crate (`smta_rs::...`) directly against an in-memory SQLite store (`QueueStore::in_memory()`), not over the network or a running binary.

## Architecture

`src/lib.rs` exposes six top-level modules (`api`, `bounce`, `config`, `queue`, `smtp`, `vmta`); `src/main.rs` is thin — it parses CLI args (clap), loads `PmtaConfig`, opens the `QueueStore`, builds the `VmtaRotator`, and spawns three independent Tokio tasks that share the same `Arc<PmtaConfig>` / `Arc<QueueStore>` / `Arc<VmtaRotator>`:

- **SMTP intake** (`smtp::server::SmtpServer`) — hand-rolled line-based SMTP state machine (not a crate) accepting `EHLO/MAIL FROM/RCPT TO/DATA`, dot-unstuffing the body, and calling `QueueStore::enqueue` once per recipient at end-of-DATA.
- **Queue manager** (`queue::manager::QueueManager`) — polls `QueueStore::fetch_due` every 5s (batch size = `queue_threads * 10`), spawns one Tokio task per due message, and drives delivery/retry/bounce state transitions.
- **REST API** (`api::server::ApiServer` / `api::routes`) — Axum router over the same shared state; `/send` enqueues directly, `/queue`, `/vmtas`, `/bounces`, `/metrics` read from the store/rotator.

All three tasks shut down cooperatively: `main.rs` creates one `mpsc::channel::<()>` per service and sends on Ctrl+C; each service's `run()` loop selects on its shutdown receiver alongside its normal work (`tokio::select!`).

### Delivery pipeline and state machine

`QueuedMessage.status` (`queue::store::MessageStatus`) moves `Queued/SoftBounce → Sending → Delivered | SoftBounce | HardBounce | Failed | Suppressed`. Key logic lives in `QueueManager::deliver_message` / `handle_delivery_failure` (`src/queue/manager.rs`):

1. Suppression list (`suppression_list` table) is checked before every delivery attempt.
2. `VmtaRotator::pick(domain)` selects a VMTA — domain pins (`[domains."x.com"] vmta = "..."`) win over weighted round-robin.
3. `SmtpClient::send` attempts real delivery; on failure the error string is regexed for a 3-digit SMTP code (`extract_smtp_code`, duplicated in `bounce::classifier::BounceClassifier::extract_code`).
4. Hard-bounce codes (or exhausted `max_retries_for_domain`) → terminal `HardBounce`/`Failed`, and suppress the recipient if `bounce.suppress_on_hard`. Otherwise → `SoftBounce` with `next_retry_at` computed from `domains.<d>.retry_minutes` (falls back to `PmtaConfig::default_retry_intervals()`, indexed by retry count).

### Known stubs / non-obvious gaps (don't assume these work)

- `smtp::client::SmtpClient::resolve_mx` does **not** do real DNS MX lookup — it connects directly to `domain:25`. Real MX resolution is on the README roadmap (`hickory-dns`).
- `SmtpClient` accepts a `source_ip` (picked from the VMTA rotator) but never actually binds the outbound socket to it — VMTA rotation currently only affects *which VMTA is recorded/rate-tracked*, not the real outbound source IP.
- `STARTTLS` is advertised in the EHLO response but there is no TLS upgrade implemented on either the intake server or outbound client — `smtp.tls_cert`/`tls_key` config fields are unused.
- No auth/DKIM signing yet; `api.auth_token` config field exists but is not checked anywhere in `api::routes`.

### Config

`config::parser::PmtaConfig` is the single typed representation of the TOML file (`config/smta.conf` is the example/reference). `PmtaConfig::from_file` parses + calls `validate()` (requires ≥1 VMTA, each with a non-empty IP); `PmtaConfig::default()` is used when no config file is found at the given path, and is also what tests build against via `make_config()`. Per-domain overrides (`DomainConfig`) can set rate limits, retry schedule, and pin a domain to a specific VMTA name.

### Dependency pinning

Cargo.toml pins several dependencies to exact versions (`=0.7.5` axum, `=0.4.13` tower, `=0.5.2` tower-http, `=0.31.0` rusqlite, `=0.8.8` toml, `=4.4.18` clap, `=1.0.69` thiserror, `=1.10.0` uuid, `=2.2.6` indexmap). Don't casually run `cargo update` on these — bump deliberately and re-test.

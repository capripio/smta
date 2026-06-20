use axum::{
    extract::State,
    http::StatusCode,
    response::Json,
    routing::{get, post},
    Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::queue::store::{QueueStore, QueuedMessage};
use crate::vmta::rotation::VmtaRotator;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<QueueStore>,
    pub rotator: Arc<VmtaRotator>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/status", get(status_handler))
        .route("/queue", get(queue_handler))
        .route("/vmtas", get(vmtas_handler))
        .route("/send", post(send_handler))
        .route("/bounces", get(bounces_handler))
        .route("/metrics", get(metrics_handler))
        .with_state(state)
}

// GET /status
async fn status_handler() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "time": Utc::now().to_rfc3339(),
    }))
}

// GET /queue
async fn queue_handler(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let depth = state
        .store
        .queue_depth()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let total: u64 = depth.values().sum();
    Ok(Json(serde_json::json!({
        "total": total,
        "by_vmta": depth,
    })))
}

// GET /vmtas
async fn vmtas_handler(State(state): State<AppState>) -> Json<serde_json::Value> {
    let stats = state.rotator.stats();
    Json(serde_json::json!({ "vmtas": stats }))
}

// POST /send
#[derive(Deserialize)]
pub struct SendRequest {
    pub from: String,
    pub to: Vec<String>,
    pub raw_message: String,
    pub vmta: Option<String>,
}

#[derive(Serialize)]
pub struct SendResponse {
    pub queued: usize,
    pub ids: Vec<String>,
}

async fn send_handler(
    State(state): State<AppState>,
    Json(req): Json<SendRequest>,
) -> Result<Json<SendResponse>, (StatusCode, String)> {
    let mut ids = Vec::new();

    for to in &req.to {
        let domain = to.split('@').nth(1).unwrap_or("unknown").to_string();
        let vmta_name = req
            .vmta
            .clone()
            .or_else(|| {
                state
                    .rotator
                    .pick(&domain)
                    .map(|v| v.name.clone())
            })
            .unwrap_or_else(|| "default".to_string());

        let msg = QueuedMessage::new(
            req.from.clone(),
            to.clone(),
            vmta_name,
            req.raw_message.clone(),
        );
        let id = msg.id.clone();
        state
            .store
            .enqueue(&msg)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        ids.push(id);
    }

    Ok(Json(SendResponse {
        queued: ids.len(),
        ids,
    }))
}

// GET /bounces
async fn bounces_handler(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bounces = state
        .store
        .get_bounce_log(100)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({ "bounces": bounces })))
}

// GET /metrics  (Prometheus text format)
async fn metrics_handler(State(state): State<AppState>) -> String {
    let depth = state.store.queue_depth().unwrap_or_default();
    let vmta_stats = state.rotator.stats();

    let mut out = String::new();
    out.push_str("# HELP smta_queue_depth Messages pending delivery\n");
    out.push_str("# TYPE smta_queue_depth gauge\n");
    for (vmta, count) in &depth {
        out.push_str(&format!("smta_queue_depth{{vmta=\"{}\"}} {}\n", vmta, count));
    }

    out.push_str("# HELP smta_messages_sent Total messages sent per VMTA\n");
    out.push_str("# TYPE smta_messages_sent counter\n");
    for stat in &vmta_stats {
        out.push_str(&format!(
            "smta_messages_sent{{vmta=\"{}\",ip=\"{}\"}} {}\n",
            stat.name, stat.ip, stat.messages_sent
        ));
    }

    out
}

use anyhow::Result;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tracing::info;

use crate::api::routes::{build_router, AppState};
use crate::config::PmtaConfig;
use crate::queue::store::QueueStore;
use crate::vmta::rotation::VmtaRotator;

pub struct ApiServer {
    config: Arc<PmtaConfig>,
    store: Arc<QueueStore>,
    rotator: Arc<VmtaRotator>,
}

impl ApiServer {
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
            self.config.api.listen_addr, self.config.api.listen_port
        );

        let state = AppState {
            store: Arc::clone(&self.store),
            rotator: Arc::clone(&self.rotator),
        };

        let app = build_router(state);
        let listener = TcpListener::bind(&addr).await?;
        info!("REST API listening on http://{}", addr);

        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown.recv().await;
                info!("API server shutting down");
            })
            .await?;

        Ok(())
    }
}

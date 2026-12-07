use anyhow::Result;
use cilik_auth::AuthManager;
use cilik_bot::BotManager;
use cilik_config::AppConfig;
use cilik_copy::CopyEngine;
use cilik_db::{AppDatabase, InstanceLock};
use cilik_plugins::ClientManager;
use cilik_vc_client::VcSidecarClient;
use cilik_web::WebState;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

const LOG_HISTORY_CAPACITY: usize = 400;

#[derive(Clone)]
struct TeeLogMakeWriter {
    tx: broadcast::Sender<String>,
    history: Arc<Mutex<VecDeque<String>>>,
}

struct TeeLogWriter {
    tx: broadcast::Sender<String>,
    history: Arc<Mutex<VecDeque<String>>>,
    buf: Vec<u8>,
}

impl<'a> MakeWriter<'a> for TeeLogMakeWriter {
    type Writer = TeeLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeLogWriter {
            tx: self.tx.clone(),
            history: Arc::clone(&self.history),
            buf: Vec::with_capacity(256),
        }
    }
}

impl Write for TeeLogWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let _ = io::stdout().write_all(data);
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

impl Drop for TeeLogWriter {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buf);
        for raw_line in text.lines() {
            let line = raw_line.trim_end();
            if line.is_empty() {
                continue;
            }
            let owned = line.to_string();
            if let Ok(mut guard) = self.history.lock() {
                if guard.len() >= LOG_HISTORY_CAPACITY {
                    guard.pop_front();
                }
                guard.push_back(owned.clone());
            }
            let _ = self.tx.send(owned);
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let (log_tx, _) = broadcast::channel::<String>(512);
    let log_history: Arc<Mutex<VecDeque<String>>> =
        Arc::new(Mutex::new(VecDeque::with_capacity(LOG_HISTORY_CAPACITY)));

    let tee_writer = TeeLogMakeWriter {
        tx: log_tx.clone(),
        history: Arc::clone(&log_history),
    };

    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(tee_writer)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,cilik_server=debug")),
        )
        .init();

    info!("==========================================");
    info!("     Riaa Userbot v2 — Hybrid Rust Core   ");
    info!("==========================================");

    // 1. Load strict env-only configuration (no hardcoded secrets)
    let config = Arc::new(AppConfig::from_env()?);

    // 2. Connect to MongoDB Atlas (TLS verified) + Redis cache
    let db = AppDatabase::connect(&config.mongo_uri, &config.redis_url).await?;

    // 3. Acquire Distributed Instance Lock in MongoDB
    //    Protects 200+ customer sessions from AUTH_KEY_DUPLICATED during VPS migration!
    let instance_lock = InstanceLock::acquire(db.clone(), config.instance_lock_ttl_secs).await?;

    // 4. Wire core services
    let copy_engine = CopyEngine::new(
        config.copy_max_concurrent,
        config.copy_max_file_mb,
        config.copy_chunk_timeout_secs,
    );
    let vc_client = VcSidecarClient::new(
        config.vc_sidecar_url.clone(),
        config.vc_sidecar_token.clone(),
    )?;
    let auth_mgr = Arc::new(AuthManager::new());

    let client_manager = ClientManager::new(
        Arc::clone(&config),
        db.clone(),
        copy_engine,
        vc_client.clone(),
        log_tx.clone(),
    );

    let bot_manager = BotManager::new(
        Arc::clone(&config),
        db.clone(),
        client_manager.clone(),
        Arc::clone(&auth_mgr),
    )?;

    let shutdown = CancellationToken::new();

    // Ensure MongoDB indexes & default plan prices for Seller & Sales Tracking
    if let Err(e) = db.ensure_sales_indexes().await {
        tracing::warn!("Could not initialize sales indexes: {e}");
    }

    // 5. Start Bot control-plane background loops + Bot API long-polling
    bot_manager.spawn_background_loops(shutdown.clone());
    bot_manager.spawn_polling_loop(shutdown.clone());

    // 6. Start staggered cold-boot of all existing userbots (non-blocking relative to web dashboard)
    let boot_mgr = client_manager.clone();
    tokio::spawn(async move {
        if let Err(e) = boot_mgr.boot_all_staggered().await {
            error!("Error during staggered client boot: {e}");
        }
    });

    // 7. Start Axum Web Dashboard & Telegram Mini App
    let web_state = WebState {
        config: Arc::clone(&config),
        db: db.clone(),
        auth_mgr,
        clients: client_manager.clone(),
        bot: bot_manager,
        vc_client,
        log_tx,
        log_history,
    };
    let web_shutdown = shutdown.clone();
    let web_handle = tokio::spawn(async move {
        if let Err(e) = cilik_web::serve(web_state, web_shutdown).await {
            error!("Web server exited with error: {e}");
        }
    });

    // 8. Wait for SIGINT / SIGTERM for clean zero-downtime shutdown
    wait_for_shutdown_signal().await;
    warn!("Shutdown signal received — gracefully stopping all services...");
    shutdown.cancel();

    client_manager.shutdown_all().await;
    let _ = web_handle.await;

    // Release MongoDB Distributed Lock immediately so replacement VPS can take over!
    instance_lock.release().await;
    info!("Riaa Userbot v2 stopped cleanly.");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

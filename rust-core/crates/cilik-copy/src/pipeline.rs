use crate::media_pool::{
    DedicatedMediaSocket, MediaClientContext, SaveBigPartCall, SaveSmallPartCall,
};
use anyhow::{anyhow, Context, Result};
use dashmap::DashMap;
use grammers_client::Client;
use grammers_mtsender::{InvocationError, RpcError};
use grammers_session::Session;
use grammers_tl_types as tl;
use rand::Rng;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Standard Telegram MTProto file chunk size (512 KiB — maximum allowed by Telegram).
pub const CHUNK_SIZE: usize = 512 * 1024;
/// Telegram `upload.getFile` alignment unit when `precise = true`.
const GET_FILE_ALIGN: usize = 4096;
/// Files above 10 MiB MUST use `upload.saveBigFilePart` / `InputFileBig`.
pub const BIG_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
/// Bounded channel capacity: 24 chunks × 512 KiB = max 12 MiB RAM per active transfer!
pub const PIPELINE_CHANNEL_CAP: usize = 24;
/// Dedicated parallel TCP sockets per active download (1 chunk per socket, zero queue buildup).
pub const DOWNLOAD_CONCURRENCY: usize = 4;
/// Dedicated parallel TCP sockets per active upload (1 chunk per socket, zero queue buildup).
pub const UPLOAD_CONCURRENCY: usize = 4;
/// Maximum per-chunk network retry attempts (each timeout/IO retry opens a fresh TCP socket).
const MAX_CHUNK_ATTEMPTS: usize = 8;

/// Async callback used to refresh an expired `InputFileLocation` (`file_reference`) mid-stream
/// without restarting an active large-file download from 0%.
pub type LocationRefreshFn = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<tl::enums::InputFileLocation>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone)]
pub struct ChunkPayload {
    pub part_index: i32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: f64,
    pub percentage: f64,
    pub eta_secs: u64,
}

impl TransferProgress {
    pub fn compute(transferred: u64, total: u64, elapsed: Duration) -> Self {
        let secs = elapsed.as_secs_f64().max(0.001);
        let speed = transferred as f64 / secs;
        let pct = if total > 0 {
            ((transferred as f64 / total as f64) * 100.0).min(100.0)
        } else {
            0.0
        };
        let remaining = total.saturating_sub(transferred);
        let eta_secs = if speed > 1.0 {
            (remaining as f64 / speed).round() as u64
        } else {
            0
        };
        Self {
            transferred_bytes: transferred,
            total_bytes: total,
            speed_bytes_per_sec: speed,
            percentage: pct,
            eta_secs,
        }
    }

    pub fn format_html(&self, label: &str, task_id: &str) -> String {
        let filled = ((self.percentage / 10.0).round() as usize).min(10);
        let bar = format!("{}{}", "█".repeat(filled), "░".repeat(10 - filled));
        format!(
            "<b>{label}</b>\n\n\
             <code>[{bar}] {:.1}%</code>\n\
             <b>Task:</b> <code>{task_id}</code>\n\
             <b>Size:</b> <code>{} / {}</code>\n\
             <b>Speed:</b> <code>{}/s</code>\n\
             <b>ETA:</b> <code>{}s</code>",
            self.percentage,
            human_bytes(self.transferred_bytes),
            human_bytes(self.total_bytes),
            human_bytes(self.speed_bytes_per_sec as u64),
            self.eta_secs
        )
    }
}

/// Rate-limited progress tracker ensuring message edits happen at most once every `min_interval`
/// (4–6 seconds) — eliminates FloodWait spam while keeping progress smooth.
pub struct ProgressThrottler {
    min_interval: Duration,
    last_emit: Option<Instant>,
    started_at: Instant,
}

impl ProgressThrottler {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_emit: None,
            started_at: Instant::now(),
        }
    }

    pub fn should_emit(&mut self, transferred: u64, total: u64) -> Option<TransferProgress> {
        let now = Instant::now();
        let is_done = total > 0 && transferred >= total;
        let due = match self.last_emit {
            None => now.duration_since(self.started_at) >= Duration::from_millis(1500),
            Some(prev) => now.duration_since(prev) >= self.min_interval,
        };
        if is_done || due {
            self.last_emit = Some(now);
            Some(TransferProgress::compute(
                transferred,
                total,
                now.duration_since(self.started_at),
            ))
        } else {
            None
        }
    }
}

/// Shared Cross-DC state so all parallel download workers follow `FILE_MIGRATE` redirects together.
struct DcAuthState {
    active_dc: AtomicI32,
    fallback_authorized_dcs: Mutex<HashSet<i32>>,
}

impl DcAuthState {
    fn new(initial_dc: i32) -> Self {
        Self {
            active_dc: AtomicI32::new(initial_dc),
            fallback_authorized_dcs: Mutex::new(HashSet::new()),
        }
    }
}

/// Shared `InputFileLocation` wrapper allowing all parallel download workers to seamlessly refresh
/// an expired `file_reference` mid-download without restarting from chunk 0.
struct SharedDownloadLocation {
    current: RwLock<tl::enums::InputFileLocation>,
    refresher: Option<LocationRefreshFn>,
    refresh_mutex: Mutex<()>,
}

impl SharedDownloadLocation {
    fn new(initial: tl::enums::InputFileLocation, refresher: Option<LocationRefreshFn>) -> Self {
        Self {
            current: RwLock::new(initial),
            refresher,
            refresh_mutex: Mutex::new(()),
        }
    }

    async fn snapshot(&self) -> tl::enums::InputFileLocation {
        self.current.read().await.clone()
    }

    async fn try_refresh(&self, failed_loc: &tl::enums::InputFileLocation) -> Result<bool> {
        let Some(ref refresher) = self.refresher else {
            return Ok(false);
        };
        let _guard = self.refresh_mutex.lock().await;
        {
            let cur = self.current.read().await;
            if extract_file_ref_bytes(&cur) != extract_file_ref_bytes(failed_loc) {
                return Ok(true);
            }
        }
        let fresh = (refresher)().await?;
        let mut slot = self.current.write().await;
        *slot = fresh;
        info!("Refreshed expired Telegram file_reference mid-transfer without losing progress");
        Ok(true)
    }
}

fn extract_file_ref_bytes(loc: &tl::enums::InputFileLocation) -> &[u8] {
    match loc {
        tl::enums::InputFileLocation::InputPhotoFileLocation(p) => &p.file_reference,
        tl::enums::InputFileLocation::InputDocumentFileLocation(d) => &d.file_reference,
        _ => &[],
    }
}

/// Record the first real error (ignoring secondary channel-closed errors) and cancel sibling tasks.
async fn fail_transfer(
    first_error: &Arc<Mutex<Option<anyhow::Error>>>,
    transfer_cancel: &CancellationToken,
    err: anyhow::Error,
) {
    let mut slot = first_error.lock().await;
    if slot.is_none() {
        *slot = Some(err);
    }
    transfer_cancel.cancel();
}

/// Global concurrency-controlled, multi-socket, anti-stuck media transfer engine.
#[derive(Clone)]
pub struct CopyEngine {
    semaphore: Arc<Semaphore>,
    active_tasks: Arc<DashMap<String, CancellationToken>>,
    media_clients: Arc<DashMap<i64, MediaClientContext>>,
    chunk_timeout: Duration,
    max_file_bytes: u64,
}

impl CopyEngine {
    pub fn new(max_concurrent: usize, max_file_mb: u64, chunk_timeout_secs: u64) -> Self {
        let effective_concurrent = max_concurrent.max(12);
        let effective_timeout_secs = chunk_timeout_secs.max(65);
        let effective_max_mb = max_file_mb.max(4096);
        Self {
            semaphore: Arc::new(Semaphore::new(effective_concurrent)),
            active_tasks: Arc::new(DashMap::new()),
            media_clients: Arc::new(DashMap::new()),
            chunk_timeout: Duration::from_secs(effective_timeout_secs),
            max_file_bytes: effective_max_mb * 1024 * 1024,
        }
    }

    pub fn max_file_bytes(&self) -> u64 {
        self.max_file_bytes
    }

    /// Register a dedicated multi-socket `MediaClientContext` for an online userbot session.
    pub fn register_media_client<S>(&self, user_id: i64, session: Arc<S>, api_id: i32)
    where
        S: Session + Sized,
        S::Error: std::error::Error + Send + Sync + 'static,
    {
        let ctx = MediaClientContext::new(user_id, session, api_id);
        if let Some(old) = self.media_clients.insert(user_id, ctx) {
            tokio::spawn(async move {
                old.shutdown().await;
            });
        }
    }

    /// Disconnect all pooled dedicated media sockets and cancel active transfers for `user_id`.
    pub async fn unregister_media_client(&self, user_id: i64) {
        let prefixes = [
            format!("{user_id}-"),
            format!("story-{user_id}-"),
            format!("send-{user_id}-"),
        ];
        let keys: Vec<String> = self
            .active_tasks
            .iter()
            .filter(|e| prefixes.iter().any(|p| e.key().starts_with(p)))
            .map(|e| e.key().clone())
            .collect();
        for key in keys {
            if let Some((_, tok)) = self.active_tasks.remove(&key) {
                tok.cancel();
            }
        }
        if let Some((_, ctx)) = self.media_clients.remove(&user_id) {
            ctx.shutdown().await;
        }
    }

    pub fn media_client(&self, user_id: i64) -> Option<MediaClientContext> {
        self.media_clients.get(&user_id).map(|e| e.value().clone())
    }

    pub fn register_task(&self, task_id: String) -> CancellationToken {
        let token = CancellationToken::new();
        self.active_tasks.insert(task_id, token.clone());
        token
    }

    pub fn cancel_task(&self, task_id: &str) -> bool {
        let mut cancelled = false;
        if let Some((_, token)) = self.active_tasks.remove(task_id) {
            token.cancel();
            cancelled = true;
        }
        let child_prefix = format!("{task_id}-");
        let child_keys: Vec<String> = self
            .active_tasks
            .iter()
            .filter(|entry| entry.key().starts_with(&child_prefix))
            .map(|entry| entry.key().clone())
            .collect();
        for key in child_keys {
            if let Some((_, token)) = self.active_tasks.remove(&key) {
                token.cancel();
                cancelled = true;
            }
        }
        cancelled
    }

    pub fn unregister_task(&self, task_id: &str) {
        self.active_tasks.remove(task_id);
    }

    pub fn active_count(&self) -> usize {
        self.active_tasks.len()
    }

    /// Lightweight single-shot thumbnail / small-file transfer (<= 512 KiB) over dedicated media socket.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_and_upload_small_file(
        &self,
        client: &Client,
        media_ctx: Option<&MediaClientContext>,
        location: tl::enums::InputFileLocation,
        refresher: Option<LocationRefreshFn>,
        source_dc_id: i32,
        file_name: String,
        cancel: Option<&CancellationToken>,
    ) -> Result<tl::enums::InputFile> {
        let dummy_cancel = CancellationToken::new();
        let tok = cancel.unwrap_or(&dummy_cancel);
        let dc_state = Arc::new(DcAuthState::new(source_dc_id));
        let shared_loc = SharedDownloadLocation::new(location, refresher);
        let timeout = Duration::from_secs(30);
        let mut dl_sock: Option<DedicatedMediaSocket> = None;

        let mut buf: Vec<u8> = Vec::new();
        loop {
            if tok.is_cancelled() {
                if let Some(s) = dl_sock.take() {
                    s.disconnect().await;
                }
                return Err(anyhow!("Dibatalkan."));
            }
            let remaining = CHUNK_SIZE.saturating_sub(buf.len());
            if remaining == 0 {
                break;
            }
            let req_offset = buf.len() & !(GET_FILE_ALIGN - 1);
            let skip = buf.len() - req_offset;
            let raw_limit = (remaining + skip).min(CHUNK_SIZE);
            let req_limit = next_valid_get_file_limit(req_offset, raw_limit);

            let bytes = match fetch_chunk_with_retry(
                client,
                media_ctx,
                &mut dl_sock,
                &shared_loc,
                &dc_state,
                req_offset as i64,
                req_limit,
                timeout,
                tok,
            )
            .await
            {
                Ok(b) => b,
                Err(e) => {
                    if let Some(s) = dl_sock.take() {
                        s.disconnect().await;
                    }
                    return Err(e);
                }
            };

            if bytes.len() <= skip {
                break;
            }
            let slice = &bytes[skip..];
            let take = slice.len().min(remaining);
            buf.extend_from_slice(&slice[..take]);
            if bytes.len() < req_limit as usize {
                break;
            }
        }

        if let (Some(mc), Some(clean_dl)) = (media_ctx, dl_sock.take()) {
            mc.checkin_clean_socket(clean_dl).await;
        }

        if buf.is_empty() {
            return Err(anyhow!("Thumbnail kosong."));
        }

        let file_id: i64 = rand::rng().random();
        let mut ul_sock: Option<DedicatedMediaSocket> = None;
        if let Err(e) = upload_chunk_with_retry(
            client,
            media_ctx,
            &mut ul_sock,
            file_id,
            0,
            1,
            false,
            buf,
            timeout,
            tok,
        )
        .await
        {
            if let Some(s) = ul_sock.take() {
                s.disconnect().await;
            }
            return Err(e);
        }
        if let (Some(mc), Some(clean_ul)) = (media_ctx, ul_sock.take()) {
            mc.checkin_clean_socket(clean_ul).await;
        }

        Ok(tl::enums::InputFile::File(tl::types::InputFile {
            id: file_id,
            parts: 1,
            name: file_name,
            md5_checksum: String::new(),
        }))
    }

    /// Pipelined Zero-Disk Multi-Socket MTProto Stream Transfer (Pyrogram `Session(is_media=True)` parity).
    #[allow(clippy::too_many_arguments)]
    pub async fn stream_reupload_file<F>(
        &self,
        client: &Client,
        media_ctx: Option<MediaClientContext>,
        task_id: &str,
        location: tl::enums::InputFileLocation,
        refresher: Option<LocationRefreshFn>,
        source_dc_id: i32,
        total_size: u64,
        file_name: String,
        on_progress: F,
    ) -> Result<tl::enums::InputFile>
    where
        F: Fn(TransferProgress) + Send + Sync + 'static,
    {
        if total_size > self.max_file_bytes {
            return Err(anyhow!(
                "Ukuran file ({}) melebihi batas server ({}).",
                human_bytes(total_size),
                human_bytes(self.max_file_bytes)
            ));
        }

        let cancel = self.register_task(task_id.to_string());
        let _guard = TaskCleanupGuard {
            tasks: Arc::clone(&self.active_tasks),
            task_id: task_id.to_string(),
        };

        // 1. Per-user concurrency guard (prevents 1 user opening 50+ simultaneous sockets -> 429)
        let _user_permit = if let Some(ref mc) = media_ctx {
            Some(tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("Transfer dibatalkan saat antre.")),
                p = mc.user_semaphore().acquire_owned() => p.context("User media semaphore closed")?,
            })
        } else {
            None
        };

        // 2. Server-wide concurrency guard
        let _global_permit = tokio::select! {
            _ = cancel.cancelled() => return Err(anyhow!("Transfer dibatalkan saat antre.")),
            permit = self.semaphore.clone().acquire_owned() => {
                permit.context("CopyEngine semaphore closed")?
            }
        };

        let is_big = total_size > BIG_FILE_THRESHOLD;
        let known_total_parts = if total_size > 0 {
            total_size.div_ceil(CHUNK_SIZE as u64).max(1) as i32
        } else {
            1
        };
        let dl_workers = if total_size > 0 {
            (known_total_parts as usize).clamp(1, DOWNLOAD_CONCURRENCY)
        } else {
            1
        };
        let ul_workers = if total_size > 0 {
            (known_total_parts as usize).clamp(1, UPLOAD_CONCURRENCY)
        } else {
            1
        };
        let file_id: i64 = rand::rng().random();

        let (tx, rx) = mpsc::channel::<ChunkPayload>(PIPELINE_CHANNEL_CAP);
        let chunk_timeout = self.chunk_timeout;
        let transfer_cancel = cancel.child_token();
        let first_error: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));
        let dc_state = Arc::new(DcAuthState::new(source_dc_id));
        let shared_loc = Arc::new(SharedDownloadLocation::new(location, refresher));
        let downloaded_parts = Arc::new(AtomicI32::new(0));
        let uploaded_bytes = Arc::new(AtomicU64::new(0));
        let uploaded_parts = Arc::new(AtomicI32::new(0));

        // Task A: Persistent Multi-Socket Chunk Downloader Pool
        let dl_client = client.clone();
        let dl_media_ctx = media_ctx.clone();
        let dl_cancel = transfer_cancel.clone();
        let dl_first_err = Arc::clone(&first_error);
        let dl_dc_state = Arc::clone(&dc_state);
        let dl_parts_counter = Arc::clone(&downloaded_parts);
        let dl_shared_loc = Arc::clone(&shared_loc);
        let dl_task_id = task_id.to_string();
        let dl_handle = tokio::spawn(async move {
            if total_size > 0 {
                let next_part = Arc::new(AtomicI64::new(0));
                let mut workers = tokio::task::JoinSet::new();

                for _ in 0..dl_workers {
                    let c = dl_client.clone();
                    let mctx = dl_media_ctx.clone();
                    let sloc = Arc::clone(&dl_shared_loc);
                    let dcs = Arc::clone(&dl_dc_state);
                    let np = Arc::clone(&next_part);
                    let pc = Arc::clone(&dl_parts_counter);
                    let tx_w = tx.clone();
                    let tok = dl_cancel.clone();
                    let ferr = Arc::clone(&dl_first_err);
                    let tid = dl_task_id.clone();

                    workers.spawn(async move {
                        let mut worker_sock: Option<DedicatedMediaSocket> = None;

                        loop {
                            if tok.is_cancelled() {
                                if let Some(s) = worker_sock.take() {
                                    s.disconnect().await;
                                }
                                return Ok::<(), anyhow::Error>(());
                            }
                            let part_idx = np.fetch_add(1, Ordering::Relaxed);
                            if part_idx >= known_total_parts as i64 {
                                break;
                            }

                            let base_offset = (part_idx as u64) * (CHUNK_SIZE as u64);
                            let expected_len = total_size
                                .saturating_sub(base_offset)
                                .min(CHUNK_SIZE as u64) as usize;
                            if expected_len == 0 {
                                break;
                            }

                            let mut buf = Vec::with_capacity(expected_len);
                            let mut eof = false;
                            while buf.len() < expected_len {
                                if tok.is_cancelled() {
                                    if let Some(s) = worker_sock.take() {
                                        s.disconnect().await;
                                    }
                                    return Ok(());
                                }
                                let cur_abs = base_offset as usize + buf.len();
                                let req_offset = cur_abs & !(GET_FILE_ALIGN - 1);
                                let skip = cur_abs - req_offset;
                                let remaining = expected_len - buf.len();
                                let raw_limit = (remaining + skip).min(CHUNK_SIZE);
                                let req_limit = next_valid_get_file_limit(req_offset, raw_limit);

                                match fetch_chunk_with_retry(
                                    &c,
                                    mctx.as_ref(),
                                    &mut worker_sock,
                                    &sloc,
                                    &dcs,
                                    req_offset as i64,
                                    req_limit,
                                    chunk_timeout,
                                    &tok,
                                )
                                .await
                                {
                                    Ok(bytes) => {
                                        if bytes.len() <= skip {
                                            eof = true;
                                            break;
                                        }
                                        let slice = &bytes[skip..];
                                        let take = slice.len().min(remaining);
                                        buf.extend_from_slice(&slice[..take]);
                                        if bytes.len() < req_limit as usize {
                                            eof = true;
                                            break;
                                        }
                                    }
                                    Err(err) => {
                                        if let Some(s) = worker_sock.take() {
                                            s.disconnect().await;
                                        }
                                        warn!(task_id = %tid, part_idx, error = %err, "Download worker failed");
                                        fail_transfer(&ferr, &tok, err).await;
                                        return Ok(());
                                    }
                                }
                            }

                            if buf.is_empty() {
                                if part_idx == 0 {
                                    if let Some(s) = worker_sock.take() {
                                        s.disconnect().await;
                                    }
                                    let err = anyhow!(
                                        "File kosong atau tidak dapat diakses dari server Telegram."
                                    );
                                    fail_transfer(&ferr, &tok, err).await;
                                    return Ok(());
                                } else if eof {
                                    debug!(task_id = %tid, part_idx, "Reached EOF early before expected part");
                                }
                                break;
                            }

                            let payload = ChunkPayload {
                                part_index: part_idx as i32,
                                bytes: buf,
                            };

                            tokio::select! {
                                _ = tok.cancelled() => {
                                    if let Some(s) = worker_sock.take() {
                                        s.disconnect().await;
                                    }
                                    return Ok(());
                                }
                                res = tx_w.send(payload) => {
                                    if res.is_err() {
                                        if let Some(s) = worker_sock.take() {
                                            s.disconnect().await;
                                        }
                                        return Ok(());
                                    }
                                    pc.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }

                        if !tok.is_cancelled() {
                            if let (Some(ref mc), Some(clean_sock)) = (&mctx, worker_sock.take()) {
                                mc.checkin_clean_socket(clean_sock).await;
                            }
                        } else if let Some(s) = worker_sock.take() {
                            s.disconnect().await;
                        }
                        Ok(())
                    });
                }
                drop(tx);

                while let Some(joined) = workers.join_next().await {
                    if let Err(je) = joined {
                        fail_transfer(
                            &dl_first_err,
                            &dl_cancel,
                            anyhow!("Downloader worker panicked: {je}"),
                        )
                        .await;
                    }
                }
            } else {
                // EOF-driven sequential download (used for Photos & unknown-size media)
                let mut worker_sock: Option<DedicatedMediaSocket> = None;
                let mut offset: i64 = 0;
                let mut part_index: i32 = 0;
                loop {
                    if dl_cancel.is_cancelled() {
                        break;
                    }
                    let bytes = match fetch_chunk_with_retry(
                        &dl_client,
                        dl_media_ctx.as_ref(),
                        &mut worker_sock,
                        &dl_shared_loc,
                        &dl_dc_state,
                        offset,
                        CHUNK_SIZE as i32,
                        chunk_timeout,
                        &dl_cancel,
                    )
                    .await
                    {
                        Ok(b) => b,
                        Err(err) => {
                            if offset > 0 && err.to_string().contains("OFFSET_INVALID") {
                                break;
                            }
                            if let Some(s) = worker_sock.take() {
                                s.disconnect().await;
                            }
                            fail_transfer(&dl_first_err, &dl_cancel, err).await;
                            break;
                        }
                    };
                    if bytes.is_empty() {
                        break;
                    }
                    let chunk_len = bytes.len();
                    offset += chunk_len as i64;
                    tokio::select! {
                        _ = dl_cancel.cancelled() => break,
                        res = tx.send(ChunkPayload { part_index, bytes }) => {
                            if res.is_err() {
                                break;
                            }
                        }
                    }
                    part_index += 1;
                    dl_parts_counter.fetch_add(1, Ordering::Relaxed);
                    if chunk_len < CHUNK_SIZE {
                        break;
                    }
                }
                if !dl_cancel.is_cancelled() {
                    if let (Some(ref mc), Some(clean_sock)) = (&dl_media_ctx, worker_sock.take()) {
                        mc.checkin_clean_socket(clean_sock).await;
                    }
                } else if let Some(s) = worker_sock.take() {
                    s.disconnect().await;
                }
                drop(tx);
            }
        });

        // Task B: Persistent Multi-Socket Chunk Uploader Pool
        let ul_client = client.clone();
        let ul_media_ctx = media_ctx;
        let ul_cancel = transfer_cancel.clone();
        let ul_first_err = Arc::clone(&first_error);
        let ul_bytes_counter = Arc::clone(&uploaded_bytes);
        let ul_parts_counter = Arc::clone(&uploaded_parts);
        let ul_task_id = task_id.to_string();
        let on_progress = Arc::new(on_progress);
        let shared_rx = Arc::new(Mutex::new(rx));
        let shared_throttler =
            Arc::new(Mutex::new(ProgressThrottler::new(Duration::from_secs(4))));

        let ul_handle = tokio::spawn(async move {
            let mut workers = tokio::task::JoinSet::new();

            for _ in 0..ul_workers {
                let c = ul_client.clone();
                let mctx = ul_media_ctx.clone();
                let rx_ref = Arc::clone(&shared_rx);
                let tok = ul_cancel.clone();
                let ferr = Arc::clone(&ul_first_err);
                let bytes_ctr = Arc::clone(&ul_bytes_counter);
                let parts_ctr = Arc::clone(&ul_parts_counter);
                let throttler_ref = Arc::clone(&shared_throttler);
                let prog_cb = Arc::clone(&on_progress);
                let tid = ul_task_id.clone();

                workers.spawn(async move {
                    let mut worker_sock: Option<DedicatedMediaSocket> = None;

                    loop {
                        if tok.is_cancelled() {
                            if let Some(s) = worker_sock.take() {
                                s.disconnect().await;
                            }
                            return;
                        }

                        let next_chunk = {
                            let mut guard = tokio::select! {
                                _ = tok.cancelled() => {
                                    if let Some(s) = worker_sock.take() {
                                        s.disconnect().await;
                                    }
                                    return;
                                }
                                g = rx_ref.lock() => g,
                            };
                            tokio::select! {
                                _ = tok.cancelled() => None,
                                item = guard.recv() => item,
                            }
                        };

                        let Some(chunk) = next_chunk else {
                            break;
                        };
                        if chunk.bytes.is_empty() {
                            continue;
                        }
                        if total_size > 0 && chunk.part_index >= known_total_parts {
                            warn!(
                                task_id = %tid,
                                part_index = chunk.part_index,
                                known_total_parts,
                                "Skipping out-of-range chunk part"
                            );
                            continue;
                        }

                        let chunk_len = chunk.bytes.len() as u64;
                        let p_idx = chunk.part_index;
                        if let Err(err) = upload_chunk_with_retry(
                            &c,
                            mctx.as_ref(),
                            &mut worker_sock,
                            file_id,
                            p_idx,
                            known_total_parts,
                            is_big,
                            chunk.bytes,
                            chunk_timeout,
                            &tok,
                        )
                        .await
                        {
                            if let Some(s) = worker_sock.take() {
                                s.disconnect().await;
                            }
                            warn!(
                                task_id = %tid,
                                part_index = p_idx,
                                total_parts = known_total_parts,
                                is_big,
                                chunk_len,
                                error = %err,
                                "Upload worker failed"
                            );
                            fail_transfer(&ferr, &tok, err).await;
                            return;
                        }

                        let total_up =
                            bytes_ctr.fetch_add(chunk_len, Ordering::Relaxed) + chunk_len;
                        parts_ctr.fetch_add(1, Ordering::Relaxed);
                        let maybe_prog = {
                            let mut th = throttler_ref.lock().await;
                            th.should_emit(total_up, total_size)
                        };
                        if let Some(prog) = maybe_prog {
                            prog_cb(prog);
                        }
                    }

                    if !tok.is_cancelled() {
                        if let (Some(ref mc), Some(clean_sock)) = (&mctx, worker_sock.take()) {
                            mc.checkin_clean_socket(clean_sock).await;
                        }
                    } else if let Some(s) = worker_sock.take() {
                        s.disconnect().await;
                    }
                });
            }

            while let Some(joined) = workers.join_next().await {
                if let Err(je) = joined {
                    if !je.is_cancelled() {
                        fail_transfer(
                            &ul_first_err,
                            &ul_cancel,
                            anyhow!("Uploader worker panicked: {je}"),
                        )
                        .await;
                    }
                }
            }
        });

        let (dl_res, ul_res) = tokio::join!(dl_handle, ul_handle);
        if let Err(je) = ul_res {
            return Err(anyhow!("Uploader task panicked: {je}"));
        }
        if let Err(je) = dl_res {
            return Err(anyhow!("Downloader task panicked: {je}"));
        }

        if let Some(err) = first_error.lock().await.take() {
            return Err(err);
        }
        if cancel.is_cancelled() {
            return Err(anyhow!("Transfer dibatalkan oleh pengguna."));
        }

        let final_ul_parts = uploaded_parts.load(Ordering::Relaxed);
        let final_dl_parts = downloaded_parts.load(Ordering::Relaxed);
        if final_ul_parts == 0 {
            return Err(anyhow!("Tidak ada data media yang berhasil diunggah."));
        }
        if is_big && total_size > 0 && final_ul_parts != known_total_parts {
            return Err(anyhow!(
                "Jumlah part terunggah tidak lengkap ({final_ul_parts}/{known_total_parts})."
            ));
        }

        let final_parts = if total_size > 0 {
            final_ul_parts.max(final_dl_parts).min(known_total_parts).max(1)
        } else {
            final_ul_parts.max(final_dl_parts).max(1)
        };
        debug!(
            task_id,
            final_parts,
            dl_workers,
            ul_workers,
            is_big,
            bytes = uploaded_bytes.load(Ordering::Relaxed),
            "Multi-socket dedicated pipelined stream transfer completed"
        );

        if is_big {
            Ok(tl::enums::InputFile::Big(tl::types::InputFileBig {
                id: file_id,
                parts: final_parts,
                name: file_name,
            }))
        } else {
            Ok(tl::enums::InputFile::File(tl::types::InputFile {
                id: file_id,
                parts: final_parts,
                name: file_name,
                md5_checksum: String::new(),
            }))
        }
    }
}

struct TaskCleanupGuard {
    tasks: Arc<DashMap<String, CancellationToken>>,
    task_id: String,
}

impl Drop for TaskCleanupGuard {
    fn drop(&mut self) {
        self.tasks.remove(&self.task_id);
    }
}

/// Fallback Cross-DC authorization helper used ONLY when `media_ctx` is `None`.
async fn ensure_dc_authorized_fallback(
    client: &Client,
    dc_state: &DcAuthState,
    target_dc: i32,
) -> Result<bool> {
    let mut auth_set = dc_state.fallback_authorized_dcs.lock().await;
    if auth_set.contains(&target_dc) {
        return Ok(true);
    }

    let exported = match client
        .invoke(&tl::functions::auth::ExportAuthorization { dc_id: target_dc })
        .await
    {
        Ok(tl::enums::auth::ExportedAuthorization::Authorization(auth)) => auth,
        Err(InvocationError::Rpc(RpcError { ref name, .. }))
            if name == "DC_ID_INVALID" || name == "USER_MIGRATE" =>
        {
            return Ok(false);
        }
        Err(err) => {
            return Err(anyhow!(
                "auth.exportAuthorization(dc={target_dc}) gagal: {err}"
            ));
        }
    };

    client
        .invoke_in_dc(
            target_dc,
            &tl::functions::auth::ImportAuthorization {
                id: exported.id,
                bytes: exported.bytes,
            },
        )
        .await
        .map_err(|e| anyhow!("auth.importAuthorization(dc={target_dc}) gagal: {e}"))?;

    auth_set.insert(target_dc);
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_chunk_with_retry(
    client: &Client,
    media_ctx: Option<&MediaClientContext>,
    worker_sock: &mut Option<DedicatedMediaSocket>,
    shared_loc: &SharedDownloadLocation,
    dc_state: &DcAuthState,
    offset: i64,
    limit: i32,
    chunk_timeout: Duration,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let mut attempt = 0usize;
    let mut dc_auth_attempts = 0usize;
    let mut ref_refresh_attempts = 0usize;
    let mut flood_waits = 0usize;

    while attempt < MAX_CHUNK_ATTEMPTS {
        if cancel.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }

        let current_loc = shared_loc.snapshot().await;
        let req = tl::functions::upload::GetFile {
            precise: true,
            cdn_supported: false,
            location: current_loc.clone(),
            offset,
            limit,
        };
        let current_dc = dc_state.active_dc.load(Ordering::Relaxed);

        let res = if let Some(mc) = media_ctx {
            let target_dc = if current_dc > 0 {
                current_dc
            } else {
                mc.home_dc_id()
            };

            let mut sock = match worker_sock.take() {
                Some(s) if s.dc_id() == target_dc && s.is_alive() => s,
                Some(old_sock) => {
                    if old_sock.is_alive() {
                        mc.checkin_clean_socket(old_sock).await;
                    } else {
                        old_sock.disconnect().await;
                    }
                    match mc.checkout_socket(client, target_dc, cancel).await {
                        Ok(s) => s,
                        Err(e) => {
                            attempt += 1;
                            if attempt >= MAX_CHUNK_ATTEMPTS {
                                return Err(e);
                            }
                            sleep_jittered_backoff(attempt, cancel).await?;
                            continue;
                        }
                    }
                }
                None => match mc.checkout_socket(client, target_dc, cancel).await {
                    Ok(s) => s,
                    Err(e) => {
                        attempt += 1;
                        if attempt >= MAX_CHUNK_ATTEMPTS {
                            return Err(e);
                        }
                        sleep_jittered_backoff(attempt, cancel).await?;
                        continue;
                    }
                },
            };

            let io_res = tokio::select! {
                _ = cancel.cancelled() => {
                    sock.disconnect().await;
                    return Err(anyhow!("Dibatalkan."));
                }
                r = tokio::time::timeout(chunk_timeout, sock.get_file(req)) => r,
            };

            match io_res {
                Ok(Ok(val)) => {
                    *worker_sock = Some(sock);
                    Ok(Ok(val))
                }
                Ok(Err(InvocationError::Rpc(rpc_err))) => {
                    *worker_sock = Some(sock);
                    Ok(Err(InvocationError::Rpc(rpc_err)))
                }
                Ok(Err(other_err)) => {
                    sock.disconnect().await;
                    Ok(Err(other_err))
                }
                Err(elapsed) => {
                    sock.disconnect().await;
                    Err(elapsed)
                }
            }
        } else {
            let call_fut = async {
                if current_dc > 0 {
                    client.invoke_in_dc(current_dc, &req).await
                } else {
                    client.invoke(&req).await
                }
            };
            tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                r = tokio::time::timeout(chunk_timeout, call_fut) => r,
            }
        };

        match res {
            Ok(Ok(tl::enums::upload::File::File(f))) => return Ok(f.bytes),
            Ok(Ok(tl::enums::upload::File::CdnRedirect(_))) => {
                return Err(anyhow!(
                    "CDN redirect file tidak didukung pada mode direct stream."
                ));
            }
            Ok(Err(InvocationError::Rpc(rpc_err))) => {
                if rpc_err.is("FILE_REFERENCE_*") {
                    if ref_refresh_attempts < 3 {
                        ref_refresh_attempts += 1;
                        match shared_loc.try_refresh(&current_loc).await {
                            Ok(true) => continue,
                            Ok(false) => {}
                            Err(re) => {
                                warn!(offset, error = %re, "Mid-stream file_reference refresh failed");
                            }
                        }
                    }
                    return Err(anyhow!(
                        "FILE_REFERENCE_EXPIRED: referensi media kedaluwarsa."
                    ));
                }

                if matches!(
                    rpc_err.name.as_str(),
                    "FILE_MIGRATE" | "NETWORK_MIGRATE" | "USER_MIGRATE"
                ) {
                    if let Some(new_dc) = rpc_err.value.map(|v| v as i32).filter(|&d| d > 0) {
                        debug!(
                            old_dc = current_dc,
                            target_dc = new_dc,
                            "Switching download workers to migrated DC"
                        );
                        dc_state.active_dc.store(new_dc, Ordering::Relaxed);
                        if media_ctx.is_none() && dc_auth_attempts < 4 {
                            dc_auth_attempts += 1;
                            if let Ok(false) =
                                ensure_dc_authorized_fallback(client, dc_state, new_dc).await
                            {
                                dc_state.active_dc.store(0, Ordering::Relaxed);
                            }
                        }
                        continue;
                    }
                }

                if rpc_err.name == "AUTH_KEY_UNREGISTERED" && dc_auth_attempts < 4 {
                    dc_auth_attempts += 1;
                    if let Some(mc) = media_ctx {
                        let target_dc = if current_dc > 0 {
                            current_dc
                        } else {
                            mc.home_dc_id()
                        };
                        if target_dc != mc.home_dc_id() {
                            if let Some(mut sock) = worker_sock.take() {
                                match mc
                                    .reauthorize_foreign_dc(client, target_dc, &mut sock, cancel)
                                    .await
                                {
                                    Ok(()) => {
                                        *worker_sock = Some(sock);
                                        continue;
                                    }
                                    Err(ae) => {
                                        sock.disconnect().await;
                                        mc.invalidate_foreign_dc_key(target_dc).await;
                                        warn!(
                                            target_dc,
                                            error = %ae,
                                            "Foreign DC re-authorization failed — invalidated DC key for fresh DH handshake"
                                        );
                                        continue;
                                    }
                                }
                            }
                        }
                    } else if current_dc > 0 {
                        match ensure_dc_authorized_fallback(client, dc_state, current_dc).await {
                            Ok(true) => continue,
                            Ok(false) | Err(_) => {
                                dc_state.active_dc.store(0, Ordering::Relaxed);
                                continue;
                            }
                        }
                    }
                }

                if matches!(
                    rpc_err.name.as_str(),
                    "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "SLOWMODE_WAIT"
                ) && flood_waits < 8
                {
                    flood_waits += 1;
                    let sleep_secs = (rpc_err.value.unwrap_or(5) as u64 + 1).min(300);
                    warn!(
                        wait_secs = sleep_secs,
                        offset,
                        "FloodWait during chunk download, sleeping and resuming"
                    );
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                        _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                    }
                    continue;
                }

                attempt += 1;
                if attempt >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow!("Gagal download chunk @offset {offset}: {rpc_err}"));
                }
                sleep_jittered_backoff(attempt, cancel).await?;
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                if let Some(wait_secs) = extract_wait_seconds_fallback(&msg) {
                    if flood_waits < 8 {
                        flood_waits += 1;
                        let sleep_secs = (wait_secs + 1).min(300);
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                            _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                        }
                        continue;
                    }
                }
                attempt += 1;
                warn!(
                    attempt,
                    offset,
                    error = %msg,
                    "Transient network error during chunk download — reconnecting fresh socket"
                );
                if attempt >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow!("Gagal download chunk @offset {offset}: {msg}"));
                }
                sleep_jittered_backoff(attempt, cancel).await?;
            }
            Err(_) => {
                attempt += 1;
                warn!(
                    attempt,
                    offset,
                    "Chunk download timed out — old socket closed, retrying on fresh TCP socket"
                );
                if attempt >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow!(
                        "Timeout download chunk di offset {offset} setelah {MAX_CHUNK_ATTEMPTS} percobaan."
                    ));
                }
                sleep_jittered_backoff(attempt, cancel).await?;
            }
        }
    }
    Err(anyhow!("Gagal download chunk @offset {offset}."))
}

#[allow(clippy::too_many_arguments)]
async fn upload_chunk_with_retry(
    client: &Client,
    media_ctx: Option<&MediaClientContext>,
    worker_sock: &mut Option<DedicatedMediaSocket>,
    file_id: i64,
    part_index: i32,
    total_parts: i32,
    is_big: bool,
    bytes: Vec<u8>,
    chunk_timeout: Duration,
    cancel: &CancellationToken,
) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let chunk_len = bytes.len();

    // Move `bytes` into an `Arc` ONCE outside the retry loop (0-byte clones across channel & retries!).
    enum UploadReq {
        Big(Arc<SaveBigPartCall>),
        Small(Arc<SaveSmallPartCall>),
    }

    let req = if is_big {
        UploadReq::Big(Arc::new(tl::functions::InvokeWithoutUpdates {
            query: tl::functions::upload::SaveBigFilePart {
                file_id,
                file_part: part_index,
                file_total_parts: total_parts,
                bytes,
            },
        }))
    } else {
        UploadReq::Small(Arc::new(tl::functions::InvokeWithoutUpdates {
            query: tl::functions::upload::SaveFilePart {
                file_id,
                file_part: part_index,
                bytes,
            },
        }))
    };

    let mut attempt = 0usize;
    let mut flood_waits = 0usize;

    while attempt < MAX_CHUNK_ATTEMPTS {
        if cancel.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }

        let res = if let Some(mc) = media_ctx {
            let home_dc = mc.home_dc_id();
            let mut sock = match worker_sock.take() {
                Some(s) if s.dc_id() == home_dc && s.is_alive() => s,
                Some(old_sock) => {
                    if old_sock.is_alive() {
                        mc.checkin_clean_socket(old_sock).await;
                    } else {
                        old_sock.disconnect().await;
                    }
                    match mc.checkout_socket(client, home_dc, cancel).await {
                        Ok(s) => s,
                        Err(e) => {
                            attempt += 1;
                            if attempt >= MAX_CHUNK_ATTEMPTS {
                                return Err(e);
                            }
                            sleep_jittered_backoff(attempt, cancel).await?;
                            continue;
                        }
                    }
                }
                None => match mc.checkout_socket(client, home_dc, cancel).await {
                    Ok(s) => s,
                    Err(e) => {
                        attempt += 1;
                        if attempt >= MAX_CHUNK_ATTEMPTS {
                            return Err(e);
                        }
                        sleep_jittered_backoff(attempt, cancel).await?;
                        continue;
                    }
                },
            };

            let io_res = match &req {
                UploadReq::Big(r) => {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            sock.disconnect().await;
                            return Err(anyhow!("Dibatalkan."));
                        }
                        res = tokio::time::timeout(chunk_timeout, sock.save_big_part(Arc::clone(r))) => res,
                    }
                }
                UploadReq::Small(r) => {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            sock.disconnect().await;
                            return Err(anyhow!("Dibatalkan."));
                        }
                        res = tokio::time::timeout(chunk_timeout, sock.save_small_part(Arc::clone(r))) => res,
                    }
                }
            };

            match io_res {
                Ok(Ok(ok)) => {
                    *worker_sock = Some(sock);
                    Ok(Ok(ok))
                }
                Ok(Err(InvocationError::Rpc(rpc_err))) => {
                    *worker_sock = Some(sock);
                    Ok(Err(InvocationError::Rpc(rpc_err)))
                }
                Ok(Err(other_err)) => {
                    sock.disconnect().await;
                    Ok(Err(other_err))
                }
                Err(elapsed) => {
                    sock.disconnect().await;
                    Err(elapsed)
                }
            }
        } else {
            match &req {
                UploadReq::Big(r) => tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    res = tokio::time::timeout(chunk_timeout, client.invoke(&r.query)) => res,
                },
                UploadReq::Small(r) => tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    res = tokio::time::timeout(chunk_timeout, client.invoke(&r.query)) => res,
                },
            }
        };

        match res {
            Ok(Ok(true)) => return Ok(()),
            Ok(Ok(false)) => {
                attempt += 1;
                if attempt >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow!(
                        "Telegram menolak chunk upload #{part_index}/{total_parts} ({chunk_len}B, big={is_big})"
                    ));
                }
                sleep_jittered_backoff(attempt, cancel).await?;
            }
            Ok(Err(InvocationError::Rpc(rpc_err))) => {
                if rpc_err.name == "FILE_PART_INVALID" || rpc_err.name == "FILE_PARTS_INVALID" {
                    return Err(anyhow!(
                        "Upload part #{part_index}/{total_parts} ({chunk_len}B, big={is_big}) ditolak: {rpc_err}"
                    ));
                }
                if matches!(
                    rpc_err.name.as_str(),
                    "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "SLOWMODE_WAIT"
                ) && flood_waits < 8
                {
                    flood_waits += 1;
                    let sleep_secs = (rpc_err.value.unwrap_or(5) as u64 + 1).min(300);
                    warn!(
                        wait_secs = sleep_secs,
                        part_index,
                        "FloodWait during chunk upload, sleeping and resuming"
                    );
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                        _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                    }
                    continue;
                }
                attempt += 1;
                if attempt >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow!(
                        "Gagal upload chunk #{part_index}/{total_parts}: {rpc_err}"
                    ));
                }
                sleep_jittered_backoff(attempt, cancel).await?;
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                if let Some(wait_secs) = extract_wait_seconds_fallback(&msg) {
                    if flood_waits < 8 {
                        flood_waits += 1;
                        let sleep_secs = (wait_secs + 1).min(300);
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                            _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                        }
                        continue;
                    }
                }
                attempt += 1;
                warn!(
                    attempt,
                    part_index,
                    total_parts,
                    error = %msg,
                    "Transient network error during chunk upload — reconnecting fresh socket"
                );
                if attempt >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow!(
                        "Gagal upload chunk #{part_index}/{total_parts}: {msg}"
                    ));
                }
                sleep_jittered_backoff(attempt, cancel).await?;
            }
            Err(_) => {
                attempt += 1;
                warn!(
                    attempt,
                    part_index,
                    total_parts,
                    "Chunk upload timed out — old socket closed, retrying on fresh TCP socket"
                );
                if attempt >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow!(
                        "Timeout upload chunk #{part_index}/{total_parts} setelah {MAX_CHUNK_ATTEMPTS} percobaan."
                    ));
                }
                sleep_jittered_backoff(attempt, cancel).await?;
            }
        }
    }
    Err(anyhow!("Gagal upload chunk #{part_index}/{total_parts}"))
}

/// Computes a strictly MTProto-compliant `upload.getFile` `limit` (power-of-two divisor of 1 MiB in
/// `4096..=524288` that never crosses a 1 MiB stripe boundary from `req_offset`), guaranteeing
/// compatibility with both `precise = true` and `precise = false` Telegram storage nodes.
fn next_valid_get_file_limit(req_offset: usize, needed: usize) -> i32 {
    const ONE_MIB: usize = 1024 * 1024;
    let max_in_stripe = (ONE_MIB - (req_offset % ONE_MIB)).min(CHUNK_SIZE);
    let target = needed.clamp(GET_FILE_ALIGN, max_in_stripe);
    let mut pow2 = GET_FILE_ALIGN;
    while pow2 < target && pow2 < CHUNK_SIZE {
        if pow2 * 2 > max_in_stripe {
            break;
        }
        pow2 *= 2;
    }
    pow2 as i32
}

async fn sleep_jittered_backoff(attempt: usize, cancel: &CancellationToken) -> Result<()> {
    let shift = (attempt.saturating_sub(1)).min(4) as u32;
    let base_ms = (500u64 * (1u64 << shift)).min(5000);
    let jitter_ms: u64 = rand::rng().random_range(0..250);
    tokio::select! {
        _ = cancel.cancelled() => Err(anyhow!("Dibatalkan.")),
        _ = tokio::time::sleep(Duration::from_millis(base_ms + jitter_ms)) => Ok(()),
    }
}

/// Parses wait/DC integers from either legacy `"FLOOD_WAIT_17"` or grammers 0.12 `"FLOOD_WAIT ... (value: 17)"`.
pub fn extract_rpc_number(msg: &str, name: &str) -> Option<u64> {
    let legacy_prefix = format!("{name}_");
    if let Some(idx) = msg.find(&legacy_prefix) {
        let rest = &msg[idx + legacy_prefix.len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(v) = digits.parse::<u64>() {
            return Some(v);
        }
    }
    if msg.contains(name) {
        if let Some(v_idx) = msg.find("(value: ") {
            let rest = &msg[v_idx + "(value: ".len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(v) = digits.parse::<u64>() {
                return Some(v);
            }
        }
    }
    None
}

fn extract_wait_seconds_fallback(msg: &str) -> Option<u64> {
    extract_rpc_number(msg, "FLOOD_WAIT")
        .or_else(|| extract_rpc_number(msg, "FLOOD_PREMIUM_WAIT"))
        .or_else(|| extract_rpc_number(msg, "SLOWMODE_WAIT"))
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.2} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_never_divides_by_zero() {
        let p = TransferProgress::compute(512, 1024, Duration::from_secs(0));
        assert!(p.speed_bytes_per_sec.is_finite());
        assert_eq!(p.percentage, 50.0);
    }

    #[test]
    fn throttler_rate_limits_and_emits_on_completion() {
        let mut t = ProgressThrottler::new(Duration::from_secs(6));
        assert!(t.should_emit(512, 10240).is_none());
        assert!(t.should_emit(10240, 10240).is_some());
    }

    #[test]
    fn parses_both_legacy_and_grammers_012_rpc_numbers() {
        assert_eq!(
            extract_rpc_number("RPC_ERROR: FILE_MIGRATE_5", "FILE_MIGRATE"),
            Some(5)
        );
        assert_eq!(
            extract_rpc_number(
                "request error: rpc error 303: FILE_MIGRATE caused by upload.getFile (value: 4)",
                "FILE_MIGRATE"
            ),
            Some(4)
        );
        assert_eq!(
            extract_rpc_number(
                "request error: rpc error 420: FLOOD_WAIT caused by upload.saveBigFilePart (value: 27)",
                "FLOOD_WAIT"
            ),
            Some(27)
        );
        assert_eq!(extract_rpc_number("OTHER_ERROR", "FLOOD_WAIT"), None);
    }

    #[test]
    fn cancel_task_marks_token_and_cleans_map() {
        let engine = CopyEngine::new(4, 2048, 30);
        assert!(engine.max_file_bytes() >= 4096 * 1024 * 1024);
        let tok = engine.register_task("task-42".to_string());
        let child = engine.register_task("task-42-2".to_string());
        let unrelated = engine.register_task("task-420".to_string());
        assert!(!tok.is_cancelled());
        assert!(!child.is_cancelled());
        assert!(engine.cancel_task("task-42"));
        assert!(tok.is_cancelled());
        assert!(child.is_cancelled());
        assert!(!unrelated.is_cancelled());
        assert!(!engine.cancel_task("task-42"));
    }

    #[test]
    fn get_file_limits_are_always_valid_mtproto_powers_of_two() {
        const ONE_MIB: usize = 1024 * 1024;
        for &(offset, needed) in &[
            (0usize, 524_288usize),
            (0, 300_000),
            (524_288, 524_288),
            (524_288, 17_123),
            (524_288 + 262_144, 300_000),
            (1024 * 1024 - 8192, 65_536),
        ] {
            let lim = next_valid_get_file_limit(offset, needed) as usize;
            assert!(lim >= GET_FILE_ALIGN && lim <= CHUNK_SIZE);
            assert_eq!(ONE_MIB % lim, 0, "1 MiB must be divisible by limit {lim}");
            assert!(
                (offset % ONE_MIB) + lim <= ONE_MIB,
                "offset {offset} + limit {lim} crossed 1 MiB stripe boundary"
            );
        }
    }
}

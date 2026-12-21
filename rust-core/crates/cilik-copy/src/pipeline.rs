use anyhow::{anyhow, Context, Result};
use dashmap::DashMap;
use grammers_client::Client;
use grammers_tl_types as tl;
use rand::Rng;
use std::collections::HashSet;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Standard Telegram MTProto file chunk size (512 KiB — maximum allowed by Telegram).
pub const CHUNK_SIZE: usize = 512 * 1024;
/// Telegram `upload.getFile` alignment unit when `precise = true`.
const GET_FILE_ALIGN: usize = 4096;
/// Files above 10 MiB MUST use `upload.saveBigFilePart` / `InputFileBig`.
pub const BIG_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
/// Bounded channel capacity: 24 chunks × 512 KiB = max 12 MiB RAM per active transfer!
pub const PIPELINE_CHANNEL_CAP: usize = 24;
/// Concurrent MTProto download workers per active transfer (4x–6x faster downloads).
pub const DOWNLOAD_CONCURRENCY: usize = 6;
/// Concurrent MTProto upload part workers per active transfer (3x–5x faster uploads).
pub const UPLOAD_CONCURRENCY: usize = 6;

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
        let secs = elapsed.as_secs_f64().max(0.001); // Zero-division-safe!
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
/// (4–6 seconds) — eliminates v1's FloodWait spam & download stalling while staying responsive.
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

/// Shared Cross-DC state so all parallel download workers share a single
/// `auth.exportAuthorization` + `auth.importAuthorization` handshake and
/// immediately follow `FILE_MIGRATE_X` redirects together.
struct DcAuthState {
    active_dc: AtomicI32,
    authorized_dcs: Mutex<HashSet<i32>>,
}

impl DcAuthState {
    fn new(initial_dc: i32) -> Self {
        Self {
            active_dc: AtomicI32::new(initial_dc),
            authorized_dcs: Mutex::new(HashSet::new()),
        }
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

/// Global concurrency-controlled, cancelable, anti-stuck media transfer engine.
#[derive(Clone)]
pub struct CopyEngine {
    semaphore: Arc<Semaphore>,
    active_tasks: Arc<DashMap<String, CancellationToken>>,
    chunk_timeout: Duration,
    max_file_bytes: u64,
}

impl CopyEngine {
    pub fn new(max_concurrent: usize, max_file_mb: u64, chunk_timeout_secs: u64) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
            active_tasks: Arc::new(DashMap::new()),
            chunk_timeout: Duration::from_secs(chunk_timeout_secs.max(5)),
            max_file_bytes: max_file_mb * 1024 * 1024,
        }
    }

    pub fn max_file_bytes(&self) -> u64 {
        self.max_file_bytes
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

    /// Lightweight single-shot thumbnail / small-file transfer (<= 512 KiB).
    /// Does NOT acquire the main `CopyEngine` semaphore (prevents deadlock when all
    /// transfer slots are saturated) and avoids spinning up a multi-worker pipeline for tiny thumbs.
    pub async fn fetch_and_upload_small_file(
        &self,
        client: &Client,
        location: tl::enums::InputFileLocation,
        source_dc_id: i32,
        file_name: String,
        cancel: Option<&CancellationToken>,
    ) -> Result<tl::enums::InputFile> {
        let dummy_cancel = CancellationToken::new();
        let tok = cancel.unwrap_or(&dummy_cancel);
        let dc_state = Arc::new(DcAuthState::new(source_dc_id));
        let timeout = self.chunk_timeout.min(Duration::from_secs(15));

        let mut buf: Vec<u8> = Vec::new();
        loop {
            if tok.is_cancelled() {
                return Err(anyhow!("Dibatalkan."));
            }
            let remaining = CHUNK_SIZE.saturating_sub(buf.len());
            if remaining == 0 {
                break;
            }
            let req_offset = buf.len() & !(GET_FILE_ALIGN - 1);
            let skip = buf.len() - req_offset;
            let raw_limit = (remaining + skip).min(CHUNK_SIZE);
            let req_limit = ((raw_limit + GET_FILE_ALIGN - 1) / GET_FILE_ALIGN * GET_FILE_ALIGN)
                .clamp(GET_FILE_ALIGN, CHUNK_SIZE) as i32;

            let bytes = fetch_chunk_with_retry(
                client,
                &location,
                &dc_state,
                req_offset as i64,
                req_limit,
                timeout,
                tok,
            )
            .await?;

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

        if buf.is_empty() {
            return Err(anyhow!("Thumbnail kosong."));
        }

        let file_id: i64 = rand::rng().random();
        upload_chunk_with_retry(client, file_id, 0, 1, false, buf, timeout, tok).await?;

        Ok(tl::enums::InputFile::File(tl::types::InputFile {
            id: file_id,
            parts: 1,
            name: file_name,
            md5_checksum: String::new(),
        }))
    }

    /// Pipelined Zero-Disk Parallel MTProto Stream Transfer:
    /// Simultaneously runs up to **6 concurrent download workers** (`upload.getFile` with
    /// shared Cross-DC `auth.exportAuthorization` + `auth.importAuthorization`, exact 512 KiB
    /// part assembly, `FILE_MIGRATE` broadcast, and stall timeout) AND up to **6 concurrent
    /// upload workers** (`upload.saveBigFilePart` / `upload.saveFilePart` with zero-clone retries)
    /// over a bounded 12 MiB channel.
    ///
    /// - 4x–6x faster than sequential download-then-upload (especially on cross-DC files!)
    /// - Constant bounded RAM (~15 MiB max per active transfer even for 2 GiB files)
    /// - Never masks upload errors behind `"Upload consumer terminated early"`!
    /// - Instant sibling cancellation on error or `.cancelcopy`
    pub async fn stream_reupload_file<F>(
        &self,
        client: &Client,
        task_id: &str,
        location: tl::enums::InputFileLocation,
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

        // Wait for a global transfer slot (respects cancellation while queued!)
        let _permit = tokio::select! {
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

        let (tx, mut rx) = mpsc::channel::<ChunkPayload>(PIPELINE_CHANNEL_CAP);
        let chunk_timeout = self.chunk_timeout;
        let transfer_cancel = cancel.child_token();
        let first_error: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));
        let dc_state = Arc::new(DcAuthState::new(source_dc_id));
        let downloaded_parts = Arc::new(AtomicI32::new(0));
        let uploaded_bytes = Arc::new(AtomicU64::new(0));
        let uploaded_parts = Arc::new(AtomicI32::new(0));

        // Task A: Parallel Chunk Downloader Pool (up to 6 concurrent `upload.getFile` workers!)
        let dl_client = client.clone();
        let dl_cancel = transfer_cancel.clone();
        let dl_first_err = Arc::clone(&first_error);
        let dl_dc_state = Arc::clone(&dc_state);
        let dl_parts_counter = Arc::clone(&downloaded_parts);
        let dl_location = location;
        let dl_task_id = task_id.to_string();
        let dl_handle = tokio::spawn(async move {
            if total_size > 0 {
                let next_part = Arc::new(AtomicI64::new(0));
                let mut workers = tokio::task::JoinSet::new();

                for _ in 0..dl_workers {
                    let c = dl_client.clone();
                    let loc = dl_location.clone();
                    let dcs = Arc::clone(&dl_dc_state);
                    let np = Arc::clone(&next_part);
                    let pc = Arc::clone(&dl_parts_counter);
                    let tx_w = tx.clone();
                    let tok = dl_cancel.clone();
                    let ferr = Arc::clone(&dl_first_err);
                    let tid = dl_task_id.clone();

                    workers.spawn(async move {
                        loop {
                            if tok.is_cancelled() {
                                return Ok::<(), anyhow::Error>(());
                            }
                            let part_idx = np.fetch_add(1, Ordering::Relaxed);
                            if part_idx >= known_total_parts as i64 {
                                return Ok(());
                            }

                            let base_offset = (part_idx as u64) * (CHUNK_SIZE as u64);
                            let expected_len = total_size
                                .saturating_sub(base_offset)
                                .min(CHUNK_SIZE as u64) as usize;
                            if expected_len == 0 {
                                return Ok(());
                            }

                            // Assemble the FULL exact part (handles short reads from `upload.getFile`!)
                            let mut buf = Vec::with_capacity(expected_len);
                            let mut eof = false;
                            while buf.len() < expected_len {
                                if tok.is_cancelled() {
                                    return Ok(());
                                }
                                let cur_abs = base_offset as usize + buf.len();
                                let req_offset = cur_abs & !(GET_FILE_ALIGN - 1);
                                let skip = cur_abs - req_offset;
                                let remaining = expected_len - buf.len();
                                let raw_limit = (remaining + skip).min(CHUNK_SIZE);
                                let req_limit = ((raw_limit + GET_FILE_ALIGN - 1)
                                    / GET_FILE_ALIGN
                                    * GET_FILE_ALIGN)
                                    .clamp(GET_FILE_ALIGN, CHUNK_SIZE)
                                    as i32;

                                match fetch_chunk_with_retry(
                                    &c,
                                    &loc,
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
                                        warn!(task_id = %tid, part_idx, error = %err, "Download worker failed");
                                        fail_transfer(&ferr, &tok, err).await;
                                        return Ok(());
                                    }
                                }
                            }

                            if buf.is_empty() {
                                if part_idx == 0 {
                                    let err = anyhow!("File kosong atau tidak dapat diakses dari server Telegram.");
                                    fail_transfer(&ferr, &tok, err).await;
                                } else if eof {
                                    debug!(task_id = %tid, part_idx, "Reached EOF early before expected part");
                                }
                                return Ok(());
                            }

                            let payload = ChunkPayload {
                                part_index: part_idx as i32,
                                bytes: buf,
                            };

                            tokio::select! {
                                _ = tok.cancelled() => return Ok(()),
                                res = tx_w.send(payload) => {
                                    if res.is_err() {
                                        // Uploader exited first — its real error is already stored in `first_error`!
                                        return Ok(());
                                    }
                                    pc.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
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
                // Unknown size fallback (`total_size == 0`): single sequential download until EOF
                let mut offset: i64 = 0;
                let mut part_index: i32 = 0;
                loop {
                    if dl_cancel.is_cancelled() {
                        break;
                    }
                    let bytes = match fetch_chunk_with_retry(
                        &dl_client,
                        &dl_location,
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
                drop(tx);
            }
        });

        // Task B: Parallel Chunk Uploader Pool (up to 6 concurrent `SaveBigFilePart` / `SaveFilePart` workers!)
        let ul_client = client.clone();
        let ul_cancel = transfer_cancel.clone();
        let ul_first_err = Arc::clone(&first_error);
        let ul_bytes_counter = Arc::clone(&uploaded_bytes);
        let ul_parts_counter = Arc::clone(&uploaded_parts);
        let ul_task_id = task_id.to_string();
        let on_progress = Arc::new(on_progress);
        let ul_handle = tokio::spawn(async move {
            let mut throttler = ProgressThrottler::new(Duration::from_secs(4));
            let mut in_flight: tokio::task::JoinSet<Result<u64>> = tokio::task::JoinSet::new();
            let mut rx_closed = false;

            loop {
                if ul_cancel.is_cancelled() {
                    in_flight.abort_all();
                    break;
                }

                if rx_closed && in_flight.is_empty() {
                    break;
                }

                if !rx_closed && in_flight.len() < ul_workers {
                    tokio::select! {
                        _ = ul_cancel.cancelled() => {
                            in_flight.abort_all();
                            break;
                        }
                        maybe_chunk = rx.recv() => {
                            match maybe_chunk {
                                Some(chunk) => {
                                    if chunk.bytes.is_empty() {
                                        continue;
                                    }
                                    if total_size > 0 && chunk.part_index >= known_total_parts {
                                        warn!(
                                            task_id = %ul_task_id,
                                            part_index = chunk.part_index,
                                            known_total_parts,
                                            "Skipping out-of-range chunk part"
                                        );
                                        continue;
                                    }
                                    let chunk_len = chunk.bytes.len() as u64;
                                    let c = ul_client.clone();
                                    let tok = ul_cancel.clone();
                                    let p_idx = chunk.part_index;
                                    let tid = ul_task_id.clone();
                                    in_flight.spawn(async move {
                                        upload_chunk_with_retry(
                                            &c,
                                            file_id,
                                            p_idx,
                                            known_total_parts,
                                            is_big,
                                            chunk.bytes,
                                            chunk_timeout,
                                            &tok,
                                        )
                                        .await
                                        .map_err(|e| {
                                            warn!(
                                                task_id = %tid,
                                                part_index = p_idx,
                                                total_parts = known_total_parts,
                                                is_big,
                                                chunk_len,
                                                error = %e,
                                                "Upload worker failed"
                                            );
                                            e
                                        })?;
                                        Ok(chunk_len)
                                    });
                                }
                                None => {
                                    rx_closed = true;
                                }
                            }
                        }
                        Some(joined) = in_flight.join_next(), if !in_flight.is_empty() => {
                            match joined {
                                Ok(Ok(done_len)) => {
                                    let total_up = ul_bytes_counter.fetch_add(done_len, Ordering::Relaxed) + done_len;
                                    ul_parts_counter.fetch_add(1, Ordering::Relaxed);
                                    if let Some(prog) = throttler.should_emit(total_up, total_size) {
                                        on_progress(prog);
                                    }
                                }
                                Ok(Err(err)) => {
                                    in_flight.abort_all();
                                    fail_transfer(&ul_first_err, &ul_cancel, err).await;
                                    break;
                                }
                                Err(je) if !je.is_cancelled() => {
                                    in_flight.abort_all();
                                    fail_transfer(
                                        &ul_first_err,
                                        &ul_cancel,
                                        anyhow!("Uploader worker panicked: {je}"),
                                    )
                                    .await;
                                    break;
                                }
                                Err(_) => {}
                            }
                        }
                    }
                } else {
                    tokio::select! {
                        _ = ul_cancel.cancelled() => {
                            in_flight.abort_all();
                            break;
                        }
                        Some(joined) = in_flight.join_next() => {
                            match joined {
                                Ok(Ok(done_len)) => {
                                    let total_up = ul_bytes_counter.fetch_add(done_len, Ordering::Relaxed) + done_len;
                                    ul_parts_counter.fetch_add(1, Ordering::Relaxed);
                                    if let Some(prog) = throttler.should_emit(total_up, total_size) {
                                        on_progress(prog);
                                    }
                                }
                                Ok(Err(err)) => {
                                    in_flight.abort_all();
                                    fail_transfer(&ul_first_err, &ul_cancel, err).await;
                                    break;
                                }
                                Err(je) if !je.is_cancelled() => {
                                    in_flight.abort_all();
                                    fail_transfer(
                                        &ul_first_err,
                                        &ul_cancel,
                                        anyhow!("Uploader worker panicked: {je}"),
                                    )
                                    .await;
                                    break;
                                }
                                Err(_) => {}
                            }
                        }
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
            "Parallel pipelined stream transfer completed"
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

/// Transfer authorization from the client's home DC to `target_dc` using
/// `auth.exportAuthorization` + `auth.importAuthorization`, serialized by `dc_state.authorized_dcs`
/// so parallel download workers NEVER trigger duplicate auth transfers.
/// Returns `Ok(true)` if imported onto `target_dc`, or `Ok(false)` if `target_dc` is already
/// the client's home DC (Telegram responds with `DC_ID_INVALID` on self-export).
async fn ensure_dc_authorized_shared(
    client: &Client,
    dc_state: &DcAuthState,
    target_dc: i32,
) -> Result<bool> {
    let mut auth_set = dc_state.authorized_dcs.lock().await;
    if auth_set.contains(&target_dc) {
        return Ok(true);
    }

    let exported = match client
        .invoke(&tl::functions::auth::ExportAuthorization { dc_id: target_dc })
        .await
    {
        Ok(tl::enums::auth::ExportedAuthorization::Authorization(auth)) => auth,
        Err(err) => {
            let msg = err.to_string();
            if msg.contains("DC_ID_INVALID") || msg.contains("USER_MIGRATE") {
                return Ok(false);
            }
            return Err(anyhow!(
                "auth.exportAuthorization(dc={target_dc}) gagal: {msg}"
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
    debug!(target_dc, "Cross-DC authorization exported & imported successfully");
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_chunk_with_retry(
    client: &Client,
    location: &tl::enums::InputFileLocation,
    dc_state: &DcAuthState,
    offset: i64,
    limit: i32,
    chunk_timeout: Duration,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let max_attempts = 5;
    let mut attempt = 0usize;
    let mut dc_auth_attempts = 0usize;
    let req = tl::functions::upload::GetFile {
        precise: true,
        cdn_supported: false,
        location: location.clone(),
        offset,
        limit,
    };

    while attempt < max_attempts {
        if cancel.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }

        let current_dc = dc_state.active_dc.load(Ordering::Relaxed);
        let call_fut = async {
            if current_dc > 0 {
                client.invoke_in_dc(current_dc, &req).await
            } else {
                client.invoke(&req).await
            }
        };

        match tokio::time::timeout(chunk_timeout, call_fut).await {
            Ok(Ok(tl::enums::upload::File::File(f))) => return Ok(f.bytes),
            Ok(Ok(tl::enums::upload::File::CdnRedirect(_))) => {
                return Err(anyhow!("CDN redirect file tidak didukung pada mode direct stream."));
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                if msg.contains("FILE_REFERENCE_EXPIRED") {
                    return Err(anyhow!("FILE_REFERENCE_EXPIRED: referensi media kedaluwarsa."));
                }
                if let Some(new_dc) = parse_suffix_number(&msg, "FILE_MIGRATE_") {
                    let target_dc = new_dc as i32;
                    debug!(old_dc = current_dc, target_dc, "Switching all download workers to new DC");
                    dc_state.active_dc.store(target_dc, Ordering::Relaxed);
                    if dc_auth_attempts < 4 {
                        dc_auth_attempts += 1;
                        match ensure_dc_authorized_shared(client, dc_state, target_dc).await {
                            Ok(true) => {}
                            Ok(false) => {
                                dc_state.active_dc.store(0, Ordering::Relaxed);
                            }
                            Err(ae) => {
                                warn!(target_dc, error = %ae, "Cross-DC export/import warning on FILE_MIGRATE");
                            }
                        }
                    }
                    continue;
                }
                if msg.contains("AUTH_KEY_UNREGISTERED") && current_dc > 0 && dc_auth_attempts < 4 {
                    dc_auth_attempts += 1;
                    debug!(target_dc = current_dc, "Foreign DC returned AUTH_KEY_UNREGISTERED — exporting & importing auth once");
                    match ensure_dc_authorized_shared(client, dc_state, current_dc).await {
                        Ok(true) => continue,
                        Ok(false) => {
                            dc_state.active_dc.store(0, Ordering::Relaxed);
                            continue;
                        }
                        Err(ae) => {
                            warn!(target_dc = current_dc, error = %ae, "Cross-DC auth transfer failed, falling back to home DC");
                            dc_state.active_dc.store(0, Ordering::Relaxed);
                            continue;
                        }
                    }
                }
                if let Some(wait_secs) = parse_suffix_number(&msg, "FLOOD_WAIT_") {
                    let sleep_secs = wait_secs.min(120);
                    warn!(wait_secs = sleep_secs, "FloodWait during chunk download, sleeping");
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                        _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                    }
                    continue;
                }
                attempt += 1;
                if attempt >= max_attempts {
                    return Err(anyhow!("Gagal download chunk @offset {offset}: {msg}"));
                }
                let backoff_ms = (400u64 * (1u64 << (attempt - 1))).min(4000);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                }
            }
            Err(_) => {
                attempt += 1;
                warn!(attempt, offset, "Chunk download timed out (stall detected), retrying");
                if attempt >= max_attempts {
                    return Err(anyhow!(
                        "Timeout download chunk di offset {offset} setelah {max_attempts} percobaan."
                    ));
                }
            }
        }
    }
    Err(anyhow!("Gagal download chunk @offset {offset}."))
}

#[allow(clippy::too_many_arguments)]
async fn upload_chunk_with_retry(
    client: &Client,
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
    let max_attempts = 5;
    let chunk_len = bytes.len();

    // Move `bytes` into the request struct ONCE outside the retry loop (zero 512 KiB clones!).
    enum UploadReq {
        Big(tl::functions::upload::SaveBigFilePart),
        Small(tl::functions::upload::SaveFilePart),
    }

    let req = if is_big {
        UploadReq::Big(tl::functions::upload::SaveBigFilePart {
            file_id,
            file_part: part_index,
            file_total_parts: total_parts,
            bytes,
        })
    } else {
        UploadReq::Small(tl::functions::upload::SaveFilePart {
            file_id,
            file_part: part_index,
            bytes,
        })
    };

    let mut attempt = 0usize;
    while attempt < max_attempts {
        if cancel.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }

        let res = match &req {
            UploadReq::Big(r) => tokio::time::timeout(chunk_timeout, client.invoke(r)).await,
            UploadReq::Small(r) => tokio::time::timeout(chunk_timeout, client.invoke(r)).await,
        };

        match res {
            Ok(Ok(true)) => return Ok(()),
            Ok(Ok(false)) => {
                attempt += 1;
                if attempt >= max_attempts {
                    return Err(anyhow!(
                        "Telegram menolak chunk upload #{part_index}/{total_parts} ({chunk_len}B, big={is_big})"
                    ));
                }
                let backoff_ms = (400u64 * (1u64 << (attempt - 1))).min(4000);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                }
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                if msg.contains("FILE_PART_INVALID") || msg.contains("FILE_PARTS_INVALID") {
                    return Err(anyhow!(
                        "Upload part #{part_index}/{total_parts} ({chunk_len}B, big={is_big}) ditolak: {msg}"
                    ));
                }
                if let Some(wait_secs) = parse_suffix_number(&msg, "FLOOD_WAIT_") {
                    let sleep_secs = wait_secs.min(120);
                    warn!(wait_secs = sleep_secs, part_index, "FloodWait during chunk upload, sleeping");
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                        _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                    }
                    continue;
                }
                attempt += 1;
                if attempt >= max_attempts {
                    return Err(anyhow!(
                        "Gagal upload chunk #{part_index}/{total_parts}: {msg}"
                    ));
                }
                let backoff_ms = (400u64 * (1u64 << (attempt - 1))).min(4000);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                }
            }
            Err(_) => {
                attempt += 1;
                warn!(attempt, part_index, total_parts, "Chunk upload timed out, retrying");
                if attempt >= max_attempts {
                    return Err(anyhow!(
                        "Timeout upload chunk #{part_index}/{total_parts} setelah {max_attempts} percobaan."
                    ));
                }
            }
        }
    }
    Err(anyhow!("Gagal upload chunk #{part_index}/{total_parts}"))
}

fn parse_suffix_number(msg: &str, prefix: &str) -> Option<u64> {
    let idx = msg.find(prefix)?;
    let rest = &msg[idx + prefix.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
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
    fn parses_telegram_rpc_numbers() {
        assert_eq!(parse_suffix_number("RPC_ERROR: FILE_MIGRATE_5", "FILE_MIGRATE_"), Some(5));
        assert_eq!(parse_suffix_number("FLOOD_WAIT_17 (420)", "FLOOD_WAIT_"), Some(17));
        assert_eq!(parse_suffix_number("OTHER_ERROR", "FLOOD_WAIT_"), None);
    }

    #[test]
    fn cancel_task_marks_token_and_cleans_map() {
        let engine = CopyEngine::new(4, 2048, 30);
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
}

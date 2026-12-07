use anyhow::{anyhow, Context, Result};
use dashmap::DashMap;
use grammers_client::Client;
use grammers_tl_types as tl;
use rand::Rng;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Standard Telegram MTProto file chunk size (512 KiB — maximum allowed by Telegram).
pub const CHUNK_SIZE: usize = 512 * 1024;
/// Files above 10 MiB MUST use `upload.saveBigFilePart` / `InputFileBig`.
pub const BIG_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
/// Bounded channel capacity: 16 chunks × 512 KiB = max 8 MiB RAM per active transfer!
pub const PIPELINE_CHANNEL_CAP: usize = 16;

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
        format!(
            "<b>{label}</b>\n\n\
             <b>Task:</b> <code>{task_id}</code>\n\
             <b>Progress:</b> <code>{:.1}%</code>\n\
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
/// (6 seconds by default) — completely eliminates v1's FloodWait spam & download stalling!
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
            None => now.duration_since(self.started_at) >= Duration::from_secs(2),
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
        if let Some((_, token)) = self.active_tasks.remove(task_id) {
            token.cancel();
            true
        } else {
            false
        }
    }

    pub fn active_count(&self) -> usize {
        self.active_tasks.len()
    }

    /// Pipelined Zero-Disk MTProto Stream Transfer:
    /// Simultaneously fetches 512 KiB chunks via `upload.getFile` and uploads them via
    /// `upload.saveBigFilePart` / `upload.saveFilePart` through a bounded 8 MiB channel.
    ///
    /// - ~2x faster than sequential download-then-upload
    /// - Constant RAM (~8 MiB max even for 2 GiB files)
    /// - Per-chunk stall timeout + 3x retry + automatic `FILE_MIGRATE` & `FLOOD_WAIT`
    /// - Instant `.cancelcopy` cancellation via `CancellationToken`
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
        let total_parts = total_size.div_ceil(CHUNK_SIZE as u64).max(1) as i32;
        let file_id: i64 = rand::rng().random();

        let (tx, mut rx) = mpsc::channel::<ChunkPayload>(PIPELINE_CHANNEL_CAP);
        let chunk_timeout = self.chunk_timeout;

        // Task A: Chunk Downloader (with FILE_MIGRATE + FLOOD_WAIT + 30s stall timeout)
        let dl_client = client.clone();
        let dl_cancel = cancel.clone();
        let dl_handle = tokio::spawn(async move {
            let mut active_dc = source_dc_id;
            let mut offset: i64 = 0;
            let mut part_index: i32 = 0;

            loop {
                if dl_cancel.is_cancelled() {
                    return Err(anyhow!("Download dibatalkan oleh pengguna."));
                }

                let bytes = fetch_chunk_with_retry(
                    &dl_client,
                    &location,
                    &mut active_dc,
                    offset,
                    CHUNK_SIZE as i32,
                    chunk_timeout,
                    &dl_cancel,
                )
                .await?;

                if bytes.is_empty() {
                    break;
                }

                let chunk_len = bytes.len();
                offset += chunk_len as i64;

                tokio::select! {
                    _ = dl_cancel.cancelled() => return Err(anyhow!("Download dibatalkan.")),
                    res = tx.send(ChunkPayload { part_index, bytes }) => {
                        res.map_err(|_| anyhow!("Upload consumer terminated early"))?;
                    }
                }

                part_index += 1;
                if chunk_len < CHUNK_SIZE || (total_size > 0 && offset as u64 >= total_size) {
                    break;
                }
            }

            Ok::<i32, anyhow::Error>(part_index)
        });

        // Task B: Chunk Uploader (runs in parallel with Downloader!)
        let ul_client = client.clone();
        let ul_cancel = cancel.clone();
        let on_progress = Arc::new(on_progress);
        let ul_handle = tokio::spawn(async move {
            let mut uploaded_bytes: u64 = 0;
            let mut uploaded_parts: i32 = 0;
            let mut throttler = ProgressThrottler::new(Duration::from_secs(6));

            while let Some(chunk) = tokio::select! {
                _ = ul_cancel.cancelled() => None,
                item = rx.recv() => item,
            } {
                if ul_cancel.is_cancelled() {
                    return Err(anyhow!("Upload dibatalkan oleh pengguna."));
                }

                let chunk_len = chunk.bytes.len() as u64;
                upload_chunk_with_retry(
                    &ul_client,
                    file_id,
                    chunk.part_index,
                    total_parts,
                    is_big,
                    chunk.bytes,
                    chunk_timeout,
                    &ul_cancel,
                )
                .await?;

                uploaded_bytes += chunk_len;
                uploaded_parts += 1;

                if let Some(prog) = throttler.should_emit(uploaded_bytes, total_size) {
                    on_progress(prog);
                }
            }

            if ul_cancel.is_cancelled() {
                return Err(anyhow!("Upload dibatalkan oleh pengguna."));
            }

            Ok::<i32, anyhow::Error>(uploaded_parts)
        });

        let (dl_res, ul_res) = tokio::join!(dl_handle, ul_handle);
        let dl_parts = dl_res.context("Downloader task panicked")??;
        let ul_parts = ul_res.context("Uploader task panicked")??;

        let final_parts = ul_parts.max(dl_parts).max(1);
        debug!(task_id, final_parts, is_big, "Pipelined stream transfer completed");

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

async fn fetch_chunk_with_retry(
    client: &Client,
    location: &tl::enums::InputFileLocation,
    active_dc: &mut i32,
    offset: i64,
    limit: i32,
    chunk_timeout: Duration,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let max_attempts = 4;
    for attempt in 1..=max_attempts {
        if cancel.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }

        let req = tl::functions::upload::GetFile {
            precise: true,
            cdn_supported: false,
            location: location.clone(),
            offset,
            limit,
        };

        let call_fut = async {
            if *active_dc > 0 {
                client.invoke_in_dc(*active_dc, &req).await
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
                if let Some(new_dc) = parse_suffix_number(&msg, "FILE_MIGRATE_") {
                    debug!(old_dc = *active_dc, new_dc, "Switching media download DC");
                    *active_dc = new_dc as i32;
                    continue;
                }
                if let Some(wait_secs) = parse_suffix_number(&msg, "FLOOD_WAIT_") {
                    let sleep_secs = wait_secs.min(60);
                    warn!(wait_secs = sleep_secs, "FloodWait during chunk download, sleeping");
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                        _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                    }
                    continue;
                }
                if attempt == max_attempts {
                    return Err(anyhow!("Gagal download chunk @offset {offset}: {msg}"));
                }
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
            }
            Err(_) => {
                warn!(attempt, offset, "Chunk download timed out (stall detected), retrying");
                if attempt == max_attempts {
                    return Err(anyhow!(
                        "Timeout download chunk di offset {offset} setelah {max_attempts} percobaan."
                    ));
                }
            }
        }
    }
    Err(anyhow!("Gagal download chunk."))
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
    let max_attempts = 4;
    for attempt in 1..=max_attempts {
        if cancel.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }

        let res = if is_big {
            let req = tl::functions::upload::SaveBigFilePart {
                file_id,
                file_part: part_index,
                file_total_parts: total_parts,
                bytes: bytes.clone(),
            };
            tokio::time::timeout(chunk_timeout, client.invoke(&req)).await
        } else {
            let req = tl::functions::upload::SaveFilePart {
                file_id,
                file_part: part_index,
                bytes: bytes.clone(),
            };
            tokio::time::timeout(chunk_timeout, client.invoke(&req)).await
        };

        match res {
            Ok(Ok(true)) => return Ok(()),
            Ok(Ok(false)) => {
                if attempt == max_attempts {
                    return Err(anyhow!("Telegram menolak chunk upload #{part_index}"));
                }
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                if let Some(wait_secs) = parse_suffix_number(&msg, "FLOOD_WAIT_") {
                    let sleep_secs = wait_secs.min(60);
                    warn!(wait_secs = sleep_secs, "FloodWait during chunk upload, sleeping");
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                        _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                    }
                    continue;
                }
                if attempt == max_attempts {
                    return Err(anyhow!("Gagal upload chunk #{part_index}: {msg}"));
                }
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
            }
            Err(_) => {
                warn!(attempt, part_index, "Chunk upload timed out, retrying");
                if attempt == max_attempts {
                    return Err(anyhow!(
                        "Timeout upload chunk #{part_index} setelah {max_attempts} percobaan."
                    ));
                }
            }
        }
    }
    Err(anyhow!("Gagal upload chunk #{part_index}"))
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
        // Immediate intermediate chunk is throttled
        assert!(t.should_emit(512, 10240).is_none());
        // Completion always emits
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
        assert!(!tok.is_cancelled());
        assert!(engine.cancel_task("task-42"));
        assert!(tok.is_cancelled());
        assert!(!engine.cancel_task("task-42"));
    }
}

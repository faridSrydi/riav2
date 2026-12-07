pub mod help_menu;
pub mod inline;
pub mod manual_login;
pub mod notes_ui;
pub mod pdf_tools;
pub mod polling;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Timelike, Utc};
use chrono_tz::Asia::Jakarta;
use cilik_auth::AuthManager;
use cilik_config::AppConfig;
use cilik_db::AppDatabase;
use cilik_plugins::manager::is_subscription_expired;
use cilik_plugins::ClientManager;
use dashmap::DashMap;
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// Real-time progress snapshot for Web Dashboard broadcast jobs (polled by the live spinner modal).
#[derive(Debug, Clone, Serialize)]
pub struct BroadcastProgress {
    pub job_id: String,
    pub mode: String,
    pub target_label: String,
    pub status: String, // "running" | "done" | "failed"
    pub total: usize,
    pub processed: usize,
    pub success: usize,
    pub failed: usize,
    pub percent: u8,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SuitState {
    pub p1_move: Option<String>,
    pub p2_move: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UnoLobby {
    pub players: Vec<(i64, String)>,
    pub started: bool,
    pub turn_idx: usize,
    pub top_card: String,
}

/// Lightweight Telegram Bot API Manager for control-plane messaging:
/// - Sends expiry reminders (H-3 to H-1 at 04:30 WIB)
/// - Cleans up expired userbots every 15 minutes with instant hot-remove (zero worker restart!)
/// - Notifies users when sessions are revoked
/// - Sends admin broadcast & suggestion replies from the Web Dashboard
/// - Enforces strict RBAC for `/set`, `/small`, `/smallpro`, `/upgradepro`, `/onsmall`, `/ceksmall`
/// - Handles `/control` hot-restart, `/setup`, `/delubot`, secret whisper popups, Suit & UNO games
#[derive(Clone)]
pub struct BotManager {
    config: Arc<AppConfig>,
    db: AppDatabase,
    clients: ClientManager,
    auth_mgr: Arc<AuthManager>,
    http: reqwest::Client,
    /// Short 60s dedup window so repeat revokes later ALWAYS still notify the user!
    notified_revoked: Arc<Mutex<HashMap<i64, Instant>>>,
    pub(crate) suit_games: Arc<DashMap<String, (SuitState, Instant)>>,
    pub(crate) uno_lobbies: Arc<DashMap<i64, (UnoLobby, Instant)>>,
    pub(crate) pdf_collectors: Arc<DashMap<i64, (Vec<Vec<u8>>, usize, Instant)>>,
    pub(crate) calc_buffers: Arc<DashMap<String, (String, Instant)>>,
    pub(crate) font_texts: Arc<DashMap<i64, (String, Instant)>>,
    pub(crate) note_editor_states: Arc<DashMap<i64, (notes_ui::NoteEditorState, Instant)>>,
    pub(crate) manual_login_states: Arc<DashMap<i64, (manual_login::ManualLoginState, Instant)>>,
    /// Maps `(owner_uid, bare_chat_id) -> (orig_command_msg_id, ts)` so `Close` deletes original `.help`/`.alive` even after page switches!
    pub(crate) last_inline_orig_msg: Arc<DashMap<(i64, i64), (i32, Instant)>>,
    pub(crate) broadcast_jobs: Arc<DashMap<String, BroadcastProgress>>,
}

impl BotManager {
    pub fn new(
        config: Arc<AppConfig>,
        db: AppDatabase,
        clients: ClientManager,
        auth_mgr: Arc<AuthManager>,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .context("Failed to create BotManager HTTP client")?;
        Ok(Self {
            config,
            db,
            clients,
            auth_mgr,
            http,
            notified_revoked: Arc::new(Mutex::new(HashMap::new())),
            suit_games: Arc::new(DashMap::new()),
            uno_lobbies: Arc::new(DashMap::new()),
            pdf_collectors: Arc::new(DashMap::new()),
            calc_buffers: Arc::new(DashMap::new()),
            font_texts: Arc::new(DashMap::new()),
            note_editor_states: Arc::new(DashMap::new()),
            manual_login_states: Arc::new(DashMap::new()),
            last_inline_orig_msg: Arc::new(DashMap::new()),
            broadcast_jobs: Arc::new(DashMap::new()),
        })
    }

    fn api_url(&self, method: &str) -> String {
        format!("https://api.telegram.org/bot{}/{method}", self.config.bot_token)
    }

    /// Send an HTML message via Telegram Bot API with HTTP 429 retry_after handling and accurate error status.
    pub async fn send_html(&self, chat_id: i64, html: &str) -> Result<()> {
        let payload = json!({
            "chat_id": chat_id,
            "text": html,
            "parse_mode": "HTML",
            "disable_web_page_preview": true
        });
        for attempt in 0..2 {
            let resp = self
                .http
                .post(self.api_url("sendMessage"))
                .json(&payload)
                .send()
                .await?;

            if resp.status().is_success() {
                return Ok(());
            }
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if status.as_u16() == 429 && attempt == 0 {
                let retry_secs = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.pointer("/parameters/retry_after").and_then(|r| r.as_u64()))
                    .unwrap_or(5)
                    .min(30);
                tokio::time::sleep(Duration::from_secs(retry_secs)).await;
                continue;
            }
            warn!(chat_id, %status, body = %body, "Bot API sendMessage returned error");
            anyhow::bail!("Bot API sendMessage failed ({status}): {body}");
        }
        anyhow::bail!("Bot API sendMessage exhausted retries")
    }

    /// Broadcast an announcement to all registered userbot owners, returning `(success, failed)`.
    pub async fn broadcast_to_users_detailed(&self, raw_text: &str) -> (usize, usize) {
        let html = cilik_plugins::plugins::markdown_to_telegram_html(raw_text);
        let bots = match self.db.get_userbots().await {
            Ok(b) => b,
            Err(e) => {
                error!("Failed fetching userbots for bot broadcast: {e}");
                return (0, 0);
            }
        };
        let mut success = 0usize;
        let mut failed = 0usize;
        for bot in bots {
            if self.send_html(bot.user_id, &html).await.is_ok() {
                success += 1;
            } else {
                failed += 1;
            }
            tokio::time::sleep(Duration::from_millis(45)).await;
        }
        (success, failed)
    }

    pub async fn broadcast_to_users(&self, html: &str) -> usize {
        self.broadcast_to_users_detailed(html).await.0
    }

    pub fn get_broadcast_job(&self, job_id: &str) -> Option<BroadcastProgress> {
        self.broadcast_jobs.get(job_id).map(|v| v.clone())
    }

    /// Start a tracked background broadcast job and immediately return its initial progress snapshot.
    /// Supported modes:
    /// - `"users"` / `"bot"`          -> All registered userbot owners (`client.ubotdb`)
    /// - `"all_bot_users"`            -> All users who started the bot (`bot.broadcast` ∪ `client.ubotdb`)
    /// - `"groups"` / `"worker"`      -> All groups via online userbot Gcast workers
    pub async fn start_broadcast_job(&self, mode: &str, raw_text: String) -> BroadcastProgress {
        let job_id = format!(
            "BC-{}-{:04x}",
            Utc::now().timestamp_millis(),
            rand::random::<u16>()
        );
        let now_wib = Utc::now()
            .with_timezone(&Jakarta)
            .format("%d-%m-%Y %H:%M:%S WIB")
            .to_string();

        if self.broadcast_jobs.len() > 20 {
            let old_keys: Vec<String> = self
                .broadcast_jobs
                .iter()
                .filter(|e| e.status != "running")
                .map(|e| e.key().clone())
                .take(10)
                .collect();
            for k in old_keys {
                self.broadcast_jobs.remove(&k);
            }
        }

        let norm_mode = match mode {
            "bot" | "users" => "users",
            "all_bot_users" | "all" => "all_bot_users",
            "worker" | "groups" => "groups",
            _ => "users",
        };
        let target_label = match norm_mode {
            "users" => "Seluruh Userbot Aktif (via Bot PM)".to_string(),
            "all_bot_users" => "Seluruh Pengguna Bot (/start + Userbot)".to_string(),
            _ => "Seluruh Grup (via Gcast Worker)".to_string(),
        };

        let formatted_html = cilik_plugins::plugins::markdown_to_telegram_html(&raw_text);

        if norm_mode == "groups" {
            let online_count = self.clients.list_runtime_info().len();
            let initial = BroadcastProgress {
                job_id: job_id.clone(),
                mode: norm_mode.to_string(),
                target_label,
                status: if online_count == 0 {
                    "done".to_string()
                } else {
                    "running".to_string()
                },
                total: online_count,
                processed: 0,
                success: 0,
                failed: 0,
                percent: if online_count == 0 { 100 } else { 0 },
                started_at: now_wib.clone(),
                finished_at: if online_count == 0 {
                    Some(now_wib)
                } else {
                    None
                },
                error: if online_count == 0 {
                    Some("Tidak ada client userbot yang sedang online.".to_string())
                } else {
                    None
                },
            };
            self.broadcast_jobs.insert(job_id.clone(), initial.clone());

            if online_count > 0 {
                let jobs_map = Arc::clone(&self.broadcast_jobs);
                let jid = job_id.clone();
                let clients = self.clients.clone();
                tokio::spawn(async move {
                    let cb_jobs = Arc::clone(&jobs_map);
                    let cb_jid = jid.clone();
                    let dispatched = clients
                        .broadcast_all_clients_tracked(
                            raw_text,
                            Arc::new(move |done_groups, failed_groups| {
                                if let Some(mut entry) = cb_jobs.get_mut(&cb_jid) {
                                    entry.processed += 1;
                                    entry.success += done_groups;
                                    entry.failed += failed_groups;
                                    if entry.total > 0 {
                                        entry.percent = ((entry.processed * 100) / entry.total)
                                            .min(100) as u8;
                                    }
                                    if entry.processed >= entry.total {
                                        entry.status = "done".to_string();
                                        entry.percent = 100;
                                        entry.finished_at = Some(
                                            Utc::now()
                                                .with_timezone(&Jakarta)
                                                .format("%d-%m-%Y %H:%M:%S WIB")
                                                .to_string(),
                                        );
                                    }
                                }
                            }),
                        )
                        .await;
                    if dispatched == 0 {
                        if let Some(mut entry) = jobs_map.get_mut(&jid) {
                            entry.status = "done".to_string();
                            entry.percent = 100;
                            entry.finished_at = Some(
                                Utc::now()
                                    .with_timezone(&Jakarta)
                                    .format("%d-%m-%Y %H:%M:%S WIB")
                                    .to_string(),
                            );
                        }
                    }
                });
            }
            return initial;
        }

        let mut target_set: HashSet<i64> = HashSet::new();
        if let Ok(bots) = self.db.get_userbots().await {
            for b in bots {
                if b.user_id > 0 {
                    target_set.insert(b.user_id);
                }
            }
        }
        if norm_mode == "all_bot_users" {
            if let Ok(served) = self.db.get_served_users().await {
                for uid in served {
                    if uid > 0 {
                        target_set.insert(uid);
                    }
                }
            }
        }
        let targets: Vec<i64> = target_set.into_iter().collect();
        let total = targets.len();

        let initial = BroadcastProgress {
            job_id: job_id.clone(),
            mode: norm_mode.to_string(),
            target_label,
            status: if total == 0 {
                "done".to_string()
            } else {
                "running".to_string()
            },
            total,
            processed: 0,
            success: 0,
            failed: 0,
            percent: if total == 0 { 100 } else { 0 },
            started_at: now_wib.clone(),
            finished_at: if total == 0 { Some(now_wib) } else { None },
            error: if total == 0 {
                Some("Tidak ada target user ditemukan di database.".to_string())
            } else {
                None
            },
        };
        self.broadcast_jobs.insert(job_id.clone(), initial.clone());

        if total > 0 {
            let bot_c = self.clone();
            let jid = job_id.clone();
            tokio::spawn(async move {
                for uid in targets {
                    let ok = bot_c.send_html(uid, &formatted_html).await.is_ok();
                    if let Some(mut entry) = bot_c.broadcast_jobs.get_mut(&jid) {
                        entry.processed += 1;
                        if ok {
                            entry.success += 1;
                        } else {
                            entry.failed += 1;
                        }
                        if entry.total > 0 {
                            entry.percent =
                                ((entry.processed * 100) / entry.total).min(100) as u8;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(45)).await;
                }
                if let Some(mut entry) = bot_c.broadcast_jobs.get_mut(&jid) {
                    entry.status = "done".to_string();
                    entry.percent = 100;
                    entry.finished_at = Some(
                        Utc::now()
                            .with_timezone(&Jakarta)
                            .format("%d-%m-%Y %H:%M:%S WIB")
                            .to_string(),
                    );
                }
            });
        }

        initial
    }

    /// Strictly authorized `/set <user_id> <days|now>` handler.
    /// Rejects anyone not in `OWNER_ID` / `ADMINS` (fixes critical Broken Access Control in v1!).
    pub async fn handle_admin_set_expiry(
        &self,
        actor_user_id: i64,
        target_user_id: i64,
        days_or_now: &str,
    ) -> Result<String> {
        if !self.config.is_admin(actor_user_id) {
            anyhow::bail!("Akses ditolak: hanya Owner/Admin yang dapat menggunakan /set.");
        }

        let new_exp = if days_or_now.eq_ignore_ascii_case("now") {
            Utc::now()
        } else {
            let days: i64 = days_or_now
                .parse()
                .context("Jumlah hari harus berupa angka atau 'now'")?;
            Utc::now() + ChronoDuration::days(days)
        };

        self.db.set_date_end(target_user_id, new_exp).await?;
        self.clients.set_expiry_cache(target_user_id, Some(new_exp));

        let jkt = new_exp.with_timezone(&Jakarta);
        // Instant kill when admin expires a user (`/set <uid> now` or past date)
        if new_exp <= Utc::now() && !self.config.is_admin(target_user_id) {
            self.expire_and_unload_user(target_user_id, Some(new_exp))
                .await;
            return Ok(format!(
                "✅ Masa aktif <code>{target_user_id}</code> diakhiri (<code>{} WIB</code>) & userbot <b>langsung dihentikan</b>.",
                jkt.format("%d-%m-%Y %H:%M")
            ));
        }

        Ok(format!(
            "✅ Masa aktif <code>{target_user_id}</code> diperbarui ke <code>{} WIB</code>.",
            jkt.format("%d-%m-%Y %H:%M")
        ))
    }

    /// Strictly authorized seller activation (`/small` or `/smallpro` inside `SELLER_GROUP`).
    pub async fn handle_seller_activate(
        &self,
        chat_id: i64,
        seller_id: i64,
        target_user_id: i64,
        plan: &str,
        months: i64,
    ) -> Result<String> {
        if !self.config.is_seller_group(chat_id) && !self.config.is_admin(seller_id) {
            anyhow::bail!("Perintah seller hanya dapat digunakan di grup seller resmi.");
        }
        if !(1..=12).contains(&months) {
            anyhow::bail!("Durasi paket harus antara 1 hingga 12 bulan.");
        }
        let normalized_plan = if cilik_db::is_pro_plan(plan) {
            "joinpro"
        } else {
            "join"
        };

        let add_days = ChronoDuration::days(months * 30);
        let base = self
            .db
            .get_date_end(target_user_id)
            .await?
            .filter(|dt| *dt > Utc::now())
            .unwrap_or_else(Utc::now);
        let new_expiry = base + add_days;

        self.db.set_plan(target_user_id, normalized_plan).await?;
        self.clients
            .hot_cache()
            .set_plan(target_user_id, normalized_plan.to_string());
        self.db.add_prem(target_user_id).await?;
        self.db.add_seller_buyer(target_user_id, seller_id).await?;
        self.db.set_date_end(target_user_id, new_expiry).await?;
        self.clients.set_expiry_cache(target_user_id, Some(new_expiry));

        let jkt = new_expiry.with_timezone(&Jakarta);
        Ok(format!(
            "✅ Done!\n\nUser ID: <code>{target_user_id}</code>\nPlan: <b>{normalized_plan}</b> | <code>{months} bulan</code>\nExpired: <code>{}</code>",
            jkt.format("%d-%B-%Y")
        ))
    }

    /// Cancel a transaction and cleanly roll back the buyer's `prem`, `date_end`, and running userbot if applicable.
    /// - If this was a renewal (`prev_date_end_ts` still in the future), restores the original expiry without stopping their userbot.
    /// - If this was a new activation (or previously expired), revokes `prem`, expires `date_end`, and unloads the userbot immediately.
    pub async fn execute_cancel_transaction_and_rollback(
        &self,
        transaction_id: &str,
    ) -> Result<cilik_db::SellerTransaction> {
        let tx = self.db.apply_transaction_cancel_db(transaction_id).await?;
        let now_utc = Utc::now();

        if let Some(prev_ts) = tx.prev_date_end_ts {
            if prev_ts > now_utc.timestamp() {
                if let Some(prev_dt) = chrono::DateTime::<Utc>::from_timestamp(prev_ts, 0) {
                    let _ = self.db.set_date_end(tx.target_user_id, prev_dt).await;
                    self.clients.set_expiry_cache(tx.target_user_id, Some(prev_dt));
                    return Ok(tx);
                }
            }
        }

        // New buyer or previously expired -> revoke access & stop client if they already logged in
        if !self.config.is_admin(tx.target_user_id) {
            let _ = self.db.remove_prem(tx.target_user_id).await;
            let _ = self.db.set_date_end(tx.target_user_id, now_utc).await;
            self.expire_and_unload_user(tx.target_user_id, Some(now_utc))
                .await;
        }
        Ok(tx)
    }

    /// Change a transaction's duration (`months` & `price`) and shift the buyer's `date_end` smoothly
    /// without logging out or interrupting their active userbot.
    pub async fn execute_change_transaction_months(
        &self,
        transaction_id: &str,
        new_months: i64,
    ) -> Result<(cilik_db::SellerTransaction, i64, chrono::DateTime<Utc>)> {
        let (tx, delta_months) = self
            .db
            .apply_transaction_months_change_db(transaction_id, new_months)
            .await?;

        let now_utc = Utc::now();
        let cur_exp = self
            .db
            .get_date_end(tx.target_user_id)
            .await
            .ok()
            .flatten()
            .unwrap_or(now_utc);
        let shifted = cur_exp + ChronoDuration::days(delta_months * 30);

        // Safety floor: never accidentally expire a buyer who was reduced from e.g. 3 months -> 1 month
        let purchase_dt =
            chrono::DateTime::<Utc>::from_timestamp(tx.created_ts, 0).unwrap_or(now_utc);
        let min_expected = purchase_dt + ChronoDuration::days(new_months * 30);
        let final_exp = if shifted < min_expected && delta_months < 0 {
            min_expected
        } else {
            shifted
        };

        self.db.set_date_end(tx.target_user_id, final_exp).await?;
        self.clients
            .set_expiry_cache(tx.target_user_id, Some(final_exp));

        Ok((tx, delta_months, final_exp))
    }

    /// Transfer exact remaining subscription time (NO bonus days), plan, and user settings
    /// from an old/banned account (`old_uid`) to a new account (`new_uid`).
    /// Revokes & expires `old_uid` so double usage is impossible, and creates NO new sales transaction (Rp0).
    pub async fn execute_account_transfer(
        &self,
        old_uid: i64,
        new_uid: i64,
    ) -> Result<(String, i64, chrono::DateTime<Utc>)> {
        if old_uid == new_uid {
            anyhow::bail!("User ID lama dan User ID baru tidak boleh sama.");
        }
        let now_utc = Utc::now();
        let old_exp = self
            .db
            .get_date_end(old_uid)
            .await?
            .ok_or_else(|| anyhow::anyhow!("User lama {old_uid} tidak memiliki data masa aktif."))?;
        let remaining = old_exp - now_utc;
        if remaining.num_seconds() <= 0 {
            anyhow::bail!("Masa aktif user lama {old_uid} sudah habis / expired.");
        }

        let old_plan = self
            .db
            .get_plan(old_uid)
            .await
            .unwrap_or_else(|_| "join".to_string());
        let norm_plan = if cilik_db::is_pro_plan(&old_plan) {
            "joinpro".to_string()
        } else {
            "join".to_string()
        };

        let new_base = self
            .db
            .get_date_end(new_uid)
            .await
            .ok()
            .flatten()
            .filter(|dt| *dt > now_utc)
            .unwrap_or(now_utc);
        let new_expiry = new_base + remaining;

        // 1. Activate new account with exact remaining duration & same plan
        self.db.set_plan(new_uid, &norm_plan).await?;
        self.clients.hot_cache().set_plan(new_uid, norm_plan.clone());
        self.db.add_prem(new_uid).await?;
        let _ = self.db.remove_revoked(new_uid).await;
        self.db.set_date_end(new_uid, new_expiry).await?;
        self.clients.set_expiry_cache(new_uid, Some(new_expiry));
        let _ = self.db.copy_user_settings(old_uid, new_uid).await;

        // 2. Cleanly disable & lock old account so it cannot be used concurrently
        if !self.config.is_admin(old_uid) {
            let _ = self.db.remove_prem(old_uid).await;
            let _ = self.db.set_date_end(old_uid, now_utc).await;
            self.expire_and_unload_user(old_uid, Some(now_utc)).await;
        }

        // 3. Notify new account via Bot PM
        let rem_str = cilik_db::format_remaining_duration(remaining.num_seconds());
        let exp_wib = new_expiry
            .with_timezone(&Jakarta)
            .format("%d-%m-%Y %H:%M WIB")
            .to_string();
        let bot_uname = self.config.username_bot.trim().trim_start_matches('@');
        let bot_tag = if bot_uname.is_empty() {
            "riaa_userbot"
        } else {
            bot_uname
        };
        let welcome_html = format!(
            "🔄 <b>Pindah Akun Berhasil!</b>\n\n\
             Sisa masa aktif dari akun lama (<code>{old_uid}</code>) telah dipindahkan ke akun Anda:\n\
             • <b>Plan:</b> <b>{}</b>\n\
             • <b>Sisa Masa Aktif:</b> <code>{rem_str}</code>\n\
             • <b>Expired:</b> <code>{exp_wib}</code>\n\
             • <b>Settingan Lama:</b> <i>Disalin otomatis (prefix, notes, filter, blacklist)</i>\n\n\
             Silakan ketik <code>/buatbot</code> di @{bot_tag} untuk memasang userbot Anda.",
            cilik_db::plan_display_label(&norm_plan),
        );
        let _ = self.send_html(new_uid, &welcome_html).await;

        Ok((norm_plan, remaining.num_seconds(), new_expiry))
    }

    /// Spawn all control-plane background loops (expiry cleanup, revoke notifier, 04:30 WIB reminders).
    pub fn spawn_background_loops(&self, cancel: CancellationToken) {
        // 1. Revoked session notifier (every 30s)
        let rev_self = self.clone();
        let rev_cancel = cancel.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = rev_cancel.cancelled() => break,
                    _ = interval.tick() => {
                        if let Err(e) = rev_self.check_revoked_once().await {
                            warn!("Revoked check error: {e}");
                        }
                    }
                }
            }
        });

        // 2. Expired userbot cleanup (every 2 minutes — union scan across DB + RAM, zero worker restarts!)
        let exp_self = self.clone();
        let exp_cancel = cancel.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(120));
            loop {
                tokio::select! {
                    _ = exp_cancel.cancelled() => break,
                    _ = interval.tick() => {
                        if let Err(e) = exp_self.cleanup_expired_once().await {
                            warn!("Expired cleanup error: {e}");
                        }
                    }
                }
            }
        });

        // 3. Daily 04:30 WIB expiry reminder + PM Welcome daily reset (`clear_welcome`)
        let rem_self = self.clone();
        let rem_cancel = cancel.clone();
        tokio::spawn(async move {
            loop {
                let sleep_dur = duration_until_next_0430_wib();
                tokio::select! {
                    _ = rem_cancel.cancelled() => break,
                    _ = tokio::time::sleep(sleep_dur) => {
                        if let Err(e) = rem_self.db.clear_all_pm_welcome_daily().await {
                            warn!("PM Welcome daily reset error: {e}");
                        }
                        if let Err(e) = rem_self.send_expiry_reminders_once().await {
                            warn!("Expiry reminder error: {e}");
                        }
                    }
                }
            }
        });

        // 4. Periodic RAM cache pruner (every 10 minutes — prevents unbounded DashMap growth)
        let prune_self = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(600));
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = interval.tick() => {
                        prune_self.prune_ephemeral_maps();
                        prune_self.clients.prune_ephemeral_caches();
                    }
                }
            }
        });
    }

    pub fn prune_ephemeral_maps(&self) {
        let now = Instant::now();
        self.pdf_collectors
            .retain(|_, (_, _, ts)| now.duration_since(*ts) < Duration::from_secs(900));
        self.suit_games
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(1800));
        self.uno_lobbies
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(1800));
        self.calc_buffers
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(1800));
        self.font_texts
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(1800));
        self.note_editor_states
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(600));
        self.manual_login_states
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(600));
        self.last_inline_orig_msg
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(1800));
    }

    async fn check_revoked_once(&self) -> Result<()> {
        let revoked = self.db.get_revoked().await?;
        let now = Instant::now();
        for uid in revoked {
            let _ = self.db.remove_revoked(uid).await;

            let recently_sent = {
                let mut seen = self.notified_revoked.lock().await;
                seen.retain(|_, ts| now.duration_since(*ts) < Duration::from_secs(60));
                if seen.contains_key(&uid) {
                    true
                } else {
                    seen.insert(uid, now);
                    false
                }
            };
            if recently_sent {
                continue;
            }

            let exp = self.db.get_date_end(uid).await.ok().flatten();
            let remaining_msg = if let Some(dt) = exp.filter(|d| *d > Utc::now()) {
                let jkt = dt.with_timezone(&Jakarta);
                format!(
                    "\n\nSisa masa aktif Anda tetap aman sampai <code>{} WIB</code>.\n\
                     Akses <code>/buatbot</code> telah dibuka kembali. Silakan login ulang untuk mengaktifkan userbot.",
                    jkt.format("%d-%B-%Y %H:%M")
                )
            } else {
                "\n\nSilakan perpanjang paket lalu gunakan <code>/buatbot</code> untuk login kembali."
                    .to_string()
            };

            let _ = self
                .send_html(
                    uid,
                    &format!("⚠️ <b>Sesi Riaa Userbot Anda terputus/keluar dari perangkat Telegram.</b>{remaining_msg}"),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        Ok(())
    }

    /// Immediately stop, purge DB records (including `prem`), and notify an expired user.
    pub async fn expire_and_unload_user(&self, uid: i64, exp: Option<DateTime<Utc>>) {
        let plan = self
            .db
            .get_plan(uid)
            .await
            .unwrap_or_else(|_| "small".to_string());
        let exp_label = exp
            .map(|d| d.with_timezone(&Jakarta).format("%d-%B-%Y %H:%M WIB").to_string())
            .unwrap_or_else(|| "Tidak terdaftar".to_string());

        // Instant hot-remove from Rust memory + full DB cleanup (ubot, date_id, active_client, prem)
        self.clients.purge_expired_client(uid).await;

        info!(user_id = uid, "Expired userbot unloaded & purged cleanly");
        let msg = format!(
            "😞 <b>Maaf, Riaa Userbot Anda telah berakhir/kedaluwarsa</b>\n\n\
             • <b>Plan Sebelumnya:</b> <code>{}</code>\n\
             • <b>Masa Aktif:</b> <code>{exp_label}</code>\n\n\
             Silakan perpanjang masa aktif Userbot untuk melanjutkan.",
            plan.to_uppercase()
        );
        let _ = self.send_html(uid, &msg).await;
    }

    async fn cleanup_expired_once(&self) -> Result<()> {
        let now = Utc::now();

        // Union of ALL known userbot IDs: active_clients + client.ubot + currently online in RAM!
        let mut all_uids: HashSet<i64> = self
            .db
            .get_active_clients()
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();
        if let Ok(bots) = self.db.get_userbots().await {
            for b in bots {
                all_uids.insert(b.user_id);
            }
        }
        for info in self.clients.list_runtime_info() {
            all_uids.insert(info.user_id);
        }

        for uid in all_uids {
            if self.config.is_admin(uid) {
                continue;
            }
            let exp = self.db.get_date_end(uid).await?;
            self.clients.set_expiry_cache(uid, exp);
            if is_subscription_expired(exp, now) {
                self.expire_and_unload_user(uid, exp).await;
            }
        }

        // Also prune stale `prem` (`bot.akses`) entries that have no EXP or whose EXP has already passed
        if let Ok(prem_uids) = self.db.get_prem().await {
            for uid in prem_uids {
                if self.config.is_admin(uid) {
                    continue;
                }
                if let Ok(exp) = self.db.get_date_end(uid).await {
                    if is_subscription_expired(exp, now) {
                        let _ = self.db.remove_prem(uid).await;
                    }
                }
            }
        }
        Ok(())
    }

    async fn send_expiry_reminders_once(&self) -> Result<()> {
        let now = Utc::now();
        let active_ids = self.db.get_active_clients().await?;

        for uid in active_ids {
            let Some(exp) = self.db.get_date_end(uid).await? else {
                continue;
            };
            let secs_left = (exp - now).num_seconds();
            let days_left = ((secs_left as f64) / 86400.0).ceil() as i64;
            if (1..=3).contains(&days_left) {
                let plan = self.db.get_plan(uid).await.unwrap_or_else(|_| "small".to_string());
                let jkt = exp.with_timezone(&Jakarta);
                let msg = format!(
                    "⚠️ <b>Pemberitahuan Masa Aktif</b>\n\n\
                     • <b>Plan:</b> <code>{}</code>\n\
                     • <b>Masa Aktif:</b> <code>{} WIB</code>\n\
                     • <b>Sisa Hari:</b> <code>{days_left} hari lagi</code>\n\n\
                     Segera perpanjang agar Userbot Anda tidak terhenti.",
                    plan.to_uppercase(),
                    jkt.format("%d-%B-%Y %H:%M")
                );
                let _ = self.send_html(uid, &msg).await;
            }
        }
        Ok(())
    }
}

fn duration_until_next_0430_wib() -> Duration {
    let now = Utc::now().with_timezone(&Jakarta);
    let mut target = now
        .with_hour(4)
        .and_then(|d| d.with_minute(30))
        .and_then(|d| d.with_second(0))
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(now);

    if now >= target {
        target += ChronoDuration::days(1);
    }
    let secs = (target - now).num_seconds().max(60) as u64;
    Duration::from_secs(secs)
}

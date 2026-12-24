use crate::command::parse_command;
use crate::hot_cache::{ClientHotCache, ResourceGuard};
use crate::plugins::{
    afk_pm, autoreact, dispatch_command, fun_anim, gcast, notes_filters, social_games,
    CommandContext,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use cilik_config::AppConfig;
use cilik_copy::CopyEngine;
use cilik_db::{AppDatabase, UserbotRecord};
use cilik_session::memory_session_from_kurigram_string;
use cilik_vc_client::VcSidecarClient;
use dashmap::{DashMap, DashSet};
use grammers_client::update::Update;
use grammers_client::Client;
use grammers_mtsender::{SenderPool, UpdatesConfiguration};
use grammers_session::types::{PeerAuth, PeerId, PeerInfo, PeerKind, PeerRef};
use grammers_session::Session;
use grammers_tl_types as tl;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

#[derive(Debug, Clone, Serialize)]
pub struct ClientRuntimeInfo {
    pub user_id: i64,
    pub api_id: i32,
    pub online: bool,
    pub uptime_secs: u64,
}

struct RunningClient {
    user_id: i64,
    api_id: i32,
    client: Client,
    cancel: CancellationToken,
    started_at: Instant,
    runner_task: JoinHandle<()>,
    updates_task: JoinHandle<()>,
    supervisor_task: JoinHandle<()>,
}

impl RunningClient {
    fn shutdown(&self) {
        self.cancel.cancel();
        self.client.disconnect();
        self.updates_task.abort();
        self.supervisor_task.abort();
        self.runner_task.abort();
    }
}

/// Single-process Multi-Tenant Userbot Manager.
///
/// Replaces v1's multi-process systemd `scale_workers()` architecture:
/// - Runs 200-500+ Telegram MTProto clients inside ONE Tokio process
/// - Live `grammers` `UpdateStream` per client executing all Wave-1 & Wave-2 plugins
/// - Instant hot-add & hot-remove without restarting any other userbot
/// - Staggered cold-boot rate limiting (safe when moving to a fresh VPS IP)
#[derive(Clone)]
pub struct ClientManager {
    config: Arc<AppConfig>,
    db: AppDatabase,
    copy_engine: CopyEngine,
    vc_client: VcSidecarClient,
    http: reqwest::Client,
    started_at: Instant,
    clients: Arc<DashMap<i64, RunningClient>>,
    prefixes: Arc<DashMap<i64, Vec<String>>>,
    expiry_cache: Arc<DashMap<i64, Option<DateTime<Utc>>>>,
    hot_cache: ClientHotCache,
    guard: ResourceGuard,
    inline_bot_peers: Arc<DashMap<i64, PeerRef>>,
    recent_inline_peers: Arc<DashMap<(i64, i64), (PeerRef, Instant)>>,
    tagall_tokens: Arc<DashMap<(i64, i64), CancellationToken>>,
    pm_warns: Arc<DashMap<(i64, i64), (u32, Instant)>>,
    pm_warn_msg_ids: Arc<DashMap<(i64, i64), Vec<i32>>>,
    known_bot_peers: Arc<DashSet<i64>>,
    passive_cooldowns: Arc<DashMap<(i64, i64, &'static str), Instant>>,
    log_tx: broadcast::Sender<String>,
}

impl ClientManager {
    pub fn new(
        config: Arc<AppConfig>,
        db: AppDatabase,
        copy_engine: CopyEngine,
        vc_client: VcSidecarClient,
        log_tx: broadcast::Sender<String>,
    ) -> Self {
        let guard = ResourceGuard::new(
            config.ffmpeg_max_concurrent,
            config.daily_api_quota_small,
            config.daily_api_quota_pro,
        );
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/124.0.0.0 Safari/537.36")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            config,
            db,
            copy_engine,
            vc_client,
            http,
            started_at: Instant::now(),
            clients: Arc::new(DashMap::new()),
            prefixes: Arc::new(DashMap::new()),
            expiry_cache: Arc::new(DashMap::new()),
            hot_cache: ClientHotCache::new(),
            guard,
            inline_bot_peers: Arc::new(DashMap::new()),
            recent_inline_peers: Arc::new(DashMap::new()),
            tagall_tokens: Arc::new(DashMap::new()),
            pm_warns: Arc::new(DashMap::new()),
            pm_warn_msg_ids: Arc::new(DashMap::new()),
            known_bot_peers: Arc::new(DashSet::new()),
            passive_cooldowns: Arc::new(DashMap::new()),
            log_tx,
        }
    }

    /// Shared pooled HTTP client across all plugins (avoids per-command TLS store allocation).
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Process uptime in seconds (used for v1-parity `.ping` and `.alive`).
    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    /// Remember the destination `PeerRef` where an inline bot message was just sent so `Close` can delete it in O(1).
    pub fn cache_inline_peer(&self, user_id: i64, chat_id: i64, peer: PeerRef) {
        self.recent_inline_peers
            .insert((user_id, chat_id), (peer, Instant::now()));
    }

    /// Delete messages in a chat on behalf of an online userbot (replaces v1 Redis `cilik:delete_msg` for inline Close button).
    /// Returns `true` if Telegram accepted the delete request.
    pub async fn delete_messages_for_user(&self, user_id: i64, chat_id: i64, msg_ids: &[i32]) -> bool {
        let valid_ids: Vec<i32> = msg_ids.iter().copied().filter(|&id| id > 0).collect();
        if valid_ids.is_empty() {
            return false;
        }
        let Some(client) = self.clients.get(&user_id).map(|c| c.client.clone()) else {
            return false;
        };

        let target_bare = bare_id_from_chat_id(chat_id);

        // 1. O(1) fast path: cached PeerRef from when the inline message was sent (exact for PM/Group/Supergroup/Channel!)
        if let Some(pref) = self.recent_inline_peers.get(&(user_id, chat_id)).map(|e| e.0) {
            if client.delete_messages(pref, &valid_ids).await.is_ok() {
                return true;
            }
        }
        // Also check cached PeerRef matching bare_id (handles `-bare` vs `-100bare` from unpacked inline_message_id)
        if target_bare > 0 {
            let matched_cached = self
                .recent_inline_peers
                .iter()
                .find(|e| e.key().0 == user_id && bare_id_from_chat_id(e.key().1) == target_bare)
                .map(|e| e.value().0);
            if let Some(pref) = matched_cached {
                if client.delete_messages(pref, &valid_ids).await.is_ok() {
                    return true;
                }
            }
        }

        // 2. Private chat / Saved Messages fast path: Telegram `messages.deleteMessages(revoke=true)` deletes by ID directly!
        if chat_id > 0 || chat_id == user_id {
            if let Ok(me) = client.get_me().await {
                if let Ok(Some(me_ref)) = me.to_ref().await {
                    if client.delete_messages(me_ref, &valid_ids).await.is_ok() {
                        return true;
                    }
                }
            }
        }

        // 3. Fallback: scan dialogs matching either exact Bot API ID or bare peer ID
        let mut dialogs = client.iter_dialogs();
        while let Ok(Some(d)) = dialogs.next().await {
            let pid = d.peer().id();
            let same_chat = crate::plugins::peer_id_to_bot_api_id(pid) == chat_id
                || (target_bare > 0 && pid.bare_id_unchecked() == target_bare);
            if same_chat {
                if let Ok(Some(pref)) = d.peer().to_ref().await {
                    if client.delete_messages(pref, &valid_ids).await.is_ok() {
                        return true;
                    }
                }
                break;
            }
        }
        false
    }

    pub fn is_known_bot(&self, peer_uid: i64) -> bool {
        self.known_bot_peers.contains(&peer_uid)
    }

    pub fn mark_known_bot(&self, peer_uid: i64) {
        if peer_uid > 0 {
            self.known_bot_peers.insert(peer_uid);
        }
    }

    async fn resolve_private_peer_ref(&self, owner_uid: i64, peer_uid: i64) -> Option<(Client, PeerRef)> {
        let client = self.clients.get(&owner_uid).map(|c| c.client.clone())?;
        if let Some(pref) = self.recent_inline_peers.get(&(owner_uid, peer_uid)).map(|e| e.0) {
            return Some((client, pref));
        }
        let mut dialogs = client.iter_dialogs();
        while let Ok(Some(d)) = dialogs.next().await {
            let pid = d.peer().id();
            if pid.kind() == grammers_session::types::PeerKind::User && pid.bare_id_unchecked() == peer_uid {
                if let Ok(Some(pref)) = d.peer().to_ref().await {
                    self.cache_inline_peer(owner_uid, peer_uid, pref);
                    return Some((client, pref));
                }
                break;
            }
        }
        None
    }

    /// Approve a PM sender on behalf of `owner_uid` and clean up all PM Permit warning messages in that chat.
    pub async fn approve_pm_and_cleanup(&self, owner_uid: i64, peer_uid: i64) -> bool {
        self.hot_cache.set_pm_approved(owner_uid, peer_uid, true);
        let _ = self.db.approve_pm_user(owner_uid, peer_uid).await;
        self.reset_pm_warns(owner_uid, peer_uid);

        let mut ids_to_delete = self.take_pm_warn_msgs(owner_uid, peer_uid);
        let Some((client, peer_ref)) = self.resolve_private_peer_ref(owner_uid, peer_uid).await else {
            return !ids_to_delete.is_empty();
        };

        let bot_uid = self
            .get_cached_inline_bot(owner_uid)
            .map(|b| b.id.bare_id_unchecked())
            .or_else(|| {
                self.config
                    .bot_token
                    .split(':')
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
            });
        let mut iter = client.iter_messages(peer_ref).limit(25);
        while let Ok(Some(m)) = iter.next().await {
            if !m.outgoing() {
                continue;
            }
            let is_via_our_bot = m
                .via_bot_id()
                .is_some_and(|vb| bot_uid.map(|bid| vb == bid).unwrap_or(true));
            let looks_like_pm_warn =
                m.text().contains("PM Security") || m.text().contains("Peringatan ");
            if (is_via_our_bot || looks_like_pm_warn) && !ids_to_delete.contains(&m.id()) {
                ids_to_delete.push(m.id());
            }
        }
        if !ids_to_delete.is_empty() {
            let _ = client.delete_messages(peer_ref, &ids_to_delete).await;
        }
        true
    }

    /// Reject & block a PM sender on behalf of `owner_uid`, removing any tracked PM Permit warning messages.
    pub async fn reject_pm_and_block(&self, owner_uid: i64, peer_uid: i64) -> bool {
        self.hot_cache.set_pm_approved(owner_uid, peer_uid, false);
        let _ = self.db.disapprove_pm_user(owner_uid, peer_uid).await;
        self.reset_pm_warns(owner_uid, peer_uid);

        let old_ids = self.take_pm_warn_msgs(owner_uid, peer_uid);
        let Some((client, peer_ref)) = self.resolve_private_peer_ref(owner_uid, peer_uid).await else {
            return false;
        };
        if !old_ids.is_empty() {
            let _ = client.delete_messages(peer_ref, &old_ids).await;
        }
        client
            .invoke(&tl::functions::contacts::Block {
                my_stories_from: false,
                id: peer_ref.into(),
            })
            .await
            .is_ok()
    }

    /// Resolve a Telegram `@username` (or `t.me/username`) to `(user_id, full_name)` via any online MTProto client.
    /// Used by Bot API seller/admin commands (`/small`, `/smallpro`, `/upgradepro`, `/onsmall`, `/ceksmall`, `/set`)
    /// because Telegram's HTTP Bot API has no `resolveUsername` RPC.
    pub async fn resolve_username_user(&self, raw_username: &str) -> std::result::Result<(i64, String), String> {
        let clean = raw_username
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_start_matches("t.me/")
            .trim_start_matches("telegram.me/")
            .trim_start_matches('@')
            .split(&['/', '?'][..])
            .next()
            .unwrap_or("")
            .trim();

        if clean.is_empty()
            || clean.len() < 3
            || !clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(format!("Format username <code>{}</code> tidak valid.", crate::plugins::escape_html(raw_username)));
        }

        // Prefer owner's online client, then fallback to any active userbot client
        let client = self
            .clients
            .get(&self.config.owner_id)
            .map(|c| c.client.clone())
            .or_else(|| self.clients.iter().next().map(|e| e.client.clone()));

        let Some(client) = client else {
            return Err(
                "Belum ada userbot yang online untuk resolve <code>@username</code>. Gunakan <code>user_id</code> angka atau login minimal 1 userbot dulu.".to_string(),
            );
        };

        match client.resolve_username(clean).await {
            Ok(Some(grammers_client::peer::Peer::User(u))) => {
                let uid = u.id().bare_id_unchecked();
                let name = u.full_name();
                Ok((uid, if name.is_empty() { format!("@{clean}") } else { name }))
            }
            Ok(Some(_)) => Err(format!("<code>@{clean}</code> bukan akun user (grup/channel).")),
            Ok(None) => Err(format!("Username <code>@{clean}</code> tidak ditemukan di Telegram.")),
            Err(e) => Err(format!(
                "Gagal resolve <code>@{clean}</code>: <code>{}</code>",
                crate::plugins::escape_html(&e.to_string())
            )),
        }
    }

    pub fn client_cancel_token(&self, user_id: i64) -> Option<CancellationToken> {
        self.clients.get(&user_id).map(|c| c.cancel.clone())
    }

    pub fn get_cached_inline_bot(&self, user_id: i64) -> Option<PeerRef> {
        self.inline_bot_peers.get(&user_id).map(|r| *r)
    }

    pub fn set_cached_inline_bot(&self, user_id: i64, bot_ref: PeerRef) {
        self.inline_bot_peers.insert(user_id, bot_ref);
    }

    pub fn clear_cached_inline_bot(&self, user_id: i64) {
        self.inline_bot_peers.remove(&user_id);
    }

    /// Per-(owner, peer, kind) cooldown guard for passive listeners (AFK / PM Permit) to prevent FloodWait spam.
    /// Returns `true` if allowed to send now, `false` if still cooling down.
    pub fn check_and_set_cooldown(
        &self,
        owner_uid: i64,
        peer_uid: i64,
        kind: &'static str,
        cooldown: Duration,
    ) -> bool {
        let now = Instant::now();
        let key = (owner_uid, peer_uid, kind);
        if let Some(prev) = self.passive_cooldowns.get(&key) {
            if now.duration_since(*prev) < cooldown {
                return false;
            }
        }
        self.passive_cooldowns.insert(key, now);
        true
    }

    /// Periodically evict stale in-memory warn/cooldown entries to guarantee bounded RAM usage.
    pub fn prune_ephemeral_caches(&self) {
        let now = Instant::now();
        self.pm_warns
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(3600));
        self.passive_cooldowns
            .retain(|_, ts| now.duration_since(*ts) < Duration::from_secs(600));
        self.recent_inline_peers
            .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(1800));
    }

    pub fn hot_cache(&self) -> &ClientHotCache {
        &self.hot_cache
    }

    pub fn guard(&self) -> &ResourceGuard {
        &self.guard
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn db(&self) -> &AppDatabase {
        &self.db
    }

    pub fn copy_engine(&self) -> &CopyEngine {
        &self.copy_engine
    }

    pub fn vc_client(&self) -> &VcSidecarClient {
        &self.vc_client
    }

    pub fn get_prefixes(&self, user_id: i64) -> Vec<String> {
        self.prefixes
            .get(&user_id)
            .map(|p| p.clone())
            .unwrap_or_else(|| vec![".".into(), "-".into(), "!".into(), "^".into()])
    }

    pub fn set_prefixes_cache(&self, user_id: i64, prefixes: Vec<String>) {
        self.prefixes.insert(user_id, prefixes);
    }

    pub fn set_expiry_cache(&self, user_id: i64, expiry: Option<DateTime<Utc>>) {
        self.expiry_cache.insert(user_id, expiry);
    }

    /// O(1) in-memory real-time expiry check evaluated on every command/update.
    pub fn is_user_expired_now(&self, user_id: i64, now: DateTime<Utc>) -> bool {
        if self.config.is_admin(user_id) {
            return false;
        }
        match self.expiry_cache.get(&user_id) {
            Some(entry) => is_subscription_expired(*entry, now),
            None => false,
        }
    }

    /// Verify from MongoDB that `user_id` has a valid future expiry before booting/restarting.
    /// Automatically purges expired records so expired sessions can never be revived.
    pub async fn verify_and_cache_subscription(&self, user_id: i64) -> Result<()> {
        if self.config.is_admin(user_id) {
            self.expiry_cache.insert(user_id, None);
            return Ok(());
        }
        let exp = self.db.get_date_end(user_id).await?;
        self.expiry_cache.insert(user_id, exp);
        if is_subscription_expired(exp, Utc::now()) {
            self.purge_expired_client(user_id).await;
            anyhow::bail!("Masa aktif userbot {user_id} telah berakhir atau tidak terdaftar");
        }
        Ok(())
    }

    /// Immediately unload an expired client from memory and remove all active/premium DB records.
    pub async fn purge_expired_client(&self, user_id: i64) {
        self.hot_remove_client(user_id).await;
        let _ = self.db.remove_ubot(user_id).await;
        let _ = self.db.remove_active_client(user_id).await;
        let _ = self.db.remove_date_end(user_id).await;
        let _ = self.db.remove_prem(user_id).await;
        self.emit_log(format!("[INFO] Client {user_id} dihentikan karena masa aktif habis"));
    }

    pub fn register_tagall(&self, user_id: i64, chat_id: i64) -> CancellationToken {
        let tok = CancellationToken::new();
        if let Some((_, old)) = self.tagall_tokens.remove(&(user_id, chat_id)) {
            old.cancel();
        }
        self.tagall_tokens.insert((user_id, chat_id), tok.clone());
        tok
    }

    pub fn cancel_tagall(&self, user_id: i64, chat_id: i64) -> bool {
        if let Some((_, tok)) = self.tagall_tokens.remove(&(user_id, chat_id)) {
            tok.cancel();
            true
        } else {
            false
        }
    }

    pub fn clear_tagall(&self, user_id: i64, chat_id: i64) {
        self.tagall_tokens.remove(&(user_id, chat_id));
    }

    pub fn increment_pm_warns(&self, owner_uid: i64, peer_uid: i64) -> u32 {
        let now = Instant::now();
        let mut entry = self.pm_warns.entry((owner_uid, peer_uid)).or_insert((0, now));
        entry.0 += 1;
        entry.1 = now;
        entry.0
    }

    pub fn reset_pm_warns(&self, owner_uid: i64, peer_uid: i64) {
        self.pm_warns.remove(&(owner_uid, peer_uid));
    }

    pub fn record_pm_warn_msg(&self, owner_uid: i64, peer_uid: i64, msg_id: i32) {
        if msg_id <= 0 {
            return;
        }
        let mut entry = self.pm_warn_msg_ids.entry((owner_uid, peer_uid)).or_default();
        if !entry.contains(&msg_id) {
            entry.push(msg_id);
        }
        if entry.len() > 20 {
            let excess = entry.len() - 20;
            entry.drain(0..excess);
        }
    }

    pub fn take_pm_warn_msgs(&self, owner_uid: i64, peer_uid: i64) -> Vec<i32> {
        self.pm_warn_msg_ids
            .remove(&(owner_uid, peer_uid))
            .map(|(_, v)| v)
            .unwrap_or_default()
    }

    pub fn emit_log(&self, line: String) {
        let _ = self.log_tx.send(line);
    }

    pub fn active_count(&self) -> usize {
        self.clients.len()
    }

    pub fn is_online(&self, user_id: i64) -> bool {
        self.clients.contains_key(&user_id)
    }

    pub fn list_runtime_info(&self) -> Vec<ClientRuntimeInfo> {
        self.clients
            .iter()
            .map(|e| ClientRuntimeInfo {
                user_id: e.user_id,
                api_id: e.api_id,
                online: true,
                uptime_secs: e.started_at.elapsed().as_secs(),
            })
            .collect()
    }

    /// Cold-boot all userbots from MongoDB with staggered pacing (`stagger_clients_per_sec`).
    pub async fn boot_all_staggered(&self) -> Result<()> {
        let bots = self.db.get_userbots().await?;
        let total = bots.len();
        let rate = self.config.stagger_clients_per_sec.max(1);
        let delay = Duration::from_millis((1000 / rate as u64).max(20));

        info!(
            total,
            rate_per_sec = rate,
            "Starting staggered cold-boot for all userbot clients"
        );
        self.emit_log(format!(
            "[INFO] Staggered cold-boot: loading {total} clients ({rate}/sec)"
        ));

        for bot in bots {
            let uid = bot.user_id;
            if let Err(err) = self.hot_add_client(bot).await {
                error!(user_id = uid, error = %err, "Failed to start userbot during boot");
                self.emit_log(format!("[ERROR] Client {uid} failed to start: {err}"));
            }
            tokio::time::sleep(delay).await;
        }

        info!(
            loaded = self.clients.len(),
            total,
            "Staggered cold-boot finished"
        );
        Ok(())
    }

    /// Start a single userbot immediately (with live `UpdateStream`!) without touching other clients.
    pub async fn hot_add_client(&self, record: UserbotRecord) -> Result<()> {
        let uid = record.user_id;
        // Strict expiry gate BEFORE connecting to Telegram MTProto (blocks expired cold-boot & /control restart)
        self.verify_and_cache_subscription(uid).await?;
        self.hot_remove_client(uid).await;

        let (session, decoded) = memory_session_from_kurigram_string(&record.session_string)
            .with_context(|| format!("Invalid Kurigram session_string for user {uid}"))?;

        let api_id = if record.api_id > 0 {
            record.api_id
        } else {
            decoded.api_id as i32
        };

        let SenderPool {
            runner,
            updates,
            handle,
        } = SenderPool::new(Arc::clone(&session), api_id);
        let client = Client::new(handle);

        let cancel = CancellationToken::new();
        let runner_cancel = cancel.clone();
        let runner_task = tokio::spawn(async move {
            tokio::select! {
                _ = runner_cancel.cancelled() => {}
                _ = runner.run() => {}
            }
        });

        let is_authorized = tokio::time::timeout(Duration::from_secs(15), client.is_authorized())
            .await
            .context("Timed out checking client authorization")?
            .context("RPC error while checking client authorization")?;

        if !is_authorized {
            client.disconnect();
            runner_task.abort();
            self.mark_session_revoked(uid).await;
            anyhow::bail!("Session for user {uid} is unauthorized/revoked");
        }

        let me_user = client.get_me().await.ok();
        if let Some(ref me) = me_user {
            if let tl::enums::User::User(raw_u) = &me.raw {
                // Cache self peer WITH real access_hash BEFORE `stream_updates` starts so:
                // 1) `UpdatesReceiver` sees `session.peer(PeerId::self_user()).is_some()` and runs `updates.getState()`
                // 2) Saved Messages `peer_ref()` and Premium `.ping` `MentionName` resolve in O(1)!
                let _ = session
                    .cache_peer(PeerInfo::User {
                        id: raw_u.id,
                        auth: raw_u.access_hash.map(PeerAuth::from_hash),
                        bot: Some(raw_u.bot),
                        is_self: Some(true),
                    })
                    .await;
            }
        }
        let my_username = me_user
            .as_ref()
            .and_then(|u| u.username().map(|s| s.to_string()));

        let user_prefixes = self.db.get_prefixes(uid).await.unwrap_or_else(|_| {
            vec![".".into(), "-".into(), "!".into(), "^".into()]
        });
        self.prefixes.insert(uid, user_prefixes);
        self.hot_cache.load_user(&self.db, uid).await;
        self.copy_engine
            .register_media_client(uid, Arc::clone(&session), api_id);
        let _ = self.db.add_active_client(uid).await;

        // Pre-warm grammers MemorySession peer cache (top 60 recent PMs/groups/channels)
        // so commands, `.menu`, `.ping`, `pmwlcm`, and PM filters work instantly after boot!
        let warm_client = client.clone();
        tokio::spawn(async move {
            let mut dialogs = warm_client.iter_dialogs().limit(60);
            while let Ok(Some(_)) = dialogs.next().await {}
        });

        // Live Telegram UpdateStream loop for this userbot client!
        let upd_mgr = self.clone();
        let upd_client = client.clone();
        let upd_cancel = cancel.clone();
        let updates_task = tokio::spawn(async move {
            let mut stream = match upd_client
                .stream_updates(
                    updates,
                    UpdatesConfiguration {
                        catch_up: false,
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(s) => s,
                Err(e) => {
                    error!(user_id = uid, error = %e, "Failed initializing UpdateStream");
                    return;
                }
            };

            loop {
                let next_upd = tokio::select! {
                    _ = upd_cancel.cancelled() => break,
                    res = stream.next() => res,
                };

                let update = match next_upd {
                    Ok(u) => u,
                    Err(e) => {
                        let emsg = e.to_string();
                        if is_fatal_auth_error(&emsg) {
                            warn!(user_id = uid, error = %emsg, "UpdateStream detected revoked/fatal session immediately");
                            upd_mgr.mark_session_revoked(uid).await;
                            upd_mgr.hot_remove_client(uid).await;
                            break;
                        }
                        continue;
                    }
                };

                if let Update::NewMessage(msg_upd) = update {
                    let msg = msg_upd.into_inner();
                    let mgr_ref = upd_mgr.clone();
                    let cli_ref = upd_client.clone();
                    let uname_ref = my_username.clone();
                    tokio::spawn(async move {
                        mgr_ref
                            .handle_new_message(uid, cli_ref, msg, uname_ref)
                            .await;
                    });
                }
            }
        });

        let sup_mgr = self.clone();
        let sup_client = client.clone();
        let sup_cancel = cancel.clone();
        let supervisor_task = tokio::spawn(async move {
            sup_mgr
                .run_client_health_supervisor(uid, sup_client, sup_cancel)
                .await;
        });

        self.clients.insert(
            uid,
            RunningClient {
                user_id: uid,
                api_id,
                client,
                cancel,
                started_at: Instant::now(),
                runner_task,
                updates_task,
                supervisor_task,
            },
        );

        info!(user_id = uid, "Client hot-added with live UpdateStream");
        self.emit_log(format!("[INFO] Client {uid} online"));
        Ok(())
    }

    async fn handle_new_message(
        &self,
        owner_uid: i64,
        client: Client,
        msg: grammers_client::message::Message,
        my_username: Option<String>,
    ) {
        // Real-time zero-grace expiry enforcement: the exact second expiry passes, stop & unload immediately!
        if self.is_user_expired_now(owner_uid, Utc::now()) {
            let mgr_c = self.clone();
            tokio::spawn(async move {
                mgr_c.purge_expired_client(owner_uid).await;
            });
            return;
        }

        if msg.via_bot_id().is_some() {
            return;
        }

        let peer_id = msg.peer_id();
        let is_saved_messages = peer_id == PeerId::self_user()
            || (peer_id.kind() == PeerKind::User && peer_id.bare_id() == Some(owner_uid));
        let sender_uid = msg.sender_id().and_then(|p| {
            if p == PeerId::self_user() {
                Some(owner_uid)
            } else {
                p.bare_id()
            }
        });
        let is_self = msg.outgoing() || is_saved_messages || sender_uid == Some(owner_uid);

        // Check command execution for owner OR authorized SUDO users (O(1) RAM lookup!)
        let is_sudo = if is_self {
            true
        } else if let Some(sid) = sender_uid {
            self.hot_cache.is_sudo(owner_uid, sid)
        } else {
            false
        };

        if is_sudo {
            let prefixes = self.get_prefixes(owner_uid);
            if let Some(cmd) = parse_command(msg.text(), &prefixes, my_username.as_deref()) {
                // Auto-clear AFK only when owner is actually AFK (zero unnecessary DB writes!)
                if is_self && cmd.name != "afk" && self.hot_cache.get_afk(owner_uid).is_some() {
                    self.hot_cache.set_afk(owner_uid, None);
                    let _ = self.db.clear_afk(owner_uid).await;
                }
                let ctx = CommandContext {
                    mgr: self,
                    client: &client,
                    user_id: owner_uid,
                    msg: &msg,
                    cmd,
                };
                dispatch_command(ctx).await;
                return;
            }
        }

        // If owner sent a normal message -> check *anim trigger & auto-clear AFK only if cached AFK
        if is_self {
            if self.hot_cache.get_afk(owner_uid).is_some() {
                self.hot_cache.set_afk(owner_uid, None);
                let _ = self.db.clear_afk(owner_uid).await;
            }
            let _ = fun_anim::handle_custom_anim_trigger(self, owner_uid, &msg).await;
            return;
        }

        // Incoming message from someone else -> AutoReact, Logger/Spy, AFK auto-reply, PM Welcome, PM Permit guard, & Filter triggers
        autoreact::handle_incoming_autoreact(self, &client, owner_uid, &msg).await;
        social_games::handle_incoming_logger(self, &client, owner_uid, &msg).await;
        afk_pm::handle_incoming_pm_welcome(self, &client, owner_uid, &msg).await;
        afk_pm::handle_incoming_afk_and_pm(self, &client, owner_uid, &msg).await;
        notes_filters::handle_incoming_filters(self, &client, owner_uid, &msg).await;
    }

    pub async fn hot_remove_client(&self, user_id: i64) {
        if let Some((_, running)) = self.clients.remove(&user_id) {
            running.shutdown();
            self.copy_engine.unregister_media_client(user_id).await;
            self.prefixes.remove(&user_id);
            self.expiry_cache.remove(&user_id);
            self.hot_cache.remove_user(user_id);
            self.inline_bot_peers.remove(&user_id);
            self.recent_inline_peers.retain(|k, _| k.0 != user_id);
            self.pm_warn_msg_ids.retain(|k, _| k.0 != user_id);
            self.guard.cancel_gcast(user_id);
            let tag_keys: Vec<(i64, i64)> = self
                .tagall_tokens
                .iter()
                .filter(|e| e.key().0 == user_id)
                .map(|e| *e.key())
                .collect();
            for k in tag_keys {
                if let Some((_, tok)) = self.tagall_tokens.remove(&k) {
                    tok.cancel();
                }
            }
            info!(user_id, "Client hot-removed cleanly");
            self.emit_log(format!("[INFO] Client {user_id} stopped"));
        }
    }

    /// Real Admin Dashboard Gcast across all online userbots!
    pub async fn broadcast_all_clients(&self, text: String) {
        self.broadcast_all_clients_tracked(text, Arc::new(|_, _| {})).await;
    }

    /// Run Gcast across all online userbots while invoking `on_client_done(done_groups, failed_groups)`
    /// as each client finishes, returning total online clients dispatched.
    pub async fn broadcast_all_clients_tracked(
        &self,
        text: String,
        on_client_done: Arc<dyn Fn(usize, usize) + Send + Sync>,
    ) -> usize {
        let active: Vec<(i64, Client, CancellationToken)> = self
            .clients
            .iter()
            .map(|e| (e.user_id, e.client.clone(), e.cancel.clone()))
            .collect();
        let total = active.len();

        for (uid, client, cancel) in active {
            let db = self.db.clone();
            let global_bl = self.config.blacklist_chat.clone();
            let txt = text.clone();
            let cb = Arc::clone(&on_client_done);
            tokio::spawn(async move {
                let user_bl: HashSet<i64> = db
                    .get_gcast_blacklist(uid)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                let (done, failed) =
                    gcast::run_gcast_for_client(&client, &txt, None, &global_bl, &user_bl, &cancel)
                        .await;
                info!(user_id = uid, done, failed, "Dashboard worker broadcast finished");
                cb(done, failed);
            });
        }
        total
    }

    pub async fn shutdown_all(&self) {
        let uids: Vec<i64> = self.clients.iter().map(|e| *e.key()).collect();
        info!(count = uids.len(), "Gracefully disconnecting all userbot clients");
        for uid in uids {
            self.hot_remove_client(uid).await;
        }
    }

    async fn run_client_health_supervisor(
        &self,
        user_id: i64,
        client: Client,
        cancel: CancellationToken,
    ) {
        let mut interval = tokio::time::interval(Duration::from_secs(120));
        interval.tick().await;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = interval.tick() => {
                    // Refresh expiry from MongoDB so external DB edits take effect cleanly
                    if !self.config.is_admin(user_id) {
                        if let Ok(exp) = self.db.get_date_end(user_id).await {
                            self.set_expiry_cache(user_id, exp);
                            if is_subscription_expired(exp, Utc::now()) {
                                warn!(user_id, "Health check detected expired subscription — unloading");
                                self.purge_expired_client(user_id).await;
                                break;
                            }
                        }
                    }

                    match tokio::time::timeout(Duration::from_secs(15), client.is_authorized()).await {
                        Ok(Ok(true)) => {}
                        Ok(Ok(false)) => {
                            warn!(user_id, "Health check detected revoked session");
                            self.mark_session_revoked(user_id).await;
                            self.hot_remove_client(user_id).await;
                            break;
                        }
                        Ok(Err(e)) => {
                            let msg = e.to_string();
                            if is_fatal_auth_error(&msg) {
                                warn!(user_id, error = %msg, "Health check fatal auth error — cleaning up");
                                self.mark_session_revoked(user_id).await;
                                self.hot_remove_client(user_id).await;
                                break;
                            }
                            warn!(user_id, error = %msg, "Transient health check error");
                        }
                        Err(_) => {
                            warn!(user_id, "Health check timed out");
                        }
                    }
                }
            }
        }
    }

    async fn mark_session_revoked(&self, user_id: i64) {
        let _ = self.db.remove_ubot(user_id).await;
        let _ = self.db.remove_active_client(user_id).await;
        let _ = self.db.add_revoked(user_id).await;

        // Only re-open `/buatbot` (`prem`) if the user still has active remaining time (or is admin)!
        let still_active = if self.config.is_admin(user_id) {
            true
        } else {
            let exp = self.db.get_date_end(user_id).await.ok().flatten();
            !is_subscription_expired(exp, Utc::now())
        };
        if still_active {
            let _ = self.db.add_prem(user_id).await;
        } else {
            let _ = self.db.remove_prem(user_id).await;
        }

        self.emit_log(format!(
            "[WARN] Session revoked & cleaned up for user {user_id} (re-deploy allowed: {still_active})"
        ));
    }
}

/// Extract bare positive peer ID from either Bot API signed ID (`-100123456`, `-12345`, `12345`)
/// or MTProto inline_message_id signed peer ID (`-123456`, `12345`).
pub fn bare_id_from_chat_id(chat_id: i64) -> i64 {
    if chat_id < -1_000_000_000_000 {
        -chat_id - 1_000_000_000_000
    } else {
        chat_id.abs()
    }
}

/// Unpack a Telegram Bot API `inline_message_id` (URL-safe base64) into `(raw_chat_id, message_id)`.
/// Supports BOTH:
/// - 20-byte `InputBotInlineMessageID` (`<iiiq`: dc_id, msg_id, chat_id, access_hash — exact v1 `unpackInlineMessage`)
/// - 24-byte `InputBotInlineMessageID64` (`<iqiq`: dc_id, owner_id/chat_id, msg_id, access_hash — modern 64-bit IDs)
pub fn unpack_inline_message_id(inline_msg_id: &str) -> Option<(i64, i32)> {
    use base64::Engine;
    let trimmed = inline_msg_id.trim().trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .ok()?;
    match bytes.len() {
        20 => {
            let msg_id = i32::from_le_bytes(bytes[4..8].try_into().ok()?);
            let chat_id = i32::from_le_bytes(bytes[8..12].try_into().ok()?) as i64;
            if msg_id > 0 {
                Some((chat_id, msg_id))
            } else {
                None
            }
        }
        24 => {
            let chat_id = i64::from_le_bytes(bytes[4..12].try_into().ok()?);
            let msg_id = i32::from_le_bytes(bytes[12..16].try_into().ok()?);
            if msg_id > 0 {
                Some((chat_id, msg_id))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Detect fatal MTProto authorization errors indicating the user terminated/revoked the session.
pub fn is_fatal_auth_error(err_msg: &str) -> bool {
    let upper = err_msg.to_ascii_uppercase();
    upper.contains("AUTH_KEY")
        || upper.contains("SESSION_REVOKED")
        || upper.contains("SESSION_EXPIRED")
        || upper.contains("USER_DEACTIVATED")
}

/// Pure subscription expiry rule for non-admin users:
/// - `None` (no `date_id` in MongoDB) => EXPIRED (prevents free-forever loophole)
/// - `Some(exp)` where `now >= exp`   => EXPIRED
/// - `Some(exp)` where `now < exp`    => ACTIVE
pub fn is_subscription_expired(expiry: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    match expiry {
        None => true,
        Some(exp) => now >= exp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    #[test]
    fn subscription_expiry_rule_blocks_missing_and_past_dates() {
        let now = Utc::now();
        assert!(is_subscription_expired(None, now));
        assert!(is_subscription_expired(Some(now), now));
        assert!(is_subscription_expired(
            Some(now - ChronoDuration::seconds(1)),
            now
        ));
        assert!(!is_subscription_expired(
            Some(now + ChronoDuration::seconds(1)),
            now
        ));
    }

    #[test]
    fn detects_all_fatal_telegram_auth_errors() {
        assert!(is_fatal_auth_error("RPC error 401: SESSION_REVOKED"));
        assert!(is_fatal_auth_error("AUTH_KEY_UNREGISTERED"));
        assert!(is_fatal_auth_error("AUTH_KEY_DUPLICATED"));
        assert!(is_fatal_auth_error("401 USER_DEACTIVATED_BAN"));
        assert!(is_fatal_auth_error("SESSION_EXPIRED"));
        assert!(!is_fatal_auth_error("FLOOD_WAIT_30"));
        assert!(!is_fatal_auth_error("connection reset by peer"));
    }

    #[test]
    fn unpacks_both_20_and_24_byte_telegram_inline_message_ids() {
        use base64::Engine;

        // 20-byte InputBotInlineMessageID: dc=5, msg_id=4321, chat_id=-123456789, access_hash=999
        let mut raw20 = Vec::with_capacity(20);
        raw20.extend_from_slice(&5_i32.to_le_bytes());
        raw20.extend_from_slice(&4321_i32.to_le_bytes());
        raw20.extend_from_slice(&(-123456789_i32).to_le_bytes());
        raw20.extend_from_slice(&999_i64.to_le_bytes());
        let enc20 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&raw20);
        assert_eq!(unpack_inline_message_id(&enc20), Some((-123456789, 4321)));

        // 24-byte InputBotInlineMessageID64: dc=5, owner_id=6123456789, msg_id=888, access_hash=777
        let mut raw24 = Vec::with_capacity(24);
        raw24.extend_from_slice(&5_i32.to_le_bytes());
        raw24.extend_from_slice(&6123456789_i64.to_le_bytes());
        raw24.extend_from_slice(&888_i32.to_le_bytes());
        raw24.extend_from_slice(&777_i64.to_le_bytes());
        let enc24 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&raw24);
        assert_eq!(unpack_inline_message_id(&enc24), Some((6123456789, 888)));

        assert_eq!(bare_id_from_chat_id(-1001234567890), 1234567890);
        assert_eq!(bare_id_from_chat_id(-1234567890), 1234567890);
        assert_eq!(bare_id_from_chat_id(555123), 555123);
    }
}

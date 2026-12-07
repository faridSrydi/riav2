use chrono::{NaiveDate, Utc};
use chrono_tz::Asia::Jakarta;
use cilik_db::{AfkState, AppDatabase, NoteEntry};
use dashmap::DashMap;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// Per-userbot hot-path state cached in RAM (`O(1)` lookup on every incoming Telegram update).
/// Eliminates ~99% of MongoDB round-trips when 200-500+ userbots process group messages simultaneously.
#[derive(Debug, Clone)]
pub struct UserHotState {
    pub sudo_users: HashSet<i64>,
    pub afk: Option<AfkState>,
    pub pmpermit_enabled: bool,
    pub pm_welcome_enabled: bool,
    pub pm_approved: HashSet<i64>,
    pub filters: HashMap<String, NoteEntry>,
    pub autoreacts: HashMap<String, String>,
    pub anim_names: HashSet<String>,
    pub logs_enabled: bool,
    pub spy_enabled: bool,
    pub plan: String,
}

impl Default for UserHotState {
    fn default() -> Self {
        Self {
            sudo_users: HashSet::new(),
            afk: None,
            pmpermit_enabled: false,
            pm_welcome_enabled: false,
            pm_approved: HashSet::new(),
            filters: HashMap::new(),
            autoreacts: HashMap::new(),
            anim_names: HashSet::new(),
            logs_enabled: false,
            spy_enabled: false,
            plan: "join".to_string(),
        }
    }
}

/// Write-through in-memory cache for all passive update listeners & SUDO checks.
#[derive(Clone, Default)]
pub struct ClientHotCache {
    users: Arc<DashMap<i64, UserHotState>>,
}

impl ClientHotCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hydrate a user's full hot-path state once on client boot (`tokio::join!` parallel fetch).
    pub async fn load_user(&self, db: &AppDatabase, user_id: i64) {
        let (sudo, afk, pmpermit, pmwelcome, filters, autoreacts, anims, logs, spy, plan) = tokio::join!(
            db.get_sudo_users(user_id),
            db.get_afk(user_id),
            db.is_pmpermit_enabled(user_id),
            db.is_pm_welcome_enabled(user_id),
            db.get_all_rich_filters(user_id),
            db.get_all_autoreacts(user_id),
            db.get_all_animations(user_id),
            db.get_user_logs(user_id),
            db.get_spy_mode(user_id),
            db.get_plan(user_id),
        );

        let state = UserHotState {
            sudo_users: sudo.unwrap_or_default().into_iter().collect(),
            afk: afk.ok().flatten(),
            pmpermit_enabled: pmpermit.unwrap_or(false),
            pm_welcome_enabled: pmwelcome.unwrap_or(false),
            pm_approved: HashSet::new(), // lazily populated per peer on first PM check
            filters: filters.unwrap_or_default(),
            autoreacts: autoreacts.unwrap_or_default(),
            anim_names: anims
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
            logs_enabled: logs.map(|s| s == "on").unwrap_or(false),
            spy_enabled: spy.map(|s| s == "on").unwrap_or(false),
            plan: plan.unwrap_or_else(|_| "join".to_string()),
        };
        self.users.insert(user_id, state);
    }

    pub fn remove_user(&self, user_id: i64) {
        self.users.remove(&user_id);
    }

    pub fn is_sudo(&self, owner_uid: i64, sender_uid: i64) -> bool {
        self.users
            .get(&owner_uid)
            .map(|s| s.sudo_users.contains(&sender_uid))
            .unwrap_or(false)
    }

    pub fn add_sudo(&self, owner_uid: i64, sudo_uid: i64) {
        self.users
            .entry(owner_uid)
            .or_default()
            .sudo_users
            .insert(sudo_uid);
    }

    pub fn remove_sudo(&self, owner_uid: i64, sudo_uid: i64) {
        if let Some(mut s) = self.users.get_mut(&owner_uid) {
            s.sudo_users.remove(&sudo_uid);
        }
    }

    pub fn get_afk(&self, owner_uid: i64) -> Option<AfkState> {
        self.users.get(&owner_uid).and_then(|s| s.afk.clone())
    }

    pub fn set_afk(&self, owner_uid: i64, state: Option<AfkState>) {
        self.users.entry(owner_uid).or_default().afk = state;
    }

    pub fn is_pmpermit_enabled(&self, owner_uid: i64) -> bool {
        self.users
            .get(&owner_uid)
            .map(|s| s.pmpermit_enabled)
            .unwrap_or(false)
    }

    pub fn set_pmpermit_enabled(&self, owner_uid: i64, enabled: bool) {
        self.users.entry(owner_uid).or_default().pmpermit_enabled = enabled;
    }

    pub fn is_pm_welcome_enabled(&self, owner_uid: i64) -> bool {
        self.users
            .get(&owner_uid)
            .map(|s| s.pm_welcome_enabled)
            .unwrap_or(false)
    }

    pub fn set_pm_welcome_enabled(&self, owner_uid: i64, enabled: bool) {
        self.users.entry(owner_uid).or_default().pm_welcome_enabled = enabled;
    }

    pub fn is_pm_approved_cached(&self, owner_uid: i64, peer_uid: i64) -> bool {
        self.users
            .get(&owner_uid)
            .map(|s| s.pm_approved.contains(&peer_uid))
            .unwrap_or(false)
    }

    pub fn set_pm_approved(&self, owner_uid: i64, peer_uid: i64, approved: bool) {
        let mut entry = self.users.entry(owner_uid).or_default();
        if approved {
            entry.pm_approved.insert(peer_uid);
        } else {
            entry.pm_approved.remove(&peer_uid);
        }
    }

    pub fn match_filter(&self, owner_uid: i64, text_lower: &str) -> Option<String> {
        self.match_rich_filter(owner_uid, text_lower)
            .map(|(_, entry)| entry.content)
    }

    pub fn match_rich_filter(&self, owner_uid: i64, text_lower: &str) -> Option<(String, NoteEntry)> {
        let entry = self.users.get(&owner_uid)?;
        if entry.filters.is_empty() {
            return None;
        }
        for (trigger, note) in &entry.filters {
            if text_lower == trigger || text_lower.split_whitespace().any(|w| w == trigger) {
                return Some((trigger.clone(), note.clone()));
            }
        }
        None
    }

    pub fn set_filter(&self, owner_uid: i64, trigger: String, reply: String) {
        self.set_rich_filter(
            owner_uid,
            trigger,
            NoteEntry {
                content: reply,
                ..Default::default()
            },
        );
    }

    pub fn set_rich_filter(&self, owner_uid: i64, trigger: String, entry: NoteEntry) {
        self.users
            .entry(owner_uid)
            .or_default()
            .filters
            .insert(trigger.to_ascii_lowercase(), entry);
    }

    pub fn remove_filter(&self, owner_uid: i64, trigger: &str) {
        if let Some(mut s) = self.users.get_mut(&owner_uid) {
            s.filters.remove(&trigger.to_ascii_lowercase());
        }
    }

    pub fn clear_filters(&self, owner_uid: i64) {
        if let Some(mut s) = self.users.get_mut(&owner_uid) {
            s.filters.clear();
        }
    }

    pub fn match_autoreact(
        &self,
        owner_uid: i64,
        sender_uid: Option<&str>,
        sender_uname: Option<&str>,
        chat_id: &str,
    ) -> Option<String> {
        let entry = self.users.get(&owner_uid)?;
        if entry.autoreacts.is_empty() {
            return None;
        }
        sender_uid
            .and_then(|k| entry.autoreacts.get(k))
            .or_else(|| sender_uname.and_then(|k| entry.autoreacts.get(k)))
            .or_else(|| entry.autoreacts.get(chat_id))
            .cloned()
    }

    pub fn set_autoreact(&self, owner_uid: i64, target: String, emojis: String) {
        self.users
            .entry(owner_uid)
            .or_default()
            .autoreacts
            .insert(target, emojis);
    }

    pub fn remove_autoreact(&self, owner_uid: i64, target: &str) {
        if let Some(mut s) = self.users.get_mut(&owner_uid) {
            s.autoreacts.remove(target);
        }
    }

    pub fn logs_and_spy_flags(&self, owner_uid: i64) -> (bool, bool) {
        self.users
            .get(&owner_uid)
            .map(|s| (s.logs_enabled, s.spy_enabled))
            .unwrap_or((false, false))
    }

    pub fn set_logs_enabled(&self, owner_uid: i64, enabled: bool) {
        self.users.entry(owner_uid).or_default().logs_enabled = enabled;
    }

    pub fn set_spy_enabled(&self, owner_uid: i64, enabled: bool) {
        self.users.entry(owner_uid).or_default().spy_enabled = enabled;
    }

    pub fn get_plan(&self, owner_uid: i64) -> String {
        self.users
            .get(&owner_uid)
            .map(|s| s.plan.clone())
            .unwrap_or_else(|| "small".to_string())
    }

    pub fn set_plan(&self, owner_uid: i64, plan: String) {
        self.users.entry(owner_uid).or_default().plan = plan;
    }

    pub fn has_anim_name(&self, owner_uid: i64, name: &str) -> bool {
        self.users
            .get(&owner_uid)
            .map(|s| s.anim_names.contains(&name.to_ascii_lowercase()))
            .unwrap_or(false)
    }

    pub fn add_anim_name(&self, owner_uid: i64, name: &str) {
        self.users
            .entry(owner_uid)
            .or_default()
            .anim_names
            .insert(name.to_ascii_lowercase());
    }

    pub fn remove_anim_name(&self, owner_uid: i64, name: &str) {
        if let Some(mut s) = self.users.get_mut(&owner_uid) {
            s.anim_names.remove(&name.to_ascii_lowercase());
        }
    }
}

/// Global multi-tenant resource protection:
/// 1. `ffmpeg` concurrency semaphore (prevents CPU starvation on 2-vCPU VPS)
/// 2. Single-flight cancellable `.gcast` lock per user (prevents accidental parallel spam floods)
/// 3. Daily API quota per user & plan (protects shared AI/Downloader/OCR/RMBG quotas)
#[derive(Clone)]
pub struct ResourceGuard {
    ffmpeg_sem: Arc<Semaphore>,
    active_gcasts: Arc<DashMap<i64, CancellationToken>>,
    daily_quotas: Arc<DashMap<i64, (NaiveDate, u32)>>,
    quota_small: u32,
    quota_pro: u32,
}

pub struct GcastLease {
    user_id: i64,
    cancel: CancellationToken,
    map: Arc<DashMap<i64, CancellationToken>>,
}

impl GcastLease {
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

impl Drop for GcastLease {
    fn drop(&mut self) {
        self.map.remove(&self.user_id);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum QuotaDecision {
    Allowed { used: u32, limit: u32 },
    Exceeded { limit: u32 },
}

impl ResourceGuard {
    pub fn new(ffmpeg_max_concurrent: usize, quota_small: u32, quota_pro: u32) -> Self {
        Self {
            ffmpeg_sem: Arc::new(Semaphore::new(ffmpeg_max_concurrent.max(1))),
            active_gcasts: Arc::new(DashMap::new()),
            daily_quotas: Arc::new(DashMap::new()),
            quota_small: quota_small.max(1),
            quota_pro: quota_pro.max(1),
        }
    }

    /// Acquire one global `ffmpeg` execution slot (RAII permit released automatically on drop).
    pub async fn acquire_ffmpeg(&self) -> anyhow::Result<OwnedSemaphorePermit> {
        self.ffmpeg_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| anyhow::anyhow!("ffmpeg semaphore closed"))
    }

    /// Atomically acquire exclusive `.gcast` lease for `user_id`. Returns `None` if a gcast is already running.
    pub fn try_acquire_gcast(&self, user_id: i64) -> Option<GcastLease> {
        use dashmap::mapref::entry::Entry;
        match self.active_gcasts.entry(user_id) {
            Entry::Occupied(_) => None,
            Entry::Vacant(v) => {
                let cancel = CancellationToken::new();
                v.insert(cancel.clone());
                Some(GcastLease {
                    user_id,
                    cancel,
                    map: Arc::clone(&self.active_gcasts),
                })
            }
        }
    }

    /// Cancel an active `.gcast` for `user_id` if running.
    pub fn cancel_gcast(&self, user_id: i64) -> bool {
        if let Some(tok) = self.active_gcasts.get(&user_id) {
            tok.cancel();
            true
        } else {
            false
        }
    }

    /// Check and consume 1 unit of daily external API quota (resets daily at 00:00 WIB).
    pub fn consume_daily_quota(
        &self,
        user_id: i64,
        plan: &str,
        is_admin: bool,
    ) -> QuotaDecision {
        let today = Utc::now().with_timezone(&Jakarta).date_naive();
        self.consume_daily_quota_on_date(user_id, plan, is_admin, today)
    }

    pub fn consume_daily_quota_on_date(
        &self,
        user_id: i64,
        plan: &str,
        is_admin: bool,
        today: NaiveDate,
    ) -> QuotaDecision {
        if is_admin {
            return QuotaDecision::Allowed {
                used: 0,
                limit: u32::MAX,
            };
        }
        let limit = if plan.to_ascii_lowercase().contains("pro") {
            self.quota_pro
        } else {
            self.quota_small
        };

        let mut entry = self.daily_quotas.entry(user_id).or_insert((today, 0));
        if entry.0 != today {
            *entry = (today, 0);
        }
        if entry.1 >= limit {
            return QuotaDecision::Exceeded { limit };
        }
        entry.1 += 1;
        QuotaDecision::Allowed {
            used: entry.1,
            limit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_daily_quota_and_resets_next_day() {
        let guard = ResourceGuard::new(2, 2, 5);
        let day1 = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let day2 = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();

        assert_eq!(
            guard.consume_daily_quota_on_date(1001, "small", false, day1),
            QuotaDecision::Allowed { used: 1, limit: 2 }
        );
        assert_eq!(
            guard.consume_daily_quota_on_date(1001, "small", false, day1),
            QuotaDecision::Allowed { used: 2, limit: 2 }
        );
        assert_eq!(
            guard.consume_daily_quota_on_date(1001, "small", false, day1),
            QuotaDecision::Exceeded { limit: 2 }
        );
        // Next day resets cleanly
        assert_eq!(
            guard.consume_daily_quota_on_date(1001, "small", false, day2),
            QuotaDecision::Allowed { used: 1, limit: 2 }
        );
        // Admin is never limited
        assert_eq!(
            guard.consume_daily_quota_on_date(9999, "small", true, day1),
            QuotaDecision::Allowed {
                used: 0,
                limit: u32::MAX
            }
        );
    }

    #[test]
    fn gcast_raii_lease_blocks_parallel_and_releases_on_drop() {
        let guard = ResourceGuard::new(2, 10, 50);
        let lease1 = guard.try_acquire_gcast(42).unwrap();
        let tok = lease1.cancel_token();
        assert!(!tok.is_cancelled());
        assert!(guard.try_acquire_gcast(42).is_none());
        assert!(guard.cancel_gcast(42));
        assert!(tok.is_cancelled());
        drop(lease1);
        assert!(guard.try_acquire_gcast(42).is_some());
    }

    #[test]
    fn hot_cache_tracks_custom_anim_names_in_ram() {
        let cache = ClientHotCache::new();
        assert!(!cache.has_anim_name(7, "boom"));
        cache.add_anim_name(7, "Boom");
        assert!(cache.has_anim_name(7, "boom"));
        cache.remove_anim_name(7, "BOOM");
        assert!(!cache.has_anim_name(7, "boom"));
    }

    #[test]
    fn hot_cache_matches_filters_and_autoreact_in_ram() {
        let cache = ClientHotCache::new();
        cache.set_filter(10, "halo".into(), "Hai juga!".into());
        assert_eq!(
            cache.match_filter(10, "halo semua"),
            Some("Hai juga!".to_string())
        );
        assert_eq!(cache.match_filter(10, "bye"), None);

        cache.set_autoreact(10, "budi".into(), "🔥".into());
        assert_eq!(
            cache.match_autoreact(10, None, Some("budi"), "-1001"),
            Some("🔥".to_string())
        );
    }
}

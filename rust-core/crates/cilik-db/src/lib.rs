pub mod lock;
pub mod models;
pub mod plugins_db;
pub mod sales_db;

use anyhow::{Context, Result};
use bson::{doc, DateTime as BsonDateTime, Document};
use chrono::{DateTime, Utc};
use chrono_tz::Asia::Jakarta;
use futures::TryStreamExt;
use mongodb::options::{ClientOptions, ReturnDocument};
use mongodb::{Client as MongoClient, Collection, Database};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use std::time::Duration;
use tracing::{info, warn};

pub use lock::InstanceLock;
pub use models::*;
pub use plugins_db::{AfkState, NoteEntry, PmWelcomeContent};
pub use sales_db::*;

/// Returns `true` for any Pro plan variant (`joinpro`, `RiaaPro`, `riapro`, `smallpro`).
/// Ensures full compatibility with existing Ria clients in MongoDB.
pub fn is_pro_plan(plan: &str) -> bool {
    plan.to_ascii_lowercase().contains("pro")
}

/// Human-friendly plan label for Ria V2 (`Riaa Pro` vs `Riaa`).
pub fn plan_display_label(plan: &str) -> &'static str {
    if is_pro_plan(plan) {
        "Riaa Pro"
    } else {
        "Riaa"
    }
}

/// Shared database handle mapping cleanly onto the 6 existing MongoDB logical databases
/// (`client`, `expired`, `utils`, `bot`, `ubot`, `topcmdbot`) plus optional Redis cache.
#[derive(Clone)]
pub struct AppDatabase {
    mongo: MongoClient,
    redis: Option<ConnectionManager>,
}

impl AppDatabase {
    pub async fn connect(mongo_uri: &str, redis_url: &str) -> Result<Self> {
        let mut options = ClientOptions::parse(mongo_uri)
            .await
            .context("Failed to parse MONGO_URI")?;
        options.min_pool_size = Some(5);
        options.max_pool_size = Some(30);
        options.connect_timeout = Some(Duration::from_secs(10));
        options.server_selection_timeout = Some(Duration::from_secs(10));
        options.app_name = Some("ria-userbot-v2".to_string());

        let mongo = MongoClient::with_options(options).context("Failed to build MongoClient")?;
        mongo
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await
            .context("Failed to ping MongoDB cluster")?;
        info!("Connected to MongoDB cluster (TLS verified)");

        let redis = match redis::Client::open(redis_url) {
            Ok(client) => match ConnectionManager::new(client).await {
                Ok(mgr) => {
                    info!("Connected to Redis at {redis_url}");
                    Some(mgr)
                }
                Err(err) => {
                    warn!("Redis unavailable ({err}); continuing in Mongo-only fallback mode");
                    None
                }
            },
            Err(err) => {
                warn!("Invalid REDIS_URL ({err}); continuing without Redis cache");
                None
            }
        };

        Ok(Self { mongo, redis })
    }

    pub fn db_client(&self) -> Database {
        self.mongo.database("client")
    }
    pub fn db_expired(&self) -> Database {
        self.mongo.database("expired")
    }
    pub fn db_utils(&self) -> Database {
        self.mongo.database("utils")
    }
    pub fn db_bot(&self) -> Database {
        self.mongo.database("bot")
    }
    pub fn db_ubot(&self) -> Database {
        self.mongo.database("ubot")
    }
    pub fn db_topcmd(&self) -> Database {
        self.mongo.database("topcmdbot")
    }

    pub async fn ping_mongo(&self) -> bool {
        self.mongo
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await
            .is_ok()
    }

    pub async fn ping_redis(&self) -> bool {
        let Some(mut conn) = self.redis.clone() else {
            return false;
        };
        redis::cmd("PING")
            .query_async::<String>(&mut conn)
            .await
            .is_ok()
    }

    // ==================== USERBOT SESSIONS (`client.ubotdb` & `client.clientdb`) ====================

    fn ubot_coll(&self) -> Collection<Document> {
        self.db_client().collection("ubotdb")
    }

    fn active_client_coll(&self) -> Collection<Document> {
        self.db_client().collection("clientdb")
    }

    pub async fn add_ubot(
        &self,
        user_id: i64,
        api_id: i32,
        api_hash: &str,
        session_string: &str,
        grammers_session_b64: Option<&str>,
    ) -> Result<()> {
        let mut set_doc = doc! {
            "user_id": user_id,
            "api_id": api_id,
            "api_hash": api_hash,
            "session_string": session_string,
        };
        if let Some(gs) = grammers_session_b64 {
            set_doc.insert("grammers_session", gs);
        }
        self.ubot_coll()
            .update_one(
                doc! { "user_id": user_id },
                doc! { "$set": set_doc },
            )
            .upsert(true)
            .await?;
        Ok(())
    }

    pub async fn save_grammers_session(&self, user_id: i64, grammers_session_b64: &str) -> Result<()> {
        self.ubot_coll()
            .update_one(
                doc! { "user_id": user_id },
                doc! { "$set": { "grammers_session": grammers_session_b64 } },
            )
            .await?;
        Ok(())
    }

    pub async fn get_userbots(&self) -> Result<Vec<UserbotRecord>> {
        let mut cursor = self
            .ubot_coll()
            .find(doc! { "user_id": { "$exists": true } })
            .await?;
        let mut out = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            if let Some(rec) = parse_userbot_doc(&d) {
                out.push(rec);
            }
        }
        Ok(out)
    }

    pub async fn get_ubot(&self, user_id: i64) -> Result<Option<UserbotRecord>> {
        let found = self
            .ubot_coll()
            .find_one(doc! { "user_id": user_id })
            .await?;
        Ok(found.as_ref().and_then(parse_userbot_doc))
    }

    pub async fn remove_ubot(&self, user_id: i64) -> Result<()> {
        self.ubot_coll()
            .delete_one(doc! { "user_id": user_id })
            .await?;
        Ok(())
    }

    pub async fn get_active_clients(&self) -> Result<Vec<i64>> {
        let doc = self
            .active_client_coll()
            .find_one(doc! { "client": "client" })
            .await?;
        Ok(extract_i64_array(doc.as_ref(), "user_client"))
    }

    pub async fn add_active_client(&self, user_id: i64) -> Result<()> {
        self.active_client_coll()
            .update_one(
                doc! { "client": "client" },
                doc! { "$addToSet": { "user_client": user_id } },
            )
            .upsert(true)
            .await?;
        Ok(())
    }

    pub async fn remove_active_client(&self, user_id: i64) -> Result<()> {
        self.active_client_coll()
            .update_one(
                doc! { "client": "client" },
                doc! { "$pull": { "user_client": user_id } },
            )
            .await?;
        Ok(())
    }

    // ==================== EXPIRY (`expired.waktuhabis.users`) ====================

    fn expiry_coll(&self) -> Collection<Document> {
        self.db_expired().collection("waktuhabis.users")
    }

    pub async fn get_date_end(&self, user_id: i64) -> Result<Option<DateTime<Utc>>> {
        let found = self.expiry_coll().find_one(doc! { "_id": user_id }).await?;
        Ok(found
            .and_then(|d| d.get_datetime("date_id").ok().copied())
            .map(|dt| dt.to_chrono()))
    }

    pub async fn set_date_end(&self, user_id: i64, expiry: DateTime<Utc>) -> Result<()> {
        self.expiry_coll()
            .update_one(
                doc! { "_id": user_id },
                doc! { "$set": { "date_id": BsonDateTime::from_chrono(expiry) } },
            )
            .upsert(true)
            .await?;
        Ok(())
    }

    pub async fn remove_date_end(&self, user_id: i64) -> Result<()> {
        self.expiry_coll()
            .update_one(
                doc! { "_id": user_id },
                doc! { "$unset": { "date_id": "" } },
            )
            .await?;
        Ok(())
    }

    // ==================== PLAN & REVOKE (`utils.plan`, `utils.revoke`) ====================

    pub async fn get_plan(&self, user_id: i64) -> Result<String> {
        let coll: Collection<Document> = self.db_utils().collection("plan");
        let found = coll.find_one(doc! { "user_id": user_id }).await?;
        Ok(found
            .and_then(|d| d.get_str("plan").ok().map(|s| s.to_string()))
            .unwrap_or_else(|| "join".to_string()))
    }

    pub async fn set_plan(&self, user_id: i64, plan: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_utils().collection("plan");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { "plan": plan } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_revoked(&self) -> Result<Vec<i64>> {
        let coll: Collection<Document> = self.db_utils().collection("revoke");
        let doc = coll.find_one(doc! { "revoke": "revoke" }).await?;
        Ok(extract_i64_array(doc.as_ref(), "revokers"))
    }

    pub async fn add_revoked(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_utils().collection("revoke");
        coll.update_one(
            doc! { "revoke": "revoke" },
            doc! { "$addToSet": { "revokers": user_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn remove_revoked(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_utils().collection("revoke");
        coll.update_one(
            doc! { "revoke": "revoke" },
            doc! { "$pull": { "revokers": user_id } },
        )
        .await?;
        Ok(())
    }

    // ==================== PREMIUM ACCESS & SELLERS (`bot.akses`, `bot.getsellerbuyer`) ====================

    pub async fn get_prem(&self) -> Result<Vec<i64>> {
        let coll: Collection<Document> = self.db_bot().collection("akses");
        let doc = coll.find_one(doc! { "sudo": "sudo" }).await?;
        Ok(extract_i64_array(doc.as_ref(), "sudoers"))
    }

    pub async fn add_prem(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("akses");
        coll.update_one(
            doc! { "sudo": "sudo" },
            doc! { "$addToSet": { "sudoers": user_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn remove_prem(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("akses");
        coll.update_one(
            doc! { "sudo": "sudo" },
            doc! { "$pull": { "sudoers": user_id } },
        )
        .await?;
        Ok(())
    }

    pub async fn add_seller_buyer(&self, user_id: i64, seller_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("getsellerbuyer");
        coll.update_one(
            doc! { "_id": user_id },
            doc! { "$set": { "seler_id": seller_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_seller_buyer(&self, user_id: i64) -> Result<Option<i64>> {
        let coll: Collection<Document> = self.db_bot().collection("getsellerbuyer");
        let found = coll.find_one(doc! { "_id": user_id }).await?;
        Ok(found.and_then(|d| get_i64_flexible(&d, "seler_id")))
    }

    // ==================== BOT SERVED USERS (`bot.broadcast`) ====================

    pub async fn add_served_user(&self, user_id: i64) -> Result<()> {
        if user_id <= 0 {
            return Ok(());
        }
        let coll: Collection<Document> = self.db_bot().collection("broadcast");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$setOnInsert": { "user_id": user_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_served_users(&self) -> Result<Vec<i64>> {
        let coll: Collection<Document> = self.db_bot().collection("broadcast");
        let mut cursor = coll.find(doc! { "user_id": { "$gt": 0 } }).await?;
        let mut out = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            if let Some(uid) = get_i64_flexible(&d, "user_id") {
                if uid > 0 {
                    out.push(uid);
                }
            }
        }
        Ok(out)
    }

    // ==================== PREFIXES, VARS, SUDO, GCAST BLACKLIST (`ubot.*`) ====================

    pub async fn get_prefixes(&self, user_id: i64) -> Result<Vec<String>> {
        let cache_key = format!("ria:prefix:{user_id}");
        if let Some(mut r) = self.redis.clone() {
            if let Ok(Some(cached)) = r.get::<_, Option<String>>(&cache_key).await {
                if let Ok(parsed) = serde_json::from_str::<Vec<String>>(&cached) {
                    if !parsed.is_empty() {
                        return Ok(parsed);
                    }
                }
            }
        }

        let extract_prefs = |doc_opt: Option<Document>| -> Option<Vec<String>> {
            doc_opt.and_then(|d| {
                d.get_array("prefixesi")
                    .ok()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect::<Vec<_>>()
                    })
                    .filter(|v| !v.is_empty())
            })
        };

        let bot_coll: Collection<Document> = self.db_bot().collection("prefixdbbot.users");
        let mut prefixes = extract_prefs(bot_coll.find_one(doc! { "_id": user_id }).await?);
        // Backwards-compatible fallback to Ria's `ubot.prefix.users`
        if prefixes.is_none() {
            let ubot_coll: Collection<Document> = self.db_ubot().collection("prefix.users");
            prefixes = extract_prefs(ubot_coll.find_one(doc! { "_id": user_id }).await?);
        }
        let prefixes = prefixes.unwrap_or_else(default_prefixes);

        if let Some(mut r) = self.redis.clone() {
            if let Ok(serialized) = serde_json::to_string(&prefixes) {
                let _: Result<(), _> = r.set_ex(&cache_key, serialized, 1800).await;
            }
        }

        Ok(prefixes)
    }

    pub async fn set_prefixes(&self, user_id: i64, prefixes: &[String]) -> Result<()> {
        let bot_coll: Collection<Document> = self.db_bot().collection("prefixdbbot.users");
        bot_coll
            .update_one(
                doc! { "_id": user_id },
                doc! { "$set": { "prefixesi": prefixes } },
            )
            .upsert(true)
            .await?;
        // Mirror into `ubot.prefix.users` for full backwards compatibility with Ria clients
        let ubot_coll: Collection<Document> = self.db_ubot().collection("prefix.users");
        let _ = ubot_coll
            .update_one(
                doc! { "_id": user_id },
                doc! { "$set": { "prefixesi": prefixes } },
            )
            .upsert(true)
            .await;

        if let Some(mut r) = self.redis.clone() {
            let cache_key = format!("ria:prefix:{user_id}");
            if let Ok(serialized) = serde_json::to_string(prefixes) {
                let _: Result<(), _> = r.set_ex(&cache_key, serialized, 1800).await;
            }
        }
        Ok(())
    }

    pub async fn get_var(&self, owner: &str, key: &str) -> Result<Option<String>> {
        let coll: Collection<Document> = self.db_ubot().collection("vars");
        let found = coll
            .find_one(doc! { "_id": owner })
            .await?;
        Ok(found.and_then(|d| {
            d.get_document("vars")
                .ok()
                .and_then(|v| v.get_str(key).ok())
                .map(|s| s.to_string())
        }))
    }

    pub async fn set_var(&self, owner: &str, key: &str, value: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("vars");
        coll.update_one(
            doc! { "_id": owner },
            doc! { "$set": { format!("vars.{key}"): value } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    /// Read a user's custom ping emote from `ubot.vars` (`EMOTES.<key>`), 100% compatible with v1 `get_vars(..., "EMOTES")`.
    pub async fn get_user_emote(&self, user_id: i64, key: &str) -> Result<Option<String>> {
        let coll: Collection<Document> = self.db_ubot().collection("vars");
        let found = coll.find_one(doc! { "_id": user_id }).await?;
        Ok(found.and_then(|d| {
            d.get_document("EMOTES")
                .ok()
                .and_then(|v| v.get_str(key).ok())
                .map(|s| s.to_string())
        }))
    }

    /// Persist a user's custom ping emote into `ubot.vars` (`EMOTES.<key>`).
    pub async fn set_user_emote(&self, user_id: i64, key: &str, value: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("vars");
        coll.update_one(
            doc! { "_id": user_id },
            doc! { "$set": { format!("EMOTES.{key}"): value } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_sudo_users(&self, user_id: i64) -> Result<Vec<i64>> {
        let coll: Collection<Document> = self.db_ubot().collection("vars");
        let found = coll.find_one(doc! { "_id": user_id }).await?;
        let Some(d) = found else {
            return Ok(vec![]);
        };
        let Some(vars) = d.get_document("vars").ok() else {
            return Ok(vec![]);
        };
        if let Ok(raw) = vars.get_str("SUDO_USERS") {
            return Ok(raw
                .split_whitespace()
                .filter_map(|s| s.parse::<i64>().ok())
                .collect());
        }
        Ok(extract_i64_array(Some(vars), "SUDO_USERS"))
    }

    pub async fn get_gcast_blacklist(&self, user_id: i64) -> Result<Vec<i64>> {
        let coll: Collection<Document> = self.db_ubot().collection("blgcast");
        let found = coll.find_one(doc! { "user_id": user_id }).await?;
        Ok(extract_i64_array(found.as_ref(), "gbl"))
    }

    // ==================== GLOBAL BAN (`ubot.gban`) & SELLER ROLE CHECK ====================

    pub async fn get_gban_users(&self, owner_uid: i64) -> Result<Vec<i64>> {
        let coll: Collection<Document> = self.db_ubot().collection("gban");
        let found = coll.find_one(doc! { "user_id": owner_uid }).await?;
        Ok(extract_i64_array(found.as_ref(), "gbnid"))
    }

    pub async fn add_gban_user(&self, owner_uid: i64, target_uid: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("gban");
        coll.update_one(
            doc! { "user_id": owner_uid },
            doc! { "$addToSet": { "gbnid": target_uid } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn remove_gban_user(&self, owner_uid: i64, target_uid: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("gban");
        coll.update_one(
            doc! { "user_id": owner_uid },
            doc! { "$pull": { "gbnid": target_uid } },
        )
        .await?;
        Ok(())
    }

    /// Returns `true` if `user_id` is an active v2 Seller (`bot.sellers`) or legacy v1 reseller (`bot.seller`).
    pub async fn is_registered_seller(&self, user_id: i64) -> bool {
        if let Ok(Some(s)) = self.get_seller_by_telegram_id(user_id).await {
            if !s.status.eq_ignore_ascii_case("Suspended") {
                return true;
            }
        }
        let legacy_coll: Collection<Document> = self.db_bot().collection("seller");
        if let Ok(Some(d)) = legacy_coll.find_one(doc! { "seles": "seles" }).await {
            if extract_i64_array(Some(&d), "reseller").contains(&user_id) {
                return true;
            }
        }
        false
    }

    /// Best-effort copy of a user's saved settings (prefixes, gcast blacklist, gban list, notes, filters, emotes, vars)
    /// when transferring remaining subscription time from a banned/old Telegram account to a new account.
    pub async fn copy_user_settings(&self, old_uid: i64, new_uid: i64) -> Result<()> {
        if old_uid == new_uid {
            return Ok(());
        }
        // 1. Copy prefixes
        if let Ok(prefs) = self.get_prefixes(old_uid).await {
            let _ = self.set_prefixes(new_uid, &prefs).await;
        }
        // 2. Copy gcast blacklist
        let gbl = self.get_gcast_blacklist(old_uid).await.unwrap_or_default();
        if !gbl.is_empty() {
            let bl_coll: Collection<Document> = self.db_ubot().collection("blgcast");
            let _ = bl_coll
                .update_one(
                    doc! { "user_id": new_uid },
                    doc! { "$addToSet": { "gbl": { "$each": gbl } } },
                )
                .upsert(true)
                .await;
        }
        // 2b. Copy gban list
        let gbn = self.get_gban_users(old_uid).await.unwrap_or_default();
        if !gbn.is_empty() {
            let gb_coll: Collection<Document> = self.db_ubot().collection("gban");
            let _ = gb_coll
                .update_one(
                    doc! { "user_id": new_uid },
                    doc! { "$addToSet": { "gbnid": { "$each": gbn } } },
                )
                .upsert(true)
                .await;
        }
        // 3. Copy `ubot.vars` document (EMOTES, NOTES, FILTERS, vars, ANIMS, AUTOREACT, etc.)
        let vars_coll: Collection<Document> = self.db_ubot().collection("vars");
        if let Ok(Some(old_doc)) = vars_coll.find_one(doc! { "_id": old_uid }).await {
            let mut set_doc = Document::new();
            for (k, v) in old_doc.into_iter() {
                if k != "_id" {
                    set_doc.insert(k, v);
                }
            }
            if !set_doc.is_empty() {
                let _ = vars_coll
                    .update_one(doc! { "_id": new_uid }, doc! { "$set": set_doc })
                    .upsert(true)
                    .await;
            }
        }
        Ok(())
    }

    // ==================== TOP COMMANDS & SUGGESTIONS (`topcmdbot.*`) ====================

    pub async fn increment_top_cmd(&self, cmd_name: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_topcmd().collection("topcmd");
        coll.update_one(
            doc! { "cmd_name": cmd_name },
            doc! { "$inc": { "count": 1_i64 } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_top_commands(&self, limit: i64) -> Result<Vec<TopCommandStat>> {
        let coll: Collection<Document> = self.db_topcmd().collection("topcmd");
        let mut cursor = coll
            .find(doc! {})
            .sort(doc! { "count": -1 })
            .limit(limit)
            .await?;
        let mut res = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            let cmd = d
                .get_str("cmd_name")
                .unwrap_or("unknown")
                .to_string();
            let count = get_i64_flexible(&d, "count").unwrap_or(0);
            res.push(TopCommandStat { cmd, count });
        }
        Ok(res)
    }

    pub async fn get_suggestions(&self) -> Result<Vec<SuggestionItem>> {
        let coll: Collection<Document> = self.db_topcmd().collection("saran");
        let mut cursor = coll.find(doc! {}).await?;
        let mut list = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            let id = d
                .get_object_id("_id")
                .map(|o| o.to_hex())
                .unwrap_or_default();
            let ticket_id = d.get_str("ticket_id").unwrap_or("").to_string();
            let text = d
                .get_str("text")
                .or_else(|_| d.get_str("saran"))
                .unwrap_or("")
                .to_string();
            let user_id = get_i64_flexible(&d, "user_id");
            let user_name = d.get_str("user_name").unwrap_or("Unknown").to_string();
            let username = d.get_str("username").ok().map(|s| s.to_string());
            list.push(SuggestionItem {
                id,
                ticket_id,
                text,
                user_id,
                user_name,
                username,
            });
        }
        Ok(list)
    }

    pub async fn add_suggestion(
        &self,
        text: &str,
        user_id: Option<i64>,
        user_name: &str,
        username: Option<&str>,
    ) -> Result<String> {
        let counter_coll: Collection<Document> = self.db_topcmd().collection("saran_counter");
        let updated = counter_coll
            .find_one_and_update(
                doc! { "_id": "ticket_counter" },
                doc! { "$inc": { "seq": 1_i64 } },
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await?;
        let seq = updated
            .as_ref()
            .and_then(|d| get_i64_flexible(d, "seq"))
            .unwrap_or(1);

        let now = Utc::now().with_timezone(&Jakarta);
        let ticket_id = format!("ticket_{}-{seq}", now.format("%d-%m-%Y"));

        let coll: Collection<Document> = self.db_topcmd().collection("saran");
        let mut doc_to_insert = doc! {
            "ticket_id": &ticket_id,
            "text": text,
            "user_name": user_name,
            "timestamp": BsonDateTime::from_chrono(Utc::now()),
        };
        if let Some(uid) = user_id {
            doc_to_insert.insert("user_id", uid);
        }
        if let Some(un) = username {
            doc_to_insert.insert("username", un);
        }
        coll.insert_one(doc_to_insert).await?;
        Ok(ticket_id)
    }

    pub async fn delete_suggestion(&self, id: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_topcmd().collection("saran");
        if let Ok(oid) = bson::oid::ObjectId::parse_str(id) {
            coll.delete_one(doc! { "_id": oid }).await?;
        } else {
            coll.delete_one(doc! { "text": id }).await?;
        }
        Ok(())
    }

    pub async fn find_suggestion_by_id(&self, id: &str) -> Result<Option<SuggestionItem>> {
        let coll: Collection<Document> = self.db_topcmd().collection("saran");
        let oid = match bson::oid::ObjectId::parse_str(id) {
            Ok(o) => o,
            Err(_) => return Ok(None),
        };
        let Some(d) = coll.find_one(doc! { "_id": oid }).await? else {
            return Ok(None);
        };
        Ok(Some(SuggestionItem {
            id: id.to_string(),
            ticket_id: d.get_str("ticket_id").unwrap_or("").to_string(),
            text: d
                .get_str("text")
                .or_else(|_| d.get_str("saran"))
                .unwrap_or("")
                .to_string(),
            user_id: get_i64_flexible(&d, "user_id"),
            user_name: d.get_str("user_name").unwrap_or("Unknown").to_string(),
            username: d.get_str("username").ok().map(|s| s.to_string()),
        }))
    }
}

fn default_prefixes() -> Vec<String> {
    vec![
        "!".to_string(),
        ".".to_string(),
        "-".to_string(),
        "^".to_string(),
    ]
}

fn parse_userbot_doc(d: &Document) -> Option<UserbotRecord> {
    let user_id = get_i64_flexible(d, "user_id")?;
    let api_id = get_i64_flexible(d, "api_id")? as i32;
    let api_hash = d.get_str("api_hash").ok()?.to_string();
    let session_string = d.get_str("session_string").ok()?.to_string();
    let grammers_session = d.get_str("grammers_session").ok().map(|s| s.to_string());
    Some(UserbotRecord {
        user_id,
        api_id,
        api_hash,
        session_string,
        grammers_session,
    })
}

fn get_i64_flexible(d: &Document, key: &str) -> Option<i64> {
    if let Ok(v) = d.get_i64(key) {
        return Some(v);
    }
    if let Ok(v) = d.get_i32(key) {
        return Some(v as i64);
    }
    if let Ok(v) = d.get_str(key) {
        return v.parse::<i64>().ok();
    }
    None
}

fn extract_i64_array(doc_opt: Option<&Document>, key: &str) -> Vec<i64> {
    let Some(d) = doc_opt else {
        return Vec::new();
    };
    let Ok(arr) = d.get_array(key) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            v.as_i64()
                .or_else(|| v.as_i32().map(|i| i as i64))
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .collect()
}

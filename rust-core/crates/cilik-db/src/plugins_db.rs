use crate::AppDatabase;
use anyhow::Result;
use bson::{doc, Document};
use chrono::Utc;
use mongodb::Collection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AfkState {
    pub since_ts: i64,
    pub reason: String,
}

/// Ria PM Welcome content stored in `bot.welcometext` (`wlcm_text`):
/// either a text template (with `{name}`, `{username}`, `{mention}`, `{id}`) or a Saved Messages ID copied via `.setpmwlcm` reply to media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PmWelcomeContent {
    Text(String),
    SavedMessageId(i32),
}

pub const DEFAULT_PM_WELCOME_TEXT: &str = "<b>Welcome {mention}</b>\n\nHow are you today?";

#[derive(Debug, Clone, Default)]
pub struct NoteEntry {
    pub content: String,
    pub buttons: Vec<String>,
    pub media_type: Option<String>,
    pub file_id: Option<String>,
}

impl NoteEntry {
    pub fn has_buttons(&self) -> bool {
        !self.buttons.is_empty()
    }

    pub fn has_media(&self) -> bool {
        self.media_type.is_some() && self.file_id.is_some()
    }

    pub fn type_label(&self) -> String {
        match (self.media_type.as_deref(), self.has_buttons()) {
            (Some(mt), true) => format!("{mt} + button"),
            (Some(mt), false) => mt.to_string(),
            (None, true) => "text + button".to_string(),
            (None, false) => "text".to_string(),
        }
    }

    fn from_bson(val: &bson::Bson) -> Option<Self> {
        match val {
            bson::Bson::String(s) => Some(Self {
                content: s.clone(),
                buttons: Vec::new(),
                media_type: None,
                file_id: None,
            }),
            bson::Bson::Document(d) => {
                let content = d
                    .get_str("content")
                    .or_else(|_| d.get_str("caption"))
                    .unwrap_or("")
                    .to_string();
                let buttons = d
                    .get_array("buttons")
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|b| b.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let media_type = d
                    .get_str("media_type")
                    .or_else(|_| d.get_str("type"))
                    .ok()
                    .filter(|s| !s.is_empty() && *s != "text")
                    .map(String::from);
                let file_id = d
                    .get_str("file_id")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                Some(Self {
                    content,
                    buttons,
                    media_type,
                    file_id,
                })
            }
            _ => None,
        }
    }

    fn to_bson_doc(&self) -> Document {
        let mut d = doc! {
            "content": &self.content,
            "buttons": self
                .buttons
                .iter()
                .cloned()
                .map(bson::Bson::String)
                .collect::<Vec<_>>(),
        };
        if let Some(mt) = &self.media_type {
            d.insert("media_type", mt);
        }
        if let Some(fid) = &self.file_id {
            d.insert("file_id", fid);
        }
        d
    }
}

impl AppDatabase {
    // ==================== AFK (`ubot.afk`) ====================

    pub async fn set_afk(&self, user_id: i64, reason: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("afk");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { "afk": true, "time": Utc::now().timestamp(), "reason": reason } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn clear_afk(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("afk");
        coll.delete_one(doc! { "user_id": user_id, "afk": true })
            .await?;
        Ok(())
    }

    pub async fn get_afk(&self, user_id: i64) -> Result<Option<AfkState>> {
        let coll: Collection<Document> = self.db_ubot().collection("afk");
        let Some(d) = coll.find_one(doc! { "user_id": user_id, "afk": true }).await? else {
            return Ok(None);
        };
        let since_ts = d
            .get_i64("time")
            .or_else(|_| d.get_f64("time").map(|f| f as i64))
            .or_else(|_| d.get_i32("time").map(|i| i as i64))
            .unwrap_or_else(|_| Utc::now().timestamp());
        let reason = d.get_str("reason").unwrap_or("").to_string();
        Ok(Some(AfkState { since_ts, reason }))
    }

    // ==================== GCAST BLACKLIST (`ubot.blgcast`) ====================

    pub async fn add_gcast_blacklist(&self, user_id: i64, chat_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("blgcast");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$addToSet": { "gbl": chat_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn remove_gcast_blacklist(&self, user_id: i64, chat_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("blgcast");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$pull": { "gbl": chat_id } },
        )
        .await?;
        Ok(())
    }

    // ==================== SUDO USERS (`ubot.vars`) ====================

    pub async fn add_sudo_user(&self, owner_uid: i64, sudo_uid: i64) -> Result<()> {
        let mut list = self.get_sudo_users(owner_uid).await.unwrap_or_default();
        if !list.contains(&sudo_uid) {
            list.push(sudo_uid);
        }
        let joined = list
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let coll: Collection<Document> = self.db_ubot().collection("vars");
        coll.update_one(
            doc! { "_id": owner_uid },
            doc! { "$set": { "vars.SUDO_USERS": joined } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn remove_sudo_user(&self, owner_uid: i64, sudo_uid: i64) -> Result<()> {
        let mut list = self.get_sudo_users(owner_uid).await.unwrap_or_default();
        list.retain(|&id| id != sudo_uid);
        let joined = list
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let coll: Collection<Document> = self.db_ubot().collection("vars");
        coll.update_one(
            doc! { "_id": owner_uid },
            doc! { "$set": { "vars.SUDO_USERS": joined } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    // ==================== PM PERMIT (`ubot.pmpermit`, `ubot.approv`) ====================

    pub async fn is_pmpermit_enabled(&self, user_id: i64) -> Result<bool> {
        let coll: Collection<Document> = self.db_ubot().collection("pmpermit");
        if let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? {
            if let Ok(val) = d.get_bool("pmpermit") {
                return Ok(val);
            }
        }
        // Backwards-compatible fallback to Ria's `ubot.guard` (`_id: user_id, guard: "on"|"off"`)
        let guard_coll: Collection<Document> = self.db_ubot().collection("guard");
        if let Some(g) = guard_coll.find_one(doc! { "_id": user_id }).await? {
            return Ok(g
                .get_str("guard")
                .map(|s| s.eq_ignore_ascii_case("on"))
                .unwrap_or(false));
        }
        Ok(false)
    }

    pub async fn set_pmpermit_enabled(&self, user_id: i64, enabled: bool) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("pmpermit");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { "pmpermit": enabled } },
        )
        .upsert(true)
        .await?;
        let guard_coll: Collection<Document> = self.db_ubot().collection("guard");
        let _ = guard_coll
            .update_one(
                doc! { "_id": user_id },
                doc! { "$set": { "guard": if enabled { "on" } else { "off" } } },
            )
            .upsert(true)
            .await;
        Ok(())
    }

    pub async fn get_pmpermit_entry(&self, user_id: i64) -> Result<Option<NoteEntry>> {
        let coll: Collection<Document> = self.db_ubot().collection("pmpermit");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(None);
        };
        Ok(d.get("template").and_then(NoteEntry::from_bson))
    }

    pub async fn set_pmpermit_entry(&self, user_id: i64, entry: &NoteEntry) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("pmpermit");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { "template": bson::Bson::Document(entry.to_bson_doc()) } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn reset_pmpermit_entry(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("pmpermit");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$unset": { "template": "" } },
        )
        .await?;
        Ok(())
    }

    pub async fn is_pm_approved(&self, owner_uid: i64, peer_uid: i64) -> Result<bool> {
        let coll: Collection<Document> = self.db_ubot().collection("approv");
        // Check legacy Ria 1-doc-per-pair format (`{ user_id: owner_uid, user: peer_uid }`)
        if coll
            .find_one(doc! { "user_id": owner_uid, "user": peer_uid })
            .await?
            .is_some()
        {
            return Ok(true);
        }
        // Check v2 array format (`{ user_id: owner_uid, approved: [peer_uid, ...] }`)
        let found = coll
            .find_one(doc! { "user_id": owner_uid, "approved": peer_uid })
            .await?;
        Ok(found.is_some())
    }

    pub async fn approve_pm_user(&self, owner_uid: i64, peer_uid: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("approv");
        coll.update_one(
            doc! { "user_id": owner_uid, "user": { "$exists": false } },
            doc! { "$addToSet": { "approved": peer_uid } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn disapprove_pm_user(&self, owner_uid: i64, peer_uid: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("approv");
        let _ = coll
            .delete_many(doc! { "user_id": owner_uid, "user": peer_uid })
            .await;
        coll.update_one(
            doc! { "user_id": owner_uid, "approved": peer_uid },
            doc! { "$pull": { "approved": peer_uid } },
        )
        .await?;
        Ok(())
    }

    // ==================== PM WELCOME (`ubot.welcomecek`, `bot.welcome`, `bot.welcometext`) ====================

    pub async fn is_pm_welcome_enabled(&self, user_id: i64) -> Result<bool> {
        let ubot_coll: Collection<Document> = self.db_ubot().collection("welcomecek");
        if let Some(d) = ubot_coll.find_one(doc! { "_id": user_id }).await? {
            if let Ok(s) = d.get_str("cek_welcome") {
                return Ok(s.eq_ignore_ascii_case("on"));
            }
        }
        // Backwards-compatible fallback: legacy Ria also stored docs in `bot.welcomecek` with key `cek_wlcm` or `cek_welcome`
        let bot_coll: Collection<Document> = self.db_bot().collection("welcomecek");
        if let Some(d) = bot_coll
            .find_one(doc! { "$or": [ { "_id": user_id }, { "user_id": user_id } ] })
            .await?
        {
            if let Ok(s) = d.get_str("cek_welcome").or_else(|_| d.get_str("cek_wlcm")) {
                let clean = s.trim().trim_matches('{').trim_matches('}');
                return Ok(clean.eq_ignore_ascii_case("on"));
            }
        }
        Ok(false)
    }

    pub async fn set_pm_welcome_enabled(&self, user_id: i64, enabled: bool) -> Result<()> {
        let val = if enabled { "on" } else { "off" };
        let coll: Collection<Document> = self.db_ubot().collection("welcomecek");
        coll.update_one(
            doc! { "_id": user_id },
            doc! { "$set": { "cek_welcome": val } },
        )
        .upsert(true)
        .await?;
        let bot_coll: Collection<Document> = self.db_bot().collection("welcomecek");
        let _ = bot_coll
            .update_one(
                doc! { "_id": user_id },
                doc! { "$set": { "cek_welcome": val } },
            )
            .upsert(true)
            .await;
        Ok(())
    }

    pub async fn get_pm_welcome_content(&self, user_id: i64) -> Result<PmWelcomeContent> {
        let coll: Collection<Document> = self.db_bot().collection("welcometext");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(PmWelcomeContent::Text(DEFAULT_PM_WELCOME_TEXT.to_string()));
        };
        if let Ok(s) = d.get_str("wlcm_text") {
            if !s.trim().is_empty() {
                return Ok(PmWelcomeContent::Text(s.to_string()));
            }
        }
        if let Ok(mid) = d.get_i32("wlcm_text") {
            if mid > 0 {
                return Ok(PmWelcomeContent::SavedMessageId(mid));
            }
        }
        if let Ok(mid) = d.get_i64("wlcm_text") {
            if mid > 0 {
                return Ok(PmWelcomeContent::SavedMessageId(mid as i32));
            }
        }
        Ok(PmWelcomeContent::Text(DEFAULT_PM_WELCOME_TEXT.to_string()))
    }

    pub async fn set_pm_welcome_text(&self, user_id: i64, text: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("welcometext");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { "wlcm_text": text } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn set_pm_welcome_saved_msg(&self, user_id: i64, saved_msg_id: i32) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("welcometext");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { "wlcm_text": saved_msg_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn has_received_pm_welcome_today(&self, owner_uid: i64, peer_chat_id: i64) -> Result<bool> {
        let coll: Collection<Document> = self.db_bot().collection("welcome");
        let found = coll
            .find_one(doc! { "user_id": owner_uid, "wlcm": peer_chat_id })
            .await?;
        Ok(found.is_some())
    }

    pub async fn mark_pm_welcome_sent_today(&self, owner_uid: i64, peer_chat_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("welcome");
        coll.update_one(
            doc! { "user_id": owner_uid },
            doc! { "$addToSet": { "wlcm": peer_chat_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    /// Clear the daily sent list for a single user (called when toggling `.pmwlcm on` or `.pmwlcm reset`).
    pub async fn clear_pm_welcome_daily_for_user(&self, owner_uid: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("welcome");
        coll.update_one(
            doc! { "user_id": owner_uid },
            doc! { "$set": { "wlcm": bson::Bson::Array(Vec::new()) } },
        )
        .await?;
        Ok(())
    }

    /// Daily reset of `bot.welcome` (called at 04:30 WIB, matching Ria's `clear_welcome()`).
    pub async fn clear_all_pm_welcome_daily(&self) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("welcome");
        coll.delete_many(doc! {}).await?;
        Ok(())
    }

    // ==================== NOTES (`bot.notestextsample`) ====================

    pub async fn save_text_note(&self, user_id: i64, name: &str, text: &str) -> Result<()> {
        let entry = NoteEntry {
            content: text.to_string(),
            ..Default::default()
        };
        self.save_rich_note(user_id, name, &entry).await
    }

    pub async fn save_rich_note(&self, user_id: i64, name: &str, note: &NoteEntry) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("notestextsample");
        let val = if note.has_buttons() || note.has_media() {
            bson::Bson::Document(note.to_bson_doc())
        } else {
            bson::Bson::String(note.content.clone())
        };
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { format!("notes.{name}"): val } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_rich_note(&self, user_id: i64, name: &str) -> Result<Option<NoteEntry>> {
        let coll: Collection<Document> = self.db_bot().collection("notestextsample");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(None);
        };
        let Ok(notes) = d.get_document("notes") else {
            return Ok(None);
        };
        let mut found = notes.get(name).and_then(NoteEntry::from_bson);
        let mut matched_key = name.to_string();
        if found.is_none() {
            let lower = name.to_ascii_lowercase();
            for (k, v) in notes {
                if k.to_ascii_lowercase() == lower {
                    found = NoteEntry::from_bson(v);
                    matched_key = k.clone();
                    break;
                }
            }
        }
        if let Some(ref mut entry) = found {
            if entry.buttons.is_empty() {
                if let Ok(legacy_btns) = self.get_legacy_note_buttons(user_id, &matched_key).await {
                    if !legacy_btns.is_empty() {
                        entry.buttons = legacy_btns;
                    }
                }
            }
        }
        Ok(found)
    }

    async fn get_legacy_note_buttons(&self, user_id: i64, name: &str) -> Result<Vec<String>> {
        let coll: Collection<Document> = self.db_bot().collection("notesbuttonsample");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(Vec::new());
        };
        // Support BOTH Ria's `"notesbuttonsample"` key AND v2's `"buttons"` key
        let btn_map = match d
            .get_document("notesbuttonsample")
            .or_else(|_| d.get_document("buttons"))
        {
            Ok(m) => m,
            Err(_) => return Ok(Vec::new()),
        };
        let lower = name.to_ascii_lowercase();
        let arr_opt = btn_map.get_array(name).ok().or_else(|| {
            btn_map
                .iter()
                .find(|(k, _)| k.to_ascii_lowercase() == lower)
                .and_then(|(_, v)| v.as_array())
        });
        Ok(arr_opt
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn get_text_note(&self, user_id: i64, name: &str) -> Result<Option<String>> {
        Ok(self.get_rich_note(user_id, name).await?.map(|n| n.content))
    }

    pub async fn list_notes(&self, user_id: i64) -> Result<Vec<String>> {
        let mut keys: Vec<String> = self
            .list_rich_notes(user_id)
            .await?
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        keys.sort();
        Ok(keys)
    }

    pub async fn list_rich_notes(&self, user_id: i64) -> Result<Vec<(String, NoteEntry)>> {
        let coll: Collection<Document> = self.db_bot().collection("notestextsample");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(vec![]);
        };
        let Ok(notes) = d.get_document("notes") else {
            return Ok(vec![]);
        };
        let mut out: Vec<(String, NoteEntry)> = notes
            .iter()
            .filter_map(|(k, v)| NoteEntry::from_bson(v).map(|entry| (k.clone(), entry)))
            .collect();
        out.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
        Ok(out)
    }

    pub async fn delete_note(&self, user_id: i64, name: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("notestextsample");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$unset": { format!("notes.{name}"): "" } },
        )
        .await?;
        Ok(())
    }

    pub async fn delete_all_notes(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("notestextsample");
        coll.delete_one(doc! { "user_id": user_id }).await?;
        Ok(())
    }

    // ==================== FILTERS (`bot.filtertextsample`) ====================

    pub async fn save_text_filter(&self, user_id: i64, trigger: &str, reply: &str) -> Result<()> {
        let entry = NoteEntry {
            content: reply.to_string(),
            ..Default::default()
        };
        self.save_rich_filter(user_id, trigger, &entry).await
    }

    pub async fn save_rich_filter(
        &self,
        user_id: i64,
        trigger: &str,
        entry: &NoteEntry,
    ) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("filtertextsample");
        let val = if entry.has_buttons() || entry.has_media() {
            bson::Bson::Document(entry.to_bson_doc())
        } else {
            bson::Bson::String(entry.content.clone())
        };
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { format!("filter.{trigger}"): val } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_rich_filter(&self, user_id: i64, trigger: &str) -> Result<Option<NoteEntry>> {
        let coll: Collection<Document> = self.db_bot().collection("filtertextsample");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(None);
        };
        let Ok(map) = d.get_document("filter") else {
            return Ok(None);
        };
        if let Some(v) = map.get(trigger) {
            return Ok(NoteEntry::from_bson(v));
        }
        let lower = trigger.to_ascii_lowercase();
        for (k, v) in map {
            if k.to_ascii_lowercase() == lower {
                return Ok(NoteEntry::from_bson(v));
            }
        }
        Ok(None)
    }

    pub async fn get_all_rich_filters(&self, user_id: i64) -> Result<HashMap<String, NoteEntry>> {
        let coll: Collection<Document> = self.db_bot().collection("filtertextsample");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(HashMap::new());
        };
        let Ok(map) = d.get_document("filter") else {
            return Ok(HashMap::new());
        };
        let mut out = HashMap::new();
        for (k, v) in map {
            if let Some(entry) = NoteEntry::from_bson(v) {
                out.insert(k.to_ascii_lowercase(), entry);
            }
        }
        Ok(out)
    }

    pub async fn list_rich_filters(&self, user_id: i64) -> Result<Vec<(String, NoteEntry)>> {
        let mut out: Vec<(String, NoteEntry)> =
            self.get_all_rich_filters(user_id).await?.into_iter().collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    pub async fn get_all_text_filters(&self, user_id: i64) -> Result<HashMap<String, String>> {
        Ok(self
            .get_all_rich_filters(user_id)
            .await?
            .into_iter()
            .map(|(k, v)| (k, v.content))
            .collect())
    }

    pub async fn delete_filter(&self, user_id: i64, trigger: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("filtertextsample");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$unset": { format!("filter.{trigger}"): "" } },
        )
        .await?;
        Ok(())
    }

    pub async fn delete_all_filters(&self, user_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("filtertextsample");
        coll.delete_one(doc! { "user_id": user_id }).await?;
        Ok(())
    }

    // ==================== AUTOREACT (`utils.autoreact`) ====================

    pub async fn add_autoreact(&self, user_id: i64, target: &str, emojis: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_utils().collection("autoreact");
        let filter = if let Ok(id) = target.parse::<i64>() {
            doc! { "user_id": user_id, "target": id }
        } else {
            doc! { "user_id": user_id, "target": target.to_ascii_lowercase() }
        };
        coll.update_one(filter, doc! { "$set": { "emojis": emojis } })
            .upsert(true)
            .await?;
        Ok(())
    }

    pub async fn remove_autoreact(&self, user_id: i64, target: &str) -> Result<bool> {
        let coll: Collection<Document> = self.db_utils().collection("autoreact");
        let filter = if let Ok(id) = target.parse::<i64>() {
            doc! { "user_id": user_id, "target": id }
        } else {
            doc! { "user_id": user_id, "target": target.to_ascii_lowercase() }
        };
        let res = coll.delete_one(filter).await?;
        Ok(res.deleted_count > 0)
    }

    pub async fn get_all_autoreacts(&self, user_id: i64) -> Result<HashMap<String, String>> {
        use futures::TryStreamExt;
        let coll: Collection<Document> = self.db_utils().collection("autoreact");
        let mut cursor = coll.find(doc! { "user_id": user_id }).await?;
        let mut out = HashMap::new();
        while let Some(d) = cursor.try_next().await? {
            let emojis = d.get_str("emojis").unwrap_or("👍").to_string();
            let target_key = if let Ok(s) = d.get_str("target") {
                s.to_ascii_lowercase()
            } else if let Ok(i) = d.get_i64("target") {
                i.to_string()
            } else if let Ok(i) = d.get_i32("target") {
                i.to_string()
            } else {
                continue;
            };
            out.insert(target_key, emojis);
        }
        Ok(out)
    }

    // ==================== CUSTOM ANIMATIONS (`utils.animasi_collection`) ====================

    pub async fn add_animation(&self, user_id: i64, name: &str, steps: &[String]) -> Result<()> {
        let coll: Collection<Document> = self.db_utils().collection("animasi_collection");
        let steps_bson: Vec<bson::Bson> = steps.iter().cloned().map(bson::Bson::String).collect();
        coll.update_one(
            doc! { "user_id": user_id, "name": name },
            doc! { "$set": { "steps": steps_bson } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn delete_animation(&self, user_id: i64, name: &str) -> Result<bool> {
        let coll: Collection<Document> = self.db_utils().collection("animasi_collection");
        let res = coll
            .delete_one(doc! { "user_id": user_id, "name": name })
            .await?;
        Ok(res.deleted_count > 0)
    }

    pub async fn get_animation(&self, user_id: i64, name: &str) -> Result<Option<Vec<String>>> {
        let coll: Collection<Document> = self.db_utils().collection("animasi_collection");
        let Some(d) = coll
            .find_one(doc! { "user_id": user_id, "name": name })
            .await?
        else {
            return Ok(None);
        };
        let Ok(arr) = d.get_array("steps") else {
            return Ok(None);
        };
        let steps: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        Ok(Some(steps))
    }

    pub async fn get_all_animations(&self, user_id: i64) -> Result<Vec<String>> {
        use futures::TryStreamExt;
        let coll: Collection<Document> = self.db_utils().collection("animasi_collection");
        let mut cursor = coll.find(doc! { "user_id": user_id }).await?;
        let mut names = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            if let Ok(name) = d.get_str("name") {
                names.push(name.to_string());
            }
        }
        Ok(names)
    }

    // ==================== LOGGER & LOGDEL (`ubot.logger`, `ubot.logchat`, `ubot.spy`) ====================

    pub async fn set_user_logs(&self, user_id: i64, state: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("logger");
        coll.update_one(doc! { "_id": user_id }, doc! { "$set": { "log": state } })
            .upsert(true)
            .await?;
        Ok(())
    }

    pub async fn get_user_logs(&self, user_id: i64) -> Result<String> {
        let coll: Collection<Document> = self.db_ubot().collection("logger");
        let found = coll.find_one(doc! { "_id": user_id }).await?;
        Ok(found
            .and_then(|d| d.get_str("log").ok().map(|s| s.to_string()))
            .unwrap_or_else(|| "off".to_string()))
    }

    pub async fn set_chat_logs(&self, user_id: i64, chat_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("logchat");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$set": { "log": chat_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_chat_logs(&self, user_id: i64) -> Result<Option<i64>> {
        let coll: Collection<Document> = self.db_ubot().collection("logchat");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(None);
        };
        if let Ok(i) = d.get_i64("log") {
            return Ok(Some(i));
        }
        if let Ok(i) = d.get_i32("log") {
            return Ok(Some(i as i64));
        }
        if let Ok(s) = d.get_str("log") {
            return Ok(s.parse::<i64>().ok());
        }
        Ok(None)
    }

    pub async fn set_spy_mode(&self, user_id: i64, state: &str) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("spy");
        coll.update_one(doc! { "_id": user_id }, doc! { "$set": { "spy": state } })
            .upsert(true)
            .await?;
        Ok(())
    }

    pub async fn get_spy_mode(&self, user_id: i64) -> Result<String> {
        let coll: Collection<Document> = self.db_ubot().collection("spy");
        let found = coll.find_one(doc! { "_id": user_id }).await?;
        Ok(found
            .and_then(|d| d.get_str("spy").ok().map(|s| s.to_string()))
            .unwrap_or_else(|| "off".to_string()))
    }

    // ==================== AUTO-POST CHANNELS (`ubot.post`) ====================

    pub async fn add_post_chat(&self, user_id: i64, chat_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("post");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$addToSet": { "post": chat_id } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn remove_post_chat(&self, user_id: i64, chat_id: i64) -> Result<()> {
        let coll: Collection<Document> = self.db_ubot().collection("post");
        coll.update_one(
            doc! { "user_id": user_id },
            doc! { "$pull": { "post": chat_id } },
        )
        .await?;
        Ok(())
    }

    pub async fn get_post_chats(&self, user_id: i64) -> Result<Vec<i64>> {
        let coll: Collection<Document> = self.db_ubot().collection("post");
        let Some(d) = coll.find_one(doc! { "user_id": user_id }).await? else {
            return Ok(vec![]);
        };
        let Ok(arr) = d.get_array("post") else {
            return Ok(vec![]);
        };
        Ok(arr
            .iter()
            .filter_map(|v| v.as_i64().or_else(|| v.as_i32().map(|i| i as i64)))
            .collect())
    }

    // ==================== SECRET MESSAGE (`bot.secretbutton`) ====================

    pub async fn save_secret_message(
        &self,
        sender_id: i64,
        recipient_key: &str,
        text: &str,
    ) -> Result<()> {
        let coll: Collection<Document> = self.db_bot().collection("secretbutton");
        coll.update_one(
            doc! { "user_id": sender_id },
            doc! { "$set": { format!("secretbutton.{recipient_key}"): text } },
        )
        .upsert(true)
        .await?;
        Ok(())
    }

    pub async fn get_secret_message(
        &self,
        sender_id: i64,
        recipient_key: &str,
    ) -> Result<Option<String>> {
        let coll: Collection<Document> = self.db_bot().collection("secretbutton");
        let Some(d) = coll.find_one(doc! { "user_id": sender_id }).await? else {
            return Ok(None);
        };
        let Ok(map) = d.get_document("secretbutton") else {
            return Ok(None);
        };
        Ok(map.get_str(recipient_key).ok().map(|s| s.to_string()))
    }
}

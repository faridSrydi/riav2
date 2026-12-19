use crate::polling::EditTarget;
use crate::BotManager;
use cilik_db::NoteEntry;
use cilik_plugins::command::{format_prefixes_display, parse_and_validate_prefixes};
use cilik_plugins::plugins::escape_html;
use cilik_plugins::plugins::notes_filters::{
    apply_note_placeholders, build_inline_keyboard_with_cb, build_note_inline_keyboard,
    extract_note_buttons, sanitize_note_key,
};
use serde_json::{json, Value};
use std::time::Instant;
use tracing::warn;

const ITEMS_PER_PAGE: usize = 10;

#[derive(Debug, Clone)]
pub(crate) enum NoteEditorState {
    AwaitNewNoteName,
    AwaitNoteContent { name: String },
    AwaitNewFilterName,
    AwaitFilterContent { name: String },
    AwaitPmPermitContent,
    AwaitNewPrefix,
}

pub const MARKDOWN_GUIDE_HTML: &str = "<b>📝 Panduan Format &amp; Tombol</b>\n\n\
<b>1. Format Teks (HTML):</b>\n\
• <b>Tebal:</b> <code>&lt;b&gt;teks&lt;/b&gt;</code>\n\
• <i>Miring:</i> <code>&lt;i&gt;teks&lt;/i&gt;</code>\n\
• <u>Garis bawah:</u> <code>&lt;u&gt;teks&lt;/u&gt;</code>\n\
• <s>Coret:</s> <code>&lt;s&gt;teks&lt;/s&gt;</code>\n\
• <code>Monospace:</code> <code>&lt;code&gt;teks&lt;/code&gt;</code>\n\
• <a href=\"https://t.me/riaa_userbot\">Tautan:</a> <code>&lt;a href=\"https://...\"&gt;teks&lt;/a&gt;</code>\n\n\
<b>2. Tombol URL &amp; Sejajar (:same):</b>\n\
• 1 baris: <code>[Channel](buttonurl:https://t.me/riaa_userbot)</code>\n\
• Sejajar: <code>[Kiri](buttonurl:https://a.com:same) [Kanan](buttonurl:https://b.com)</code>\n\n\
<b>3. Tombol Callback (Pindah Note / Tutup):</b>\n\
• Pindah ke note lain: <code>[Menu 2](buttonurl:#nama_note)</code>\n\
• Tutup pesan: <code>[Tutup](buttonurl:close)</code>";

pub const USER_FORMATTING_GUIDE_HTML: &str = "<b>👤 Panduan Variabel Dinamis (User Formatting)</b>\n\n\
Gunakan variabel berikut di dalam teks agar otomatis terisi saat pesan dikirim:\n\n\
• <code>{me}</code> — Nama pemilik userbot\n\
• <code>{name}</code> / <code>{first}</code> — Nama user / lawan chat\n\
• <code>{username}</code> — Username (@user)\n\
• <code>{mention}</code> — Mention klik ke profil user\n\
• <code>{id}</code> — User ID angka\n\
• <code>{date}</code> — Tanggal saat ini (WIB)\n\
• <code>{time}</code> — Jam saat ini (WIB)\n\
• <code>{warn}</code> / <code>{warns}</code> — Hitungan peringatan PM Permit (contoh: <code>1/5</code>)";

impl BotManager {
    /// Render the main Bot PM `Setting Ubot` panel (`setting_ubot`).
    pub async fn show_setting_ubot(&self, user_id: i64, target: Option<&EditTarget>, chat_id: i64) {
        let prefs = format_prefixes_display(&self.clients.get_prefixes(user_id));
        let note_count = self.db.list_notes(user_id).await.map(|v| v.len()).unwrap_or(0);
        let filter_count = self
            .db
            .list_rich_filters(user_id)
            .await
            .map(|v| v.len())
            .unwrap_or(0);
        let pm = self.clients.hot_cache().is_pmpermit_enabled(user_id);
        let (logs, spy) = self.clients.hot_cache().logs_and_spy_flags(user_id);
        let badge = |b: bool| if b { "ON ✅" } else { "OFF ❌" };

        let html = format!(
            "⚙️ <b>Setting Userbot</b>\n\n\
             • <b>Prefix:</b> <code>{}</code>\n\
             • <b>Notes:</b> <code>{note_count} tersimpan</code>\n\
             • <b>Filter:</b> <code>{filter_count} aktif</code>\n\
             • <b>PM Permit:</b> <code>{}</code>\n\
             • <b>Logs Mention:</b> <code>{}</code>\n\
             • <b>LogDel Spy:</b> <code>{}</code>\n\n\
             <i>Pilih menu yang ingin diatur di bawah ini:</i>",
            escape_html(&prefs),
            badge(pm),
            badge(logs),
            badge(spy),
        );
        let markup = json!({
            "inline_keyboard": [
                [{"text": "⌨️ Prefix", "callback_data": "prefix_set"}],
                [
                    {"text": "📝 Notes", "callback_data": "notes_set"},
                    {"text": "🛡️ PmPermit", "callback_data": "pmpermit_set"}
                ],
                [
                    {"text": "🔔 Logger", "callback_data": "logger_set"},
                    {"text": "🎯 Filter", "callback_data": "filter_set"}
                ],
                [{"text": "🔙 Kembali", "callback_data": "saya_start"}]
            ]
        });

        if let Some(t) = target {
            self.edit_target_html(t, &html, Some(markup)).await;
        } else {
            let _ = self.send_html_with_markup(chat_id, &html, Some(markup)).await;
        }
    }

    // ==================== NOTES MANAGER ====================

    /// Render the paginated Bot PM Notes Manager (`notes_set` / `cb_notes_page <page>`).
    pub async fn show_notes_manager(
        &self,
        user_id: i64,
        page: usize,
        target: Option<&EditTarget>,
        chat_id: i64,
    ) {
        let notes = self.db.list_rich_notes(user_id).await.unwrap_or_default();
        let total = notes.len();
        let max_pages = ((total.max(1) - 1) / ITEMS_PER_PAGE) + 1;
        let cur_page = page.min(max_pages.saturating_sub(1));
        let start = cur_page * ITEMS_PER_PAGE;
        let slice = notes.iter().skip(start).take(ITEMS_PER_PAGE);

        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut pair: Vec<Value> = Vec::new();
        for (key, entry) in slice {
            let icon = entry_icon(entry);
            pair.push(json!({
                "text": format!("{icon} {key}"),
                "callback_data": format!("aturkatakuncinotes {key}")
            }));
            if pair.len() == 2 {
                rows.push(std::mem::take(&mut pair));
            }
        }
        if !pair.is_empty() {
            rows.push(pair);
        }

        if max_pages > 1 {
            let prev_page = if cur_page == 0 { max_pages - 1 } else { cur_page - 1 };
            let next_page = (cur_page + 1) % max_pages;
            rows.push(vec![
                json!({"text": "«", "callback_data": format!("cb_notes_page {prev_page}")}),
                json!({"text": format!("{}/{max_pages}", cur_page + 1), "callback_data": "ignore"}),
                json!({"text": "»", "callback_data": format!("cb_notes_page {next_page}")}),
            ]);
        }

        let mut action_row = vec![json!({"text": "➕ Tambah", "callback_data": "cb_tambah_notes"})];
        if total > 0 {
            action_row
                .push(json!({"text": "🗑 Hapus semua", "callback_data": "deleteall_katakuci_notes"}));
        }
        rows.push(action_row);
        rows.push(vec![
            json!({"text": "📖 Panduan Tombol", "callback_data": "notes_guide"}),
            json!({"text": "🔙 Kembali", "callback_data": "setting_ubot"}),
        ]);

        let html = if total == 0 {
            "📝 <b>Setting Notes</b>\n\n\
             Belum ada note tersimpan.\n\
             Tekan <b>➕ Tambah</b> untuk membuat note teks, media (foto/video/file), tombol URL, atau tombol callback (<code>#nama_note</code>)."
                .to_string()
        } else {
            format!(
                "📝 <b>Setting Notes</b> (Total: <code>{total}</code>)\n\n\
                 • 📝 = teks biasa | 🔘 = tombol | 🖼️ = media\n\
                 • Panggil di chat manapun: <code>.get &lt;nama&gt;</code> atau <code>.sget &lt;nama&gt;</code>\n\n\
                 <i>Pilih kata kunci note untuk Edit, Lihat preview, atau Hapus:</i>"
            )
        };
        let markup = json!({ "inline_keyboard": rows });

        if let Some(t) = target {
            self.edit_target_html(t, &html, Some(markup)).await;
        } else {
            let _ = self.send_html_with_markup(chat_id, &html, Some(markup)).await;
        }
    }

    /// Show single-note management screen (`aturkatakuncinotes <key>`).
    pub async fn show_note_detail(&self, user_id: i64, key: &str, target: &EditTarget) {
        let Some(note) = self.db.get_rich_note(user_id, key).await.ok().flatten() else {
            self.show_notes_manager(user_id, 0, Some(target), 0).await;
            return;
        };
        let safe_key = escape_html(key);
        let detail_body = format_entry_detail_body(&note);
        let html = format!(
            "📝 <b>Detail Note:</b> <code>{safe_key}</code>\n\n\
             • <b>Tipe:</b> <code>{}</code>\n\
             • <b>Tombol:</b> <code>{}</code>\n\
             • <b>Panggil:</b> <code>.get {safe_key}</code> / <code>.sget {safe_key}</code>\n\n\
             {detail_body}",
            note.type_label(),
            if note.buttons.is_empty() {
                "Tidak ada".to_string()
            } else {
                format!("{} tombol", note.buttons.len())
            },
        );
        let markup = json!({
            "inline_keyboard": [
                [
                    {"text": "📨 Edit", "callback_data": format!("cbaddpesannotes {key}")},
                    {"text": "👀 Lihat", "callback_data": format!("cblihatnotes {key}")}
                ],
                [
                    {"text": "🗑️ Hapus", "callback_data": format!("cbrmpesannotesyesno {key}")}
                ],
                [
                    {"text": "🔙 Kembali", "callback_data": "notes_set"}
                ]
            ]
        });
        self.edit_target_html(target, &html, Some(markup)).await;
    }

    // ==================== FILTER MANAGER ====================

    pub async fn show_filters_manager(
        &self,
        user_id: i64,
        page: usize,
        target: Option<&EditTarget>,
        chat_id: i64,
    ) {
        let filters = self.db.list_rich_filters(user_id).await.unwrap_or_default();
        let total = filters.len();
        let max_pages = ((total.max(1) - 1) / ITEMS_PER_PAGE) + 1;
        let cur_page = page.min(max_pages.saturating_sub(1));
        let start = cur_page * ITEMS_PER_PAGE;
        let slice = filters.iter().skip(start).take(ITEMS_PER_PAGE);

        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut pair: Vec<Value> = Vec::new();
        for (key, entry) in slice {
            let icon = entry_icon(entry);
            pair.push(json!({
                "text": format!("{icon} {key}"),
                "callback_data": format!("aturfilter {key}")
            }));
            if pair.len() == 2 {
                rows.push(std::mem::take(&mut pair));
            }
        }
        if !pair.is_empty() {
            rows.push(pair);
        }

        if max_pages > 1 {
            let prev_page = if cur_page == 0 { max_pages - 1 } else { cur_page - 1 };
            let next_page = (cur_page + 1) % max_pages;
            rows.push(vec![
                json!({"text": "«", "callback_data": format!("cb_filter_page {prev_page}")}),
                json!({"text": format!("{}/{max_pages}", cur_page + 1), "callback_data": "ignore"}),
                json!({"text": "»", "callback_data": format!("cb_filter_page {next_page}")}),
            ]);
        }

        let mut action_row = vec![json!({"text": "➕ Tambah", "callback_data": "cb_tambah_filter"})];
        if total > 0 {
            action_row.push(json!({"text": "🗑 Hapus semua", "callback_data": "deleteall_filter"}));
        }
        rows.push(action_row);
        rows.push(vec![
            json!({"text": "📖 Panduan Tombol", "callback_data": "filter_guide"}),
            json!({"text": "🔙 Kembali", "callback_data": "setting_ubot"}),
        ]);

        let html = if total == 0 {
            "🎯 <b>Setting Filter</b>\n\n\
             Belum ada filter aktif.\n\
             Tekan <b>➕ Tambah</b> untuk membuat filter otomatis dengan teks, media (foto/video/GIF/file/stiker), tombol URL, atau tombol callback."
                .to_string()
        } else {
            format!(
                "🎯 <b>Setting Filter</b> (Total: <code>{total}</code>)\n\n\
                 • 📝 = teks biasa | 🔘 = tombol | 🖼️ = media\n\
                 • Otomatis membalas saat ada pesan mengandung kata kunci.\n\n\
                 <i>Pilih kata kunci filter untuk Edit, Lihat preview, atau Hapus:</i>"
            )
        };
        let markup = json!({ "inline_keyboard": rows });

        if let Some(t) = target {
            self.edit_target_html(t, &html, Some(markup)).await;
        } else {
            let _ = self.send_html_with_markup(chat_id, &html, Some(markup)).await;
        }
    }

    pub async fn show_filter_detail(&self, user_id: i64, key: &str, target: &EditTarget) {
        let Some(entry) = self.db.get_rich_filter(user_id, key).await.ok().flatten() else {
            self.show_filters_manager(user_id, 0, Some(target), 0).await;
            return;
        };
        let safe_key = escape_html(key);
        let detail_body = format_entry_detail_body(&entry);
        let html = format!(
            "🎯 <b>Detail Filter:</b> <code>{safe_key}</code>\n\n\
             • <b>Tipe:</b> <code>{}</code>\n\
             • <b>Tombol:</b> <code>{}</code>\n\n\
             {detail_body}",
            entry.type_label(),
            if entry.buttons.is_empty() {
                "Tidak ada".to_string()
            } else {
                format!("{} tombol", entry.buttons.len())
            },
        );
        let markup = json!({
            "inline_keyboard": [
                [
                    {"text": "📨 Edit", "callback_data": format!("cbaddpesanfilter {key}")},
                    {"text": "👀 Lihat", "callback_data": format!("cblihatfilter {key}")}
                ],
                [
                    {"text": "🗑️ Hapus", "callback_data": format!("cbrmfilteryesno {key}")}
                ],
                [
                    {"text": "🔙 Kembali", "callback_data": "filter_set"}
                ]
            ]
        });
        self.edit_target_html(target, &html, Some(markup)).await;
    }

    // ==================== PM PERMIT MANAGER ====================

    pub async fn show_pmpermit_manager(
        &self,
        user_id: i64,
        target: Option<&EditTarget>,
        chat_id: i64,
    ) {
        let on = self.clients.hot_cache().is_pmpermit_enabled(user_id);
        let custom = self.db.get_pmpermit_entry(user_id).await.ok().flatten();
        let tpl_summary = match &custom {
            Some(entry) => format!(
                "• <b>Tipe Pesan:</b> <code>{}</code>\n• <b>Tombol:</b> <code>{}</code>\n\n{}",
                entry.type_label(),
                if entry.buttons.is_empty() {
                    "Tidak ada".to_string()
                } else {
                    format!("{} tombol", entry.buttons.len())
                },
                format_entry_detail_body(entry)
            ),
            None => "• <b>Tipe Pesan:</b> <code>Default</code>\n• <i>Belum diatur pesan custom (memakai pesan standar PM Security).</i>".to_string(),
        };

        let html = format!(
            "🛡️ <b>Setting PM Permit</b>\n\n\
             • <b>Status:</b> <code>{}</code>\n\
             • <b>Batas Peringatan:</b> <code>5x</code> (otomatis blokir di peringatan ke-5)\n\
             • Ketik <code>.ok</code> di PM untuk menyetujui &amp; membersihkan pesan bekas PM Permit.\n\n\
             {tpl_summary}",
            if on { "AKTIF ✅" } else { "NONAKTIF ❌" }
        );
        let mut rows = vec![
            vec![json!({
                "text": if on { "❌ Matikan PM Permit" } else { "✅ Aktifkan PM Permit" },
                "callback_data": "pmpermit_toggle_pm"
            })],
            vec![
                json!({"text": "📨 Edit Pesan/Media", "callback_data": "pmpermit_edit_content"}),
                json!({"text": "👀 Lihat Preview", "callback_data": "pmpermit_preview"}),
            ],
        ];
        if custom.is_some() {
            rows.push(vec![
                json!({"text": "🔄 Reset Default", "callback_data": "pmpermit_reset_tpl"}),
                json!({"text": "📖 Panduan Tombol", "callback_data": "pmpermit_guide"}),
            ]);
        } else {
            rows.push(vec![json!({"text": "📖 Panduan Tombol", "callback_data": "pmpermit_guide"})]);
        }
        rows.push(vec![json!({"text": "🔙 Kembali", "callback_data": "setting_ubot"})]);

        let markup = json!({ "inline_keyboard": rows });
        if let Some(t) = target {
            self.edit_target_html(t, &html, Some(markup)).await;
        } else {
            let _ = self.send_html_with_markup(chat_id, &html, Some(markup)).await;
        }
    }

    // ==================== UNIFIED LIVE PREVIEW IN BOT PM ====================

    /// Send a live preview of any `NoteEntry` (Note, Filter, or PM Permit) with REAL media & REAL inline buttons!
    pub async fn send_entry_preview_in_pm(
        &self,
        chat_id: i64,
        owner_uid: i64,
        viewer_name: &str,
        viewer_uname: &str,
        entry: &NoteEntry,
        fallback_title: &str,
        cb_prefix: &str,
        warn_sample: Option<&str>,
    ) {
        let mut rendered = apply_note_placeholders(
            &entry.content,
            viewer_name,
            viewer_name,
            viewer_uname,
            owner_uid,
        );
        if let Some(w) = warn_sample {
            let had_placeholder = entry.content.contains("{warn}") || entry.content.contains("{warns}");
            rendered = rendered.replace("{warn}", w).replace("{warns}", w);
            if !had_placeholder {
                if !rendered.trim().is_empty() {
                    rendered.push_str(&format!("\n\n<i>Peringatan {w}</i>"));
                } else {
                    rendered = format!("<i>Peringatan {w}</i>");
                }
            }
        }

        let mut kb = build_inline_keyboard_with_cb(&entry.buttons, owner_uid, 0, 0, cb_prefix);
        if warn_sample.is_some() {
            kb = append_pmpermit_action_row(kb, owner_uid, 0);
        }

        if let (Some(mt), Some(fid)) = (entry.media_type.as_deref(), entry.file_id.as_deref()) {
            if let Err(err) = self
                .send_cached_media_note(chat_id, mt, fid, &rendered, kb)
                .await
            {
                warn!(owner_uid, error = %err, "Failed sending media preview in Bot PM");
                let _ = self
                    .send_html(
                        chat_id,
                        &format!(
                            "⚠️ Gagal menampilkan preview media/tombol: <code>{}</code>\n\
                             Pastikan URL tombol valid (contoh: <code>https://t.me/username</code>).",
                            escape_html(&err)
                        ),
                    )
                    .await;
            }
            return;
        }

        let text_body = if rendered.trim().is_empty() {
            fallback_title.to_string()
        } else {
            rendered
        };

        if let Err(html_err) = self
            .send_html_with_markup_checked(chat_id, &text_body, kb.clone())
            .await
        {
            // Fallback to plain text (KEEPING reply_markup!) in case user wrote unescaped `<` or `&`
            let mut payload = json!({
                "chat_id": chat_id,
                "text": text_body,
                "disable_web_page_preview": true
            });
            if let Some(rm) = kb {
                payload["reply_markup"] = rm;
            }
            match self
                .http
                .post(self.api_url("sendMessage"))
                .json(&payload)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => {
                    let body = r.text().await.unwrap_or_default();
                    warn!(owner_uid, html_err = %html_err, plain_err = %body, "Failed sending note preview");
                    let _ = self
                        .send_html(
                            chat_id,
                            &format!(
                                "⚠️ Gagal mengirim preview (cek format URL tombol):\n<code>{}</code>",
                                escape_html(&body)
                            ),
                        )
                        .await;
                }
                Err(e) => {
                    warn!(owner_uid, error = %e, "Network error sending preview");
                }
            }
        }
    }

    pub async fn send_note_preview_in_pm(
        &self,
        chat_id: i64,
        owner_uid: i64,
        viewer_name: &str,
        viewer_uname: &str,
        key: &str,
    ) {
        let Some(note) = self.db.get_rich_note(owner_uid, key).await.ok().flatten() else {
            let _ = self
                .send_html(
                    chat_id,
                    &format!("⚠️ Note <code>{}</code> tidak ditemukan.", escape_html(key)),
                )
                .await;
            return;
        };
        self.send_entry_preview_in_pm(
            chat_id,
            owner_uid,
            viewer_name,
            viewer_uname,
            &note,
            &format!("📝 {key}"),
            "call_notes_sample",
            None,
        )
        .await;
    }

    pub async fn send_filter_preview_in_pm(
        &self,
        chat_id: i64,
        owner_uid: i64,
        viewer_name: &str,
        viewer_uname: &str,
        key: &str,
    ) {
        let Some(entry) = self.db.get_rich_filter(owner_uid, key).await.ok().flatten() else {
            let _ = self
                .send_html(
                    chat_id,
                    &format!("⚠️ Filter <code>{}</code> tidak ditemukan.", escape_html(key)),
                )
                .await;
            return;
        };
        self.send_entry_preview_in_pm(
            chat_id,
            owner_uid,
            viewer_name,
            viewer_uname,
            &entry,
            &format!("🎯 {key}"),
            "call_filter_sample",
            None,
        )
        .await;
    }

    pub async fn send_pmpermit_preview_in_pm(
        &self,
        chat_id: i64,
        owner_uid: i64,
        viewer_name: &str,
        viewer_uname: &str,
    ) {
        let entry = self
            .db
            .get_pmpermit_entry(owner_uid)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| NoteEntry {
                content: "🛡️ <b>PM Security</b> (Peringatan <code>{warn}</code>)\n\n\
                          Halo {mention}! Pemilik akun mengaktifkan perlindungan PM. Mohon tunggu persetujuan dan jangan spam."
                    .to_string(),
                buttons: vec![],
                media_type: None,
                file_id: None,
            });
        self.send_entry_preview_in_pm(
            chat_id,
            owner_uid,
            viewer_name,
            viewer_uname,
            &entry,
            "🛡️ PM Security",
            "call_notes_sample",
            Some("1/5"),
        )
        .await;
    }

    async fn send_cached_media_note(
        &self,
        chat_id: i64,
        media_type: &str,
        file_id: &str,
        caption_html: &str,
        markup: Option<Value>,
    ) -> Result<(), String> {
        let (method, field) = match media_type {
            "photo" => ("sendPhoto", "photo"),
            "video" => ("sendVideo", "video"),
            "animation" => ("sendAnimation", "animation"),
            "sticker" => ("sendSticker", "sticker"),
            _ => ("sendDocument", "document"),
        };
        let mut payload = json!({
            "chat_id": chat_id,
            field: file_id,
        });
        if media_type != "sticker" && !caption_html.trim().is_empty() {
            payload["caption"] = json!(caption_html);
            payload["parse_mode"] = json!("HTML");
        }
        if let Some(rm) = markup {
            payload["reply_markup"] = rm;
        }
        let resp = self
            .http
            .post(self.api_url(method))
            .json(&payload)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            return Ok(());
        }
        let first_err = resp.text().await.unwrap_or_default();
        // Retry without parse_mode in case caption had unescaped `<` / `&` (KEEPING reply_markup!)
        if payload.as_object_mut().and_then(|m| m.remove("parse_mode")).is_some() {
            let retry = self
                .http
                .post(self.api_url(method))
                .json(&payload)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if retry.status().is_success() {
                return Ok(());
            }
            return Err(retry.text().await.unwrap_or(first_err));
        }
        Err(first_err)
    }

    // ==================== UNIFIED INLINE RESULTS (NOTES, FILTERS, PMPERMIT) ====================

    fn build_inline_entry_result(
        id_prefix: &str,
        title: &str,
        entry: &NoteEntry,
        rendered_html: String,
        kb: Option<Value>,
    ) -> Vec<Value> {
        if let (Some(mt), Some(fid)) = (entry.media_type.as_deref(), entry.file_id.as_deref()) {
            let mut item = match mt {
                "photo" => json!({
                    "type": "photo",
                    "id": format!("{id_prefix}_p"),
                    "photo_file_id": fid,
                    "title": title,
                    "caption": rendered_html,
                    "parse_mode": "HTML"
                }),
                "video" => json!({
                    "type": "video",
                    "id": format!("{id_prefix}_v"),
                    "video_file_id": fid,
                    "title": title,
                    "caption": rendered_html,
                    "parse_mode": "HTML"
                }),
                "animation" => json!({
                    "type": "mpeg4_gif",
                    "id": format!("{id_prefix}_g"),
                    "mpeg4_file_id": fid,
                    "title": title,
                    "caption": rendered_html,
                    "parse_mode": "HTML"
                }),
                "sticker" => json!({
                    "type": "sticker",
                    "id": format!("{id_prefix}_s"),
                    "sticker_file_id": fid
                }),
                _ => json!({
                    "type": "document",
                    "id": format!("{id_prefix}_d"),
                    "document_file_id": fid,
                    "title": title,
                    "caption": rendered_html,
                    "parse_mode": "HTML"
                }),
            };
            if let Some(rm) = kb {
                item["reply_markup"] = rm;
            }
            return vec![item];
        }

        let mut art = json!({
            "type": "article",
            "id": format!("{id_prefix}_t"),
            "title": title,
            "description": entry.type_label(),
            "input_message_content": {
                "message_text": if rendered_html.trim().is_empty() { title.to_string() } else { rendered_html },
                "parse_mode": "HTML",
                "disable_web_page_preview": true
            }
        });
        if let Some(rm) = kb {
            art["reply_markup"] = rm;
        }
        vec![art]
    }

    /// Build Telegram Bot API InlineQueryResult for `notes_buttonsample ...`!
    pub async fn build_inline_note_result(
        &self,
        owner_uid: i64,
        me_name: &str,
        rest: &str,
    ) -> Vec<Value> {
        let parts: Vec<&str> = rest.splitn(6, '|').collect();
        let key = parts.first().copied().unwrap_or("").trim().to_ascii_lowercase();
        let orig_mid = parts.get(1).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
        let chat_id = parts.get(2).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        let peer_id = parts.get(3).and_then(|s| s.parse::<i64>().ok()).unwrap_or(owner_uid);
        let peer_uname = parts.get(4).copied().unwrap_or("-");
        let peer_name = parts.get(5).copied().unwrap_or(me_name);

        let Some(note) = self.db.get_rich_note(owner_uid, &key).await.ok().flatten() else {
            return vec![];
        };

        let rendered = apply_note_placeholders(&note.content, me_name, peer_name, peer_uname, peer_id);
        let kb = build_note_inline_keyboard(&note.buttons, owner_uid, orig_mid, chat_id);
        Self::build_inline_entry_result(&format!("note_{key}"), &format!("📝 Note: {key}"), &note, rendered, kb)
    }

    /// Build Telegram Bot API InlineQueryResult for `filter_buttonsample ...`!
    pub async fn build_inline_filter_result(
        &self,
        owner_uid: i64,
        me_name: &str,
        rest: &str,
    ) -> Vec<Value> {
        let parts: Vec<&str> = rest.splitn(6, '|').collect();
        let key = parts.first().copied().unwrap_or("").trim().to_ascii_lowercase();
        let orig_mid = parts.get(1).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
        let chat_id = parts.get(2).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        let peer_id = parts.get(3).and_then(|s| s.parse::<i64>().ok()).unwrap_or(owner_uid);
        let peer_uname = parts.get(4).copied().unwrap_or("-");
        let peer_name = parts.get(5).copied().unwrap_or(me_name);

        let Some(entry) = self.db.get_rich_filter(owner_uid, &key).await.ok().flatten() else {
            return vec![];
        };

        let rendered = apply_note_placeholders(&entry.content, me_name, peer_name, peer_uname, peer_id);
        let kb = build_inline_keyboard_with_cb(
            &entry.buttons,
            owner_uid,
            orig_mid,
            chat_id,
            "call_filter_sample",
        );
        Self::build_inline_entry_result(&format!("flt_{key}"), &format!("🎯 Filter: {key}"), &entry, rendered, kb)
    }

    /// Build Telegram Bot API InlineQueryResult for `pmpermit ...` (supports custom media, buttons, & `{warn}`!)
    pub async fn build_inline_pmpermit_result(
        &self,
        from_id: i64,
        me_name: &str,
        rest: &str,
    ) -> Vec<Value> {
        // New pipe format: `pmpermit <owner_uid>|<warns>|<max_warns>|<peer_uid>|<peer_uname>|<peer_name>`
        // Legacy space format: `pmpermit <owner_uid> <warns>`
        let (owner_uid, warns, max_warns, peer_id, peer_uname, peer_name) = if rest.contains('|') {
            let parts: Vec<&str> = rest.splitn(6, '|').collect();
            (
                parts.first().and_then(|s| s.parse::<i64>().ok()).unwrap_or(from_id),
                parts.get(1).copied().unwrap_or("1"),
                parts.get(2).copied().unwrap_or("5"),
                parts.get(3).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0),
                parts.get(4).copied().unwrap_or("-"),
                parts.get(5).copied().unwrap_or("User"),
            )
        } else {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            (
                parts.first().and_then(|s| s.parse::<i64>().ok()).unwrap_or(from_id),
                parts.get(1).copied().unwrap_or("1"),
                "5",
                0,
                "-",
                "User",
            )
        };

        let warn_badge = format!("{warns}/{max_warns}");
        if let Ok(Some(entry)) = self.db.get_pmpermit_entry(owner_uid).await {
            let had_warn = entry.content.contains("{warn}") || entry.content.contains("{warns}");
            let mut rendered =
                apply_note_placeholders(&entry.content, me_name, peer_name, peer_uname, peer_id)
                    .replace("{warn}", &warn_badge)
                    .replace("{warns}", &warn_badge);
            if !had_warn {
                if !rendered.trim().is_empty() {
                    rendered.push_str(&format!("\n\n<i>Peringatan {warn_badge}</i>"));
                } else {
                    rendered = format!("<i>Peringatan {warn_badge}</i>");
                }
            }
            let kb = append_pmpermit_action_row(
                build_note_inline_keyboard(&entry.buttons, owner_uid, 0, 0),
                owner_uid,
                peer_id,
            );
            return Self::build_inline_entry_result(
                &format!("pmp_{warns}"),
                &format!("🛡️ PM Security ({warn_badge})"),
                &entry,
                rendered,
                kb,
            );
        }

        let default_html = format!(
            "🛡️ <b>PM Security</b> (Peringatan <code>{warn_badge}</code>)\n\n\
             Halo {}, pemilik akun mengaktifkan perlindungan PM. Mohon tunggu persetujuan dan jangan spam.",
            escape_html(peer_name)
        );
        let default_entry = NoteEntry {
            content: default_html.clone(),
            ..Default::default()
        };
        let default_kb = append_pmpermit_action_row(None, owner_uid, peer_id);
        Self::build_inline_entry_result(
            &format!("pmp_{warns}"),
            &format!("🛡️ PM Security ({warn_badge})"),
            &default_entry,
            default_html,
            default_kb,
        )
    }

    // ==================== LIVE CALLBACK NOTE/FILTER SWITCHING ====================

    pub async fn handle_call_entry_sample(
        &self,
        cb_id: &str,
        actor_id: i64,
        actor_name: &str,
        actor_uname: &str,
        rest: &str,
        target: &EditTarget,
        prefer_filter: bool,
    ) {
        let segs: Vec<&str> = rest.split_whitespace().collect();
        let Some(owner_uid) = segs.first().and_then(|s| s.parse::<i64>().ok()) else {
            self.answer_callback(cb_id, "⚠️ Callback tidak valid.", true).await;
            return;
        };
        let Some(raw_target) = segs.get(1) else {
            self.answer_callback(cb_id, "⚠️ Target kosong.", true).await;
            return;
        };
        let orig_mid = segs.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
        let orig_cid = segs.get(3).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        let target_key = raw_target.trim_start_matches('#').to_ascii_lowercase();

        let (entry_opt, cb_prefix) = if prefer_filter {
            if let Ok(Some(f)) = self.db.get_rich_filter(owner_uid, &target_key).await {
                (Some(f), "call_filter_sample")
            } else {
                (
                    self.db.get_rich_note(owner_uid, &target_key).await.ok().flatten(),
                    "call_notes_sample",
                )
            }
        } else if let Ok(Some(n)) = self.db.get_rich_note(owner_uid, &target_key).await {
            (Some(n), "call_notes_sample")
        } else {
            (
                self.db.get_rich_filter(owner_uid, &target_key).await.ok().flatten(),
                "call_filter_sample",
            )
        };

        let Some(note) = entry_opt else {
            self.answer_callback(
                cb_id,
                &format!("⚠️ '{target_key}' tidak ditemukan!"),
                true,
            )
            .await;
            return;
        };

        self.answer_callback(cb_id, "", false).await;

        let rendered = apply_note_placeholders(
            &note.content,
            actor_name,
            actor_name,
            actor_uname,
            actor_id,
        );
        let kb = build_inline_keyboard_with_cb(&note.buttons, owner_uid, orig_mid, orig_cid, cb_prefix);

        if let (Some(mt), Some(fid)) = (note.media_type.as_deref(), note.file_id.as_deref()) {
            if mt != "sticker" {
                let mut media_obj = json!({
                    "type": mt,
                    "media": fid,
                    "caption": rendered,
                    "parse_mode": "HTML"
                });
                let mut payload = match target {
                    EditTarget::Chat { chat_id, message_id } => json!({
                        "chat_id": chat_id,
                        "message_id": message_id,
                        "media": media_obj
                    }),
                    EditTarget::Inline(inline_id) => json!({
                        "inline_message_id": inline_id,
                        "media": media_obj
                    }),
                };
                if let Some(rm) = &kb {
                    payload["reply_markup"] = rm.clone();
                }
                let ok = self
                    .http
                    .post(self.api_url("editMessageMedia"))
                    .json(&payload)
                    .send()
                    .await
                    .map(|r| r.status().is_success())
                    .unwrap_or(false);
                if ok {
                    return;
                }
                media_obj.as_object_mut().map(|m| m.remove("parse_mode"));
                payload["media"] = media_obj;
                let _ = self
                    .http
                    .post(self.api_url("editMessageMedia"))
                    .json(&payload)
                    .send()
                    .await;
                return;
            }
        }

        let text_body = if rendered.trim().is_empty() {
            format!("📝 {target_key}")
        } else {
            rendered
        };
        if self
            .edit_target_html_checked(target, &text_body, kb.clone())
            .await
            .is_err()
        {
            let mut plain_payload = match target {
                EditTarget::Chat { chat_id, message_id } => json!({
                    "chat_id": chat_id,
                    "message_id": message_id,
                    "text": text_body,
                    "disable_web_page_preview": true
                }),
                EditTarget::Inline(inline_id) => json!({
                    "inline_message_id": inline_id,
                    "text": text_body,
                    "disable_web_page_preview": true
                }),
            };
            if let Some(rm) = &kb {
                plain_payload["reply_markup"] = rm.clone();
            }
            let ok = self
                .http
                .post(self.api_url("editMessageText"))
                .json(&plain_payload)
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if !ok {
                let mut cap_payload = match target {
                    EditTarget::Chat { chat_id, message_id } => json!({
                        "chat_id": chat_id,
                        "message_id": message_id,
                        "caption": text_body,
                        "parse_mode": "HTML"
                    }),
                    EditTarget::Inline(inline_id) => json!({
                        "inline_message_id": inline_id,
                        "caption": text_body,
                        "parse_mode": "HTML"
                    }),
                };
                if let Some(rm) = kb {
                    cap_payload["reply_markup"] = rm;
                }
                let _ = self
                    .http
                    .post(self.api_url("editMessageCaption"))
                    .json(&cap_payload)
                    .send()
                    .await;
            }
        }
    }

    // ==================== BOT PM STATEFUL EDITOR ====================

    /// Handle Bot PM stateful interactive messages (Notes, Filters, PM Permit, Prefix).
    pub async fn handle_note_editor_message(&self, msg: &Value, chat_id: i64, user_id: i64) -> bool {
        let Some(state) = self.note_editor_states.get(&user_id).map(|e| e.0.clone()) else {
            return false;
        };

        let text_opt = msg.get("text").and_then(|v| v.as_str());
        if let Some(t) = text_opt {
            let trimmed = t.trim();
            if trimmed.eq_ignore_ascii_case("/cancel") || trimmed.eq_ignore_ascii_case("batal") {
                self.note_editor_states.remove(&user_id);
                let _ = self.send_html(chat_id, "❌ Aksi dibatalkan.").await;
                match state {
                    NoteEditorState::AwaitNewFilterName | NoteEditorState::AwaitFilterContent { .. } => {
                        self.show_filters_manager(user_id, 0, None, chat_id).await;
                    }
                    NoteEditorState::AwaitPmPermitContent => {
                        self.show_pmpermit_manager(user_id, None, chat_id).await;
                    }
                    NoteEditorState::AwaitNewPrefix => {
                        self.show_setting_ubot(user_id, None, chat_id).await;
                    }
                    _ => {
                        self.show_notes_manager(user_id, 0, None, chat_id).await;
                    }
                }
                return true;
            }
            if trimmed.starts_with('/') {
                self.note_editor_states.remove(&user_id);
                return false;
            }
        }

        match state {
            NoteEditorState::AwaitNewNoteName => {
                let Some(raw) = text_opt else {
                    let _ = self
                        .send_html(chat_id, "⚠️ Kirim 1 kata sebagai nama note (atau ketik <code>/cancel</code>).")
                        .await;
                    return true;
                };
                let key = match sanitize_note_key(raw) {
                    Ok(k) => k,
                    Err(e) => {
                        let _ = self
                            .send_html(chat_id, &format!("⚠️ {e}\nCoba kirim nama lain atau <code>/cancel</code>."))
                            .await;
                        return true;
                    }
                };
                self.note_editor_states.insert(
                    user_id,
                    (NoteEditorState::AwaitNoteContent { name: key.clone() }, Instant::now()),
                );
                let markup = json!({
                    "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "notes_cancel_input"}]]
                });
                let _ = self
                    .send_html_with_markup(
                        chat_id,
                        &format!(
                            "📝 Kata kunci: <code>{}</code>\n\n\
                             Sekarang kirim <b>isi note</b> (teks, foto, video, GIF, dokumen, atau stiker).\n\n\
                             <b>Cara tambah tombol:</b>\n\
                             • URL: <code>[Channel](buttonurl:https://t.me/riaa_userbot)</code>\n\
                             • Sejajar: <code>[Kiri](buttonurl:https://a.com:same) [Kanan](buttonurl:https://b.com)</code>\n\
                             • Callback ke note lain: <code>[Menu 2](buttonurl:#menu2)</code>\n\
                             • Tombol tutup: <code>[Tutup](buttonurl:close)</code>",
                            escape_html(&key)
                        ),
                        Some(markup),
                    )
                    .await;
                true
            }

            NoteEditorState::AwaitNoteContent { name } => {
                let Some(entry) = parse_editor_message_to_entry(msg) else {
                    let _ = self
                        .send_html(chat_id, "⚠️ Kirim teks atau media (foto/video/GIF/dokumen/stiker) untuk isi note.")
                        .await;
                    return true;
                };
                self.note_editor_states.remove(&user_id);

                match self.db.save_rich_note(user_id, &name, &entry).await {
                    Ok(_) => {
                        let safe_name = escape_html(&name);
                        let markup = json!({
                            "inline_keyboard": [
                                [
                                    {"text": "👀 Lihat Preview", "callback_data": format!("cblihatnotes {name}")},
                                    {"text": "📨 Edit Lagi", "callback_data": format!("cbaddpesannotes {name}")}
                                ],
                                [{"text": "📋 Daftar Notes", "callback_data": "notes_set"}]
                            ]
                        });
                        let _ = self
                            .send_html_with_markup(
                                chat_id,
                                &format!(
                                    "✅ Note <code>{safe_name}</code> berhasil disimpan!\n\n\
                                     • <b>Tipe:</b> <code>{}</code>\n\
                                     • <b>Jumlah Tombol:</b> <code>{}</code>\n\
                                     • Panggil di chat: <code>.get {safe_name}</code> atau <code>.sget {safe_name}</code>",
                                    entry.type_label(),
                                    entry.buttons.len()
                                ),
                                Some(markup),
                            )
                            .await;
                    }
                    Err(e) => {
                        warn!("Failed saving rich note from Bot PM: {e}");
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("❌ Gagal menyimpan note: <code>{}</code>", escape_html(&e.to_string())),
                            )
                            .await;
                    }
                }
                true
            }

            NoteEditorState::AwaitNewFilterName => {
                let Some(raw) = text_opt else {
                    let _ = self
                        .send_html(chat_id, "⚠️ Kirim 1 kata sebagai kata kunci filter (atau ketik <code>/cancel</code>).")
                        .await;
                    return true;
                };
                let key = match sanitize_note_key(raw) {
                    Ok(k) => k,
                    Err(e) => {
                        let _ = self
                            .send_html(chat_id, &format!("⚠️ {e}\nCoba kirim kata lain atau <code>/cancel</code>."))
                            .await;
                        return true;
                    }
                };
                self.note_editor_states.insert(
                    user_id,
                    (NoteEditorState::AwaitFilterContent { name: key.clone() }, Instant::now()),
                );
                let markup = json!({
                    "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "filter_cancel_input"}]]
                });
                let _ = self
                    .send_html_with_markup(
                        chat_id,
                        &format!(
                            "🎯 Kata kunci filter: <code>{}</code>\n\n\
                             Sekarang kirim <b>isi balasan filter</b> (teks, foto, video, GIF, dokumen, atau stiker).\n\n\
                             <b>Cara tambah tombol:</b>\n\
                             • URL: <code>[Channel](buttonurl:https://t.me/riaa_userbot)</code>\n\
                             • Sejajar: <code>[Kiri](buttonurl:https://a.com:same) [Kanan](buttonurl:https://b.com)</code>\n\
                             • Callback: <code>[Info](buttonurl:#katakunci)</code> | <code>[Tutup](buttonurl:close)</code>",
                            escape_html(&key)
                        ),
                        Some(markup),
                    )
                    .await;
                true
            }

            NoteEditorState::AwaitFilterContent { name } => {
                let Some(entry) = parse_editor_message_to_entry(msg) else {
                    let _ = self
                        .send_html(chat_id, "⚠️ Kirim teks atau media (foto/video/GIF/dokumen/stiker) untuk balasan filter.")
                        .await;
                    return true;
                };
                self.note_editor_states.remove(&user_id);

                match self.db.save_rich_filter(user_id, &name, &entry).await {
                    Ok(_) => {
                        self.clients
                            .hot_cache()
                            .set_rich_filter(user_id, name.clone(), entry.clone());
                        let safe_name = escape_html(&name);
                        let markup = json!({
                            "inline_keyboard": [
                                [
                                    {"text": "👀 Lihat Preview", "callback_data": format!("cblihatfilter {name}")},
                                    {"text": "📨 Edit Lagi", "callback_data": format!("cbaddpesanfilter {name}")}
                                ],
                                [{"text": "🎯 Daftar Filter", "callback_data": "filter_set"}]
                            ]
                        });
                        let _ = self
                            .send_html_with_markup(
                                chat_id,
                                &format!(
                                    "✅ Filter <code>{safe_name}</code> berhasil disimpan!\n\n\
                                     • <b>Tipe:</b> <code>{}</code>\n\
                                     • <b>Jumlah Tombol:</b> <code>{}</code>",
                                    entry.type_label(),
                                    entry.buttons.len()
                                ),
                                Some(markup),
                            )
                            .await;
                    }
                    Err(e) => {
                        warn!("Failed saving rich filter from Bot PM: {e}");
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("❌ Gagal menyimpan filter: <code>{}</code>", escape_html(&e.to_string())),
                            )
                            .await;
                    }
                }
                true
            }

            NoteEditorState::AwaitPmPermitContent => {
                let Some(entry) = parse_editor_message_to_entry(msg) else {
                    let _ = self
                        .send_html(chat_id, "⚠️ Kirim teks atau media (foto/video/GIF/dokumen/stiker) untuk pesan PM Permit.")
                        .await;
                    return true;
                };
                self.note_editor_states.remove(&user_id);

                match self.db.set_pmpermit_entry(user_id, &entry).await {
                    Ok(_) => {
                        let markup = json!({
                            "inline_keyboard": [
                                [
                                    {"text": "👀 Lihat Preview", "callback_data": "pmpermit_preview"},
                                    {"text": "📨 Edit Lagi", "callback_data": "pmpermit_edit_content"}
                                ],
                                [{"text": "🛡️ Kembali ke PM Permit", "callback_data": "pmpermit_set"}]
                            ]
                        });
                        let _ = self
                            .send_html_with_markup(
                                chat_id,
                                &format!(
                                    "✅ Pesan PM Permit berhasil diperbarui!\n\n\
                                     • <b>Tipe:</b> <code>{}</code>\n\
                                     • <b>Jumlah Tombol:</b> <code>{}</code>",
                                    entry.type_label(),
                                    entry.buttons.len()
                                ),
                                Some(markup),
                            )
                            .await;
                    }
                    Err(e) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("❌ Gagal menyimpan PM Permit: <code>{}</code>", escape_html(&e.to_string())),
                            )
                            .await;
                    }
                }
                true
            }

            NoteEditorState::AwaitNewPrefix => {
                let Some(raw) = text_opt else {
                    let _ = self
                        .send_html(chat_id, "⚠️ Kirim simbol/emoji prefix (contoh: <code>. - ! ^</code>, emoji <code>👑</code>, atau <code>none</code>).")
                        .await;
                    return true;
                };
                let tokens: Vec<&str> = raw.split_whitespace().collect();
                let prefs = match parse_and_validate_prefixes(&tokens) {
                    Ok(p) => p,
                    Err(msg) => {
                        let _ = self.send_html(chat_id, &format!("⚠️ {msg}")).await;
                        return true;
                    }
                };
                self.note_editor_states.remove(&user_id);
                let _ = self.db.set_prefixes(user_id, &prefs).await;
                self.clients.set_prefixes_cache(user_id, prefs.clone());
                let markup = json!({
                    "inline_keyboard": [[{"text": "🔙 Kembali ke Setting", "callback_data": "setting_ubot"}]]
                });
                let _ = self
                    .send_html_with_markup(
                        chat_id,
                        &format!(
                            "✅ Prefix diperbarui: <code>{}</code>",
                            escape_html(&format_prefixes_display(&prefs))
                        ),
                        Some(markup),
                    )
                    .await;
                true
            }
        }
    }

    // ==================== CALLBACK ROUTER ====================

    pub async fn handle_notes_and_settings_callback(
        &self,
        cb_id: &str,
        data: &str,
        actor_id: i64,
        actor_name: &str,
        actor_uname: &str,
        chat_id: i64,
        target: &EditTarget,
    ) -> bool {
        // 0. PM Permit owner-only Approve / Reject inline buttons
        if let Some(rest) = data.strip_prefix("pmp_approve ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let owner_uid = parts.first().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let peer_uid = parts.get(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            if owner_uid == 0 || actor_id != owner_uid {
                self.answer_callback(
                    cb_id,
                    "⚠️ Hanya pemilik akun yang bisa menekan tombol ini!",
                    true,
                )
                .await;
                return true;
            }
            if peer_uid == 0 {
                self.answer_callback(
                    cb_id,
                    "👀 Ini hanya preview. Di PM asli, tombol ini menyetujui pengirim & membersihkan pesan PM Permit.",
                    true,
                )
                .await;
                return true;
            }
            self.clients.approve_pm_and_cleanup(owner_uid, peer_uid).await;
            if let EditTarget::Inline(inline_id) = target {
                if let Some((cid, mid)) = cilik_plugins::manager::unpack_inline_message_id(inline_id) {
                    let _ = self
                        .clients
                        .delete_messages_for_user(owner_uid, cid, &[mid])
                        .await;
                }
            }
            self.answer_callback(
                cb_id,
                "✅ Pengguna disetujui & pesan PM Permit dibersihkan.",
                false,
            )
            .await;
            return true;
        }
        if let Some(rest) = data.strip_prefix("pmp_reject ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let owner_uid = parts.first().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let peer_uid = parts.get(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            if owner_uid == 0 || actor_id != owner_uid {
                self.answer_callback(
                    cb_id,
                    "⚠️ Hanya pemilik akun yang bisa menekan tombol ini!",
                    true,
                )
                .await;
                return true;
            }
            if peer_uid == 0 {
                self.answer_callback(
                    cb_id,
                    "👀 Ini hanya preview. Di PM asli, tombol ini menolak & memblokir pengirim.",
                    true,
                )
                .await;
                return true;
            }
            let blocked = self.clients.reject_pm_and_block(owner_uid, peer_uid).await;
            if let EditTarget::Inline(inline_id) = target {
                if let Some((cid, mid)) = cilik_plugins::manager::unpack_inline_message_id(inline_id) {
                    let _ = self
                        .clients
                        .delete_messages_for_user(owner_uid, cid, &[mid])
                        .await;
                }
            }
            self.answer_callback(
                cb_id,
                if blocked {
                    "🚫 Pengguna ditolak & diblokir."
                } else {
                    "🚫 Pengguna ditolak (gagal memblokir otomatis)."
                },
                false,
            )
            .await;
            return true;
        }

        // 1. Live callback note/filter switching
        if let Some(rest) = data.strip_prefix("call_notes_sample ") {
            self.handle_call_entry_sample(cb_id, actor_id, actor_name, actor_uname, rest, target, false)
                .await;
            return true;
        }
        if let Some(rest) = data.strip_prefix("call_filter_sample ") {
            self.handle_call_entry_sample(cb_id, actor_id, actor_name, actor_uname, rest, target, true)
                .await;
            return true;
        }

        // 2. Markdown Help formatting toggle
        if let Some(rest) = data.strip_prefix("mrkdwn_user") {
            let close_cb = rest.trim();
            let close_btn = if close_cb.is_empty() {
                format!("close {actor_id}")
            } else {
                format!("close {close_cb}")
            };
            let markup = json!({
                "inline_keyboard": [
                    [{"text": "📝 Markdown & Tombol", "callback_data": format!("mrkdwn_back {close_cb}").trim().to_string()}],
                    [{"text": "Close", "callback_data": close_btn}]
                ]
            });
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(target, USER_FORMATTING_GUIDE_HTML, Some(markup)).await;
            return true;
        }
        if let Some(rest) = data.strip_prefix("mrkdwn_back") {
            let close_cb = rest.trim();
            let close_btn = if close_cb.is_empty() {
                format!("close {actor_id}")
            } else {
                format!("close {close_cb}")
            };
            let markup = json!({
                "inline_keyboard": [
                    [{"text": "👤 User Formatting", "callback_data": format!("mrkdwn_user {close_cb}").trim().to_string()}],
                    [{"text": "Close", "callback_data": close_btn}]
                ]
            });
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(target, MARKDOWN_GUIDE_HTML, Some(markup)).await;
            return true;
        }

        // 3. Static callbacks
        match data {
            "setting_ubot" => {
                self.note_editor_states.remove(&actor_id);
                self.answer_callback(cb_id, "", false).await;
                self.show_setting_ubot(actor_id, Some(target), chat_id).await;
                return true;
            }
            "prefix_set" | "prefix_set_none" | "prefix_reset_default" => {
                if data == "prefix_set_none" {
                    let prefs = vec![String::new()];
                    let _ = self.db.set_prefixes(actor_id, &prefs).await;
                    self.clients.set_prefixes_cache(actor_id, prefs);
                    self.answer_callback(cb_id, "✅ Mode Non-Prefix (None) diaktifkan!", false)
                        .await;
                } else if data == "prefix_reset_default" {
                    let prefs = vec![".".into(), "-".into(), "!".into(), "^".into()];
                    let _ = self.db.set_prefixes(actor_id, &prefs).await;
                    self.clients.set_prefixes_cache(actor_id, prefs);
                    self.answer_callback(cb_id, "✅ Prefix direset ke . - ! ^", false).await;
                } else {
                    self.answer_callback(cb_id, "", false).await;
                }
                let cur = format_prefixes_display(&self.clients.get_prefixes(actor_id));
                let html = format!(
                    "⌨️ <b>Setting Prefix</b>\n\n\
                     • <b>Prefix Aktif:</b> <code>{}</code>\n\n\
                     Tekan <b>✏️ Ubah Prefix</b> untuk mengganti simbol prefix (atau ketik <code>none</code> untuk tanpa prefix).\n\
                     Atau lewat userbot: <code>.setprefix none</code> / <code>setprefix . - ! ^</code>.",
                    escape_html(&cur)
                );
                let markup = json!({
                    "inline_keyboard": [
                        [{"text": "✏️ Ubah Prefix", "callback_data": "prefix_edit"}],
                        [
                            {"text": "🚫 Non-Prefix (None)", "callback_data": "prefix_set_none"},
                            {"text": "🔄 Reset (. - ! ^)", "callback_data": "prefix_reset_default"}
                        ],
                        [{"text": "🔙 Kembali", "callback_data": "setting_ubot"}]
                    ]
                });
                self.edit_target_html(target, &html, Some(markup)).await;
                return true;
            }
            "prefix_edit" => {
                self.note_editor_states
                    .insert(actor_id, (NoteEditorState::AwaitNewPrefix, Instant::now()));
                let markup = json!({
                    "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "setting_ubot"}]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    "⌨️ <b>Ubah Prefix</b>\n\nKirim simbol atau emoji / emoji premium baru dipisahkan spasi (maks 5, contoh: <code>. - ! ^</code> atau <code>👑 ⚡️</code>) atau kirim <code>none</code> untuk tanpa prefix.\nKetik <code>/cancel</code> untuk batal.",
                    Some(markup),
                )
                .await;
                return true;
            }

            // ---- PM PERMIT ----
            "pmpermit_set" | "pmpermit_cancel_input" => {
                self.note_editor_states.remove(&actor_id);
                self.answer_callback(cb_id, "", false).await;
                self.show_pmpermit_manager(actor_id, Some(target), chat_id).await;
                return true;
            }
            "pmpermit_toggle_pm" => {
                let next = !self.clients.hot_cache().is_pmpermit_enabled(actor_id);
                self.clients.hot_cache().set_pmpermit_enabled(actor_id, next);
                let _ = self.db.set_pmpermit_enabled(actor_id, next).await;
                self.answer_callback(
                    cb_id,
                    if next { "🛡️ PM Permit diaktifkan!" } else { "🛡️ PM Permit dimatikan!" },
                    false,
                )
                .await;
                self.show_pmpermit_manager(actor_id, Some(target), chat_id).await;
                return true;
            }
            "pmpermit_edit_content" => {
                self.note_editor_states
                    .insert(actor_id, (NoteEditorState::AwaitPmPermitContent, Instant::now()));
                let markup = json!({
                    "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "pmpermit_cancel_input"}]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    "📨 <b>Edit Pesan PM Permit</b>\n\n\
                     Kirim pesan baru berupa <b>teks, foto, video, GIF, dokumen, atau stiker</b>.\n\n\
                     <b>Variabel yang didukung:</b>\n\
                     <code>{warn}</code> (contoh: <code>1/5</code>), <code>{name}</code>, <code>{mention}</code>, <code>{username}</code>, <code>{me}</code>, <code>{date}</code>, <code>{time}</code>\n\n\
                     <b>Contoh tombol:</b>\n\
                     <code>[Channel](buttonurl:https://t.me/riaa_userbot:same) [Menu](buttonurl:#nama_note)</code>",
                    Some(markup),
                )
                .await;
                return true;
            }
            "pmpermit_preview" => {
                self.answer_callback(cb_id, "👀 Mengirim preview PM Permit...", false).await;
                let dest_chat = if chat_id != 0 { chat_id } else { actor_id };
                self.send_pmpermit_preview_in_pm(dest_chat, actor_id, actor_name, actor_uname)
                    .await;
                return true;
            }
            "pmpermit_reset_tpl" => {
                let _ = self.db.reset_pmpermit_entry(actor_id).await;
                self.answer_callback(cb_id, "🔄 Pesan PM Permit direset ke default!", false)
                    .await;
                self.show_pmpermit_manager(actor_id, Some(target), chat_id).await;
                return true;
            }
            "pmpermit_guide" => {
                let markup = json!({
                    "inline_keyboard": [[{"text": "🔙 Kembali ke PM Permit", "callback_data": "pmpermit_set"}]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    &format!("{MARKDOWN_GUIDE_HTML}\n\n{USER_FORMATTING_GUIDE_HTML}"),
                    Some(markup),
                )
                .await;
                return true;
            }

            // ---- LOGGER ----
            "logger_set" | "logger_toggle_logs" | "logger_toggle_spy" => {
                if data == "logger_toggle_logs" {
                    let (cur, _) = self.clients.hot_cache().logs_and_spy_flags(actor_id);
                    let next = !cur;
                    self.clients.hot_cache().set_logs_enabled(actor_id, next);
                    let _ = self.db.set_user_logs(actor_id, if next { "on" } else { "off" }).await;
                    self.answer_callback(cb_id, "✅ Logs Mention diperbarui!", false).await;
                } else if data == "logger_toggle_spy" {
                    let (_, cur) = self.clients.hot_cache().logs_and_spy_flags(actor_id);
                    let next = !cur;
                    self.clients.hot_cache().set_spy_enabled(actor_id, next);
                    let _ = self.db.set_spy_mode(actor_id, if next { "on" } else { "off" }).await;
                    self.answer_callback(cb_id, "✅ LogDel Spy diperbarui!", false).await;
                } else {
                    self.answer_callback(cb_id, "", false).await;
                }
                let (logs, spy) = self.clients.hot_cache().logs_and_spy_flags(actor_id);
                let html = format!(
                    "🔔 <b>Setting Logger</b>\n\n\
                     • <b>Tag/Mention Logs:</b> <code>{}</code>\n\
                     • <b>LogDel / TTL Spy:</b> <code>{}</code>\n\n\
                     Gunakan <code>.setlogs &lt;group_id&gt;</code> untuk menentukan grup tujuan log.",
                    if logs { "ON ✅" } else { "OFF ❌" },
                    if spy { "ON ✅" } else { "OFF ❌" }
                );
                let markup = json!({
                    "inline_keyboard": [
                        [{"text": format!("🔔 Logs Mention: {}", if logs { "ON ✅" } else { "OFF ❌" }), "callback_data": "logger_toggle_logs"}],
                        [{"text": format!("🕵️ LogDel Spy: {}", if spy { "ON ✅" } else { "OFF ❌" }), "callback_data": "logger_toggle_spy"}],
                        [{"text": "🔙 Kembali", "callback_data": "setting_ubot"}]
                    ]
                });
                self.edit_target_html(target, &html, Some(markup)).await;
                return true;
            }

            // ---- FILTER ----
            "filter_set" | "filter_cancel_input" => {
                self.note_editor_states.remove(&actor_id);
                self.answer_callback(cb_id, "", false).await;
                self.show_filters_manager(actor_id, 0, Some(target), chat_id).await;
                return true;
            }
            "filter_guide" => {
                let markup = json!({
                    "inline_keyboard": [[{"text": "🔙 Kembali ke Filter", "callback_data": "filter_set"}]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    &format!("{MARKDOWN_GUIDE_HTML}\n\n{USER_FORMATTING_GUIDE_HTML}"),
                    Some(markup),
                )
                .await;
                return true;
            }
            "cb_tambah_filter" => {
                self.note_editor_states
                    .insert(actor_id, (NoteEditorState::AwaitNewFilterName, Instant::now()));
                let markup = json!({
                    "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "filter_cancel_input"}]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    "➕ <b>Tambah Filter Baru</b>\n\n\
                     Kirim <b>1 kata</b> sebagai kata pemicu filter (contoh: <code>halo</code> atau <code>list</code>).\n\
                     <i>Ketik <code>/cancel</code> atau tekan Batal untuk membatalkan.</i>",
                    Some(markup),
                )
                .await;
                return true;
            }
            "deleteall_filter" => {
                let markup = json!({
                    "inline_keyboard": [[
                        {"text": "✅ Ya, Hapus Semua", "callback_data": "deleteall_filter_confirm"},
                        {"text": "❌ Batal", "callback_data": "filter_set"}
                    ]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    "⚠️ <b>Konfirmasi Hapus Semua Filter</b>\n\nApakah Anda yakin ingin menghapus <b>seluruh</b> filter Anda?",
                    Some(markup),
                )
                .await;
                return true;
            }
            "deleteall_filter_confirm" => {
                let _ = self.db.delete_all_filters(actor_id).await;
                self.clients.hot_cache().clear_filters(actor_id);
                self.answer_callback(cb_id, "🗑️ Semua filter telah dihapus!", false).await;
                self.show_filters_manager(actor_id, 0, Some(target), chat_id).await;
                return true;
            }

            // ---- NOTES ----
            "notes_set" | "notes_cancel_input" => {
                self.note_editor_states.remove(&actor_id);
                self.answer_callback(cb_id, "", false).await;
                self.show_notes_manager(actor_id, 0, Some(target), chat_id).await;
                return true;
            }
            "notes_guide" => {
                let markup = json!({
                    "inline_keyboard": [[{"text": "🔙 Kembali ke Notes", "callback_data": "notes_set"}]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    &format!("{MARKDOWN_GUIDE_HTML}\n\n{USER_FORMATTING_GUIDE_HTML}"),
                    Some(markup),
                )
                .await;
                return true;
            }
            "cb_tambah_notes" => {
                self.note_editor_states
                    .insert(actor_id, (NoteEditorState::AwaitNewNoteName, Instant::now()));
                let markup = json!({
                    "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "notes_cancel_input"}]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    "➕ <b>Tambah Note Baru</b>\n\n\
                     Kirim <b>1 kata</b> sebagai kata kunci note (contoh: <code>pricelist</code> atau <code>menu</code>).\n\
                     <i>Ketik <code>/cancel</code> atau tekan Batal untuk membatalkan.</i>",
                    Some(markup),
                )
                .await;
                return true;
            }
            "deleteall_katakuci_notes" => {
                let markup = json!({
                    "inline_keyboard": [[
                        {"text": "✅ Ya, Hapus Semua", "callback_data": "deleteall_notes_confirm"},
                        {"text": "❌ Batal", "callback_data": "notes_set"}
                    ]]
                });
                self.answer_callback(cb_id, "", false).await;
                self.edit_target_html(
                    target,
                    "⚠️ <b>Konfirmasi Hapus Semua Notes</b>\n\nApakah Anda yakin ingin menghapus <b>seluruh</b> note Anda?",
                    Some(markup),
                )
                .await;
                return true;
            }
            "deleteall_notes_confirm" => {
                let _ = self.db.delete_all_notes(actor_id).await;
                self.answer_callback(cb_id, "🗑️ Semua note telah dihapus!", false).await;
                self.show_notes_manager(actor_id, 0, Some(target), chat_id).await;
                return true;
            }
            _ => {}
        }

        // 4. Dynamic parameterized callbacks (Notes)
        if let Some(page_str) = data.strip_prefix("cb_notes_page ") {
            let page = page_str.trim().parse::<usize>().unwrap_or(0);
            self.answer_callback(cb_id, "", false).await;
            self.show_notes_manager(actor_id, page, Some(target), chat_id).await;
            return true;
        }
        if let Some(key) = data.strip_prefix("aturkatakuncinotes ") {
            self.answer_callback(cb_id, "", false).await;
            self.show_note_detail(actor_id, key.trim(), target).await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cbaddpesannotes ") {
            let clean_key = key.trim().to_string();
            self.note_editor_states.insert(
                actor_id,
                (NoteEditorState::AwaitNoteContent { name: clean_key.clone() }, Instant::now()),
            );
            let markup = json!({
                "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "notes_cancel_input"}]]
            });
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(
                target,
                &format!(
                    "📨 <b>Edit Note:</b> <code>{}</code>\n\n\
                     Kirim isi baru (teks, foto, video, GIF, dokumen, atau stiker).\n\n\
                     <b>Contoh tombol:</b>\n\
                     <code>[Order](buttonurl:https://t.me/riaa_userbot:same) [Menu 2](buttonurl:#menu2)</code>\n\
                     <code>[Tutup](buttonurl:close)</code>",
                    escape_html(&clean_key)
                ),
                Some(markup),
            )
            .await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cblihatnotes ") {
            self.answer_callback(cb_id, "👀 Mengirim preview note...", false).await;
            let dest_chat = if chat_id != 0 { chat_id } else { actor_id };
            self.send_note_preview_in_pm(dest_chat, actor_id, actor_name, actor_uname, key.trim())
                .await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cbrmpesannotesyesno ") {
            let k = key.trim();
            let markup = json!({
                "inline_keyboard": [[
                    {"text": "✅ Ya, Hapus", "callback_data": format!("cbrmpesannotes {k}")},
                    {"text": "❌ Batal", "callback_data": format!("aturkatakuncinotes {k}")}
                ]]
            });
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(
                target,
                &format!("⚠️ Yakin ingin menghapus note <code>{}</code>?", escape_html(k)),
                Some(markup),
            )
            .await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cbrmpesannotes ") {
            let _ = self.db.delete_note(actor_id, key.trim()).await;
            self.answer_callback(cb_id, "🗑️ Note dihapus!", false).await;
            self.show_notes_manager(actor_id, 0, Some(target), chat_id).await;
            return true;
        }

        // 5. Dynamic parameterized callbacks (Filters)
        if let Some(page_str) = data.strip_prefix("cb_filter_page ") {
            let page = page_str.trim().parse::<usize>().unwrap_or(0);
            self.answer_callback(cb_id, "", false).await;
            self.show_filters_manager(actor_id, page, Some(target), chat_id).await;
            return true;
        }
        if let Some(key) = data.strip_prefix("aturfilter ") {
            self.answer_callback(cb_id, "", false).await;
            self.show_filter_detail(actor_id, key.trim(), target).await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cbaddpesanfilter ") {
            let clean_key = key.trim().to_string();
            self.note_editor_states.insert(
                actor_id,
                (NoteEditorState::AwaitFilterContent { name: clean_key.clone() }, Instant::now()),
            );
            let markup = json!({
                "inline_keyboard": [[{"text": "❌ Batal", "callback_data": "filter_cancel_input"}]]
            });
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(
                target,
                &format!(
                    "📨 <b>Edit Filter:</b> <code>{}</code>\n\n\
                     Kirim isi baru (teks, foto, video, GIF, dokumen, atau stiker).\n\n\
                     <b>Contoh tombol:</b>\n\
                     <code>[Order](buttonurl:https://t.me/riaa_userbot:same) [Menu](buttonurl:#nama_note)</code>",
                    escape_html(&clean_key)
                ),
                Some(markup),
            )
            .await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cblihatfilter ") {
            self.answer_callback(cb_id, "👀 Mengirim preview filter...", false).await;
            let dest_chat = if chat_id != 0 { chat_id } else { actor_id };
            self.send_filter_preview_in_pm(dest_chat, actor_id, actor_name, actor_uname, key.trim())
                .await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cbrmfilteryesno ") {
            let k = key.trim();
            let markup = json!({
                "inline_keyboard": [[
                    {"text": "✅ Ya, Hapus", "callback_data": format!("cbrmfilter {k}")},
                    {"text": "❌ Batal", "callback_data": format!("aturfilter {k}")}
                ]]
            });
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(
                target,
                &format!("⚠️ Yakin ingin menghapus filter <code>{}</code>?", escape_html(k)),
                Some(markup),
            )
            .await;
            return true;
        }
        if let Some(key) = data.strip_prefix("cbrmfilter ") {
            let clean = key.trim();
            let _ = self.db.delete_filter(actor_id, clean).await;
            self.clients.hot_cache().remove_filter(actor_id, clean);
            self.answer_callback(cb_id, "🗑️ Filter dihapus!", false).await;
            self.show_filters_manager(actor_id, 0, Some(target), chat_id).await;
            return true;
        }

        false
    }

    async fn send_html_with_markup_checked(
        &self,
        chat_id: i64,
        html: &str,
        reply_markup: Option<Value>,
    ) -> anyhow::Result<()> {
        let mut payload = json!({
            "chat_id": chat_id,
            "text": html,
            "parse_mode": "HTML",
            "disable_web_page_preview": true
        });
        if let Some(rm) = reply_markup {
            payload["reply_markup"] = rm;
        }
        let resp = self
            .http
            .post(self.api_url("sendMessage"))
            .json(&payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("sendMessage failed: {body}");
        }
        Ok(())
    }

    async fn edit_target_html_checked(
        &self,
        target: &EditTarget,
        html: &str,
        markup: Option<Value>,
    ) -> anyhow::Result<()> {
        let mut payload = match target {
            EditTarget::Chat { chat_id, message_id } => json!({
                "chat_id": chat_id,
                "message_id": message_id,
                "text": html,
                "parse_mode": "HTML",
                "disable_web_page_preview": true
            }),
            EditTarget::Inline(inline_id) => json!({
                "inline_message_id": inline_id,
                "text": html,
                "parse_mode": "HTML",
                "disable_web_page_preview": true
            }),
        };
        if let Some(rm) = markup {
            payload["reply_markup"] = rm;
        }
        let resp = self
            .http
            .post(self.api_url("editMessageText"))
            .json(&payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!("editMessageText failed: {}", resp.status());
        }
        Ok(())
    }
}

fn entry_icon(entry: &NoteEntry) -> &'static str {
    if entry.has_media() {
        "🖼️"
    } else if entry.has_buttons() {
        "🔘"
    } else {
        "📝"
    }
}

/// Append the owner-only `[✅ Approve] [❌ Reject]` row to any PM Permit inline keyboard.
fn append_pmpermit_action_row(kb: Option<Value>, owner_uid: i64, peer_id: i64) -> Option<Value> {
    let action_row = vec![
        json!({
            "text": "✅ Approve",
            "callback_data": format!("pmp_approve {owner_uid} {peer_id}")
        }),
        json!({
            "text": "❌ Reject",
            "callback_data": format!("pmp_reject {owner_uid} {peer_id}")
        }),
    ];
    let mut rows: Vec<Value> = kb
        .as_ref()
        .and_then(|v| v.get("inline_keyboard"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    rows.push(Value::Array(action_row));
    Some(json!({ "inline_keyboard": rows }))
}

fn format_entry_detail_body(entry: &NoteEntry) -> String {
    let preview_raw = if entry.content.is_empty() {
        "(tanpa teks/caption)".to_string()
    } else {
        let mut s: String = entry.content.chars().take(280).collect();
        if entry.content.chars().count() > 280 {
            s.push_str("...");
        }
        s
    };
    let mut out = format!("<b>Isi:</b>\n<code>{}</code>", escape_html(&preview_raw));
    if !entry.buttons.is_empty() {
        let btn_lines = entry
            .buttons
            .iter()
            .map(|b| escape_html(b))
            .collect::<Vec<_>>()
            .join("\n");
        out.push_str(&format!("\n\n<b>Tombol tersimpan:</b>\n<code>{btn_lines}</code>"));
    }
    out
}

/// Extract `(media_type, file_id)` and `[Label](buttonurl:...)` from a Bot API `message` JSON object.
/// Also handles:
/// 1. Telegram `text_link` entities whose URL starts with `buttonurl:` (if client formatted the link).
/// 2. Forwarded messages that already carry an `inline_keyboard` (`reply_markup`) with URL buttons.
fn parse_editor_message_to_entry(msg: &Value) -> Option<NoteEntry> {
    let (media_type, file_id) = extract_bot_api_media(msg);
    let (raw_text, entities_key) = if let Some(t) = msg.get("text").and_then(|v| v.as_str()) {
        (t, "entities")
    } else if let Some(c) = msg.get("caption").and_then(|v| v.as_str()) {
        (c, "caption_entities")
    } else {
        ("", "entities")
    };

    if raw_text.trim().is_empty() && file_id.is_none() {
        return None;
    }

    let reconstructed = reconstruct_bot_api_entities_to_html(raw_text, msg.get(entities_key));
    let (body, mut buttons) = extract_note_buttons(&reconstructed);

    // If user forwarded a message with an existing inline_keyboard, import URL buttons automatically
    if buttons.is_empty() {
        if let Some(rows) = msg
            .pointer("/reply_markup/inline_keyboard")
            .and_then(|v| v.as_array())
        {
            for row in rows {
                let Some(cols) = row.as_array() else {
                    continue;
                };
                let url_cols: Vec<(&str, &str)> = cols
                    .iter()
                    .filter_map(|b| {
                        let lbl = b.get("text").and_then(|v| v.as_str())?.trim();
                        let url = b.get("url").and_then(|v| v.as_str())?.trim();
                        if lbl.is_empty() || url.is_empty() {
                            None
                        } else {
                            Some((lbl, url))
                        }
                    })
                    .collect();
                for (idx, (lbl, url)) in url_cols.iter().enumerate() {
                    let suffix = if idx + 1 < url_cols.len() { ":same" } else { "" };
                    buttons.push(format!("[{lbl}](buttonurl:{url}{suffix})"));
                }
            }
        }
    }

    Some(NoteEntry {
        content: body,
        buttons,
        media_type,
        file_id,
    })
}

/// Convert Bot API `entities` / `caption_entities` (`custom_emoji`, `bold`, `italic`, `underline`,
/// `strikethrough`, `spoiler`, `code`, `pre`, `blockquote`, `expandable_blockquote`, `text_link`,
/// `text_mention`) into properly nested Telegram HTML while converting `buttonurl:` links back into
/// `[Label](buttonurl:...)` so `extract_note_buttons` parses them cleanly.
fn reconstruct_bot_api_entities_to_html(raw: &str, entities_val: Option<&Value>) -> String {
    use cilik_plugins::plugins::{serialize_utf16_spans_to_html, HtmlEntitySpan};

    let Some(entities) = entities_val.and_then(|v| v.as_array()) else {
        return raw.to_string();
    };
    let mut spans: Vec<HtmlEntitySpan> = Vec::new();
    for ent in entities {
        let Some(kind) = ent.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        let offset = ent.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let len = ent.get("length").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        if len == 0 {
            continue;
        }
        let (prio, open, close): (u8, String, String) = match kind {
            "custom_emoji" => {
                let Some(id_str) = ent.get("custom_emoji_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                if id_str.trim().is_empty() || !id_str.trim().chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                (
                    90,
                    format!("<tg-emoji emoji-id=\"{}\">", id_str.trim()),
                    "</tg-emoji>".to_string(),
                )
            }
            "bold" => (20, "<b>".into(), "</b>".into()),
            "italic" => (25, "<i>".into(), "</i>".into()),
            "underline" => (30, "<u>".into(), "</u>".into()),
            "strikethrough" => (35, "<s>".into(), "</s>".into()),
            "spoiler" => (40, "<tg-spoiler>".into(), "</tg-spoiler>".into()),
            "code" => (70, "<code>".into(), "</code>".into()),
            "pre" => {
                let lang = ent
                    .get("language")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if lang.is_empty() {
                    (65, "<pre>".into(), "</pre>".into())
                } else {
                    (
                        65,
                        format!("<pre><code class=\"language-{}\">", escape_html(lang)),
                        "</code></pre>".into(),
                    )
                }
            }
            "blockquote" => (10, "<blockquote>".into(), "</blockquote>".into()),
            "expandable_blockquote" => (10, "<blockquote expandable>".into(), "</blockquote>".into()),
            "text_link" => {
                let Some(url) = ent.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                if url
                    .get(..10)
                    .map(|p| p.eq_ignore_ascii_case("buttonurl:"))
                    .unwrap_or(false)
                {
                    (85, "[".into(), format!("]({url})"))
                } else {
                    (50, format!("<a href=\"{}\">", escape_html(url)), "</a>".into())
                }
            }
            "text_mention" => {
                let Some(uid) = ent.pointer("/user/id").and_then(|v| v.as_i64()) else {
                    continue;
                };
                (50, format!("<a href=\"tg://user?id={uid}\">"), "</a>".into())
            }
            _ => continue,
        };
        spans.push(HtmlEntitySpan {
            start: offset,
            end: offset + len,
            priority: prio,
            open_tag: open,
            close_tag: close,
        });
    }
    serialize_utf16_spans_to_html(raw, spans)
}

/// Extract `(media_type, file_id)` from a Bot API `message` JSON object.
fn extract_bot_api_media(msg: &Value) -> (Option<String>, Option<String>) {
    if let Some(photos) = msg.get("photo").and_then(|v| v.as_array()) {
        if let Some(fid) = photos.last().and_then(|p| p.get("file_id")).and_then(|v| v.as_str()) {
            return (Some("photo".to_string()), Some(fid.to_string()));
        }
    }
    if let Some(fid) = msg.pointer("/video/file_id").and_then(|v| v.as_str()) {
        return (Some("video".to_string()), Some(fid.to_string()));
    }
    if let Some(fid) = msg.pointer("/animation/file_id").and_then(|v| v.as_str()) {
        return (Some("animation".to_string()), Some(fid.to_string()));
    }
    if let Some(fid) = msg.pointer("/document/file_id").and_then(|v| v.as_str()) {
        return (Some("document".to_string()), Some(fid.to_string()));
    }
    if let Some(fid) = msg.pointer("/sticker/file_id").and_then(|v| v.as_str()) {
        return (Some("sticker".to_string()), Some(fid.to_string()));
    }
    (None, None)
}

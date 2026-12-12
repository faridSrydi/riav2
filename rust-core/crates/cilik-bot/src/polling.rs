use crate::help_menu::{
    build_v1_admin_submenu, build_v1_anim_page, build_v1_custom_anim_help, build_v1_fun_submenu,
    build_v1_game_submenu, build_v1_help_page, build_v1_module_detail, build_v1_trans_submenu,
    format_human_uptime, HELP_MODULES,
};
use crate::{BotManager, UnoLobby};
use chrono::Utc;
use chrono_tz::Asia::Jakarta;
use cilik_plugins::manager::is_subscription_expired;
use cilik_plugins::plugins::escape_html;
use rand::Rng;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const MAX_PDF_PHOTOS: usize = 30;
const MAX_PDF_TOTAL_BYTES: usize = 40 * 1024 * 1024; // 40 MiB
const MAX_BOT_DOWNLOAD_BYTES: usize = 20 * 1024 * 1024; // 20 MiB

/// Target for `editMessageText`: supports BOTH regular bot messages AND inline bot messages (`via @bot`)!
#[derive(Debug, Clone)]
pub enum EditTarget {
    Chat { chat_id: i64, message_id: i64 },
    Inline(String),
}

impl EditTarget {
    pub fn key(&self) -> String {
        match self {
            EditTarget::Chat { chat_id, message_id } => format!("c:{chat_id}:{message_id}"),
            EditTarget::Inline(id) => format!("i:{id}"),
        }
    }
}

impl BotManager {
    /// Start Telegram Bot API long-polling (`getUpdates`) handling ALL v1 Bot Manager commands & callbacks:
    /// `/start`, `/buatbot`, `/control`, `/small`, `/smallpro`, `/upgradepro`, `/onsmall`, `/ceksmall`,
    /// `/set`, `/saran`, `/stats`, `/setup`, `/delubot`, `/broadcast`, `/getid`,
    /// plus interactive callbacks for `restart_client`, secret messages (`read`), `suit`, and `uno`.
    pub fn spawn_polling_loop(&self, cancel: CancellationToken) {
        let bot = self.clone();
        tokio::spawn(async move {
            let mut offset: i64 = 0;
            info!("Started Telegram Bot API long-polling loop");

            loop {
                if cancel.is_cancelled() {
                    break;
                }

                let poll_fut = bot
                    .http
                    .get(bot.api_url("getUpdates"))
                    .query(&[
                        ("offset", offset.to_string()),
                        ("timeout", "25".to_string()),
                        ("allowed_updates", r#"["message","callback_query","inline_query"]"#.to_string()),
                    ])
                    .timeout(Duration::from_secs(35))
                    .send();

                let resp = tokio::select! {
                    _ = cancel.cancelled() => break,
                    r = poll_fut => r,
                };

                let Ok(resp) = resp else {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    continue;
                };
                let Ok(body) = resp.json::<Value>().await else {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                };

                if body.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                    warn!(body = %body, "Bot getUpdates returned non-ok response");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }

                if let Some(updates) = body.get("result").and_then(|v| v.as_array()) {
                    for upd in updates {
                        if let Some(uid) = upd.get("update_id").and_then(|v| v.as_i64()) {
                            offset = uid + 1;
                        }
                        let bot_clone = bot.clone();
                        let upd_clone = upd.clone();
                        tokio::spawn(async move {
                            bot_clone.handle_bot_update(upd_clone).await;
                        });
                    }
                }
            }
            info!("Stopped Telegram Bot API long-polling loop");
        });
    }

    async fn handle_bot_update(&self, upd: Value) {
        if let Some(iq) = upd.get("inline_query") {
            self.handle_inline_query(iq).await;
            return;
        }
        if let Some(cb) = upd.get("callback_query") {
            self.handle_callback_query(cb).await;
            return;
        }
        let Some(msg) = upd.get("message") else {
            return;
        };
        let chat_id = msg.pointer("/chat/id").and_then(|v| v.as_i64()).unwrap_or(0);
        let chat_type = msg
            .pointer("/chat/type")
            .and_then(|v| v.as_str())
            .unwrap_or("private");
        let user_id = msg.pointer("/from/id").and_then(|v| v.as_i64()).unwrap_or(0);
        let first_name = msg
            .pointer("/from/first_name")
            .and_then(|v| v.as_str())
            .unwrap_or("User");
        let username = msg.pointer("/from/username").and_then(|v| v.as_str());

        // Handle manual `/buatbot api_id api_hash` login flow in Bot PM
        if chat_type == "private" && self.handle_manual_login_message(msg, chat_id, user_id).await {
            return;
        }

        // Handle interactive Bot PM Note/Prefix editor sessions (supports text + photo/video/document/GIF/sticker!)
        if chat_type == "private" && self.handle_note_editor_message(msg, chat_id, user_id).await {
            return;
        }

        // Collect photos if user is currently in `/imgtopdf` session (capped at 30 photos / 40 MiB)
        if chat_type == "private" && self.pdf_collectors.contains_key(&user_id) {
            if let Some(photos) = msg.get("photo").and_then(|v| v.as_array()) {
                if let Some(best_fid) = photos
                    .last()
                    .and_then(|p| p.get("file_id"))
                    .and_then(|v| v.as_str())
                {
                    if let Ok(bytes) = self.download_bot_file(best_fid).await {
                        let add_res = {
                            let mut entry = self
                                .pdf_collectors
                                .entry(user_id)
                                .or_insert_with(|| (Vec::new(), 0, Instant::now()));
                            if entry.0.len() >= MAX_PDF_PHOTOS
                                || entry.1.saturating_add(bytes.len()) > MAX_PDF_TOTAL_BYTES
                            {
                                Err(entry.0.len())
                            } else {
                                entry.1 += bytes.len();
                                entry.0.push(bytes);
                                entry.2 = Instant::now();
                                Ok(entry.0.len())
                            }
                        };
                        match add_res {
                            Ok(count) => {
                                let _ = self
                                    .send_html(
                                        chat_id,
                                        &format!("🖼️ Foto ke-<b>{count}/{MAX_PDF_PHOTOS}</b> diterima. Kirim foto lagi atau ketik <code>/done</code> untuk membuat PDF."),
                                    )
                                    .await;
                            }
                            Err(count) => {
                                let _ = self
                                    .send_html(
                                        chat_id,
                                        &format!("⚠️ Batas sesi tercapai (<b>{count}</b> foto / maks 40 MB). Ketik <code>/done</code> untuk menggabungkan sekarang."),
                                    )
                                    .await;
                            }
                        }
                    }
                    return;
                }
            }
        }

        let Some(text) = msg.get("text").and_then(|v| v.as_str()) else {
            return;
        };
        if !text.starts_with('/') {
            return;
        }

        let parts: Vec<&str> = text.split_whitespace().collect();
        let raw_cmd = parts[0].trim_start_matches('/');
        let cmd = raw_cmd.split('@').next().unwrap_or("").to_ascii_lowercase();

        match cmd.as_str() {
            "start" if chat_type == "private" => {
                let _ = self.db.add_served_user(user_id).await;
                // Deep-link handlers: `/start control`, `/start setting_my_ubot`, `/start secret_<sender>_<recipient>`
                if let Some(param) = parts.get(1) {
                    if *param == "control" {
                        self.send_control_panel(chat_id, user_id).await;
                        return;
                    }
                    if *param == "setting_my_ubot" {
                        self.show_setting_ubot(user_id, None, chat_id).await;
                        return;
                    }
                    if *param == "notes" {
                        self.show_notes_manager(user_id, 0, None, chat_id).await;
                        return;
                    }
                    if *param == "riasales" || *param == "mysales" {
                        self.send_mysales_summary(chat_id, user_id, first_name, true).await;
                        return;
                    }
                    if *param == "imgtopdf" {
                        self.pdf_collectors
                            .insert(user_id, (Vec::new(), 0, Instant::now()));
                        let _ = self
                            .send_html(
                                chat_id,
                                "📄 <b>Mode Gabung Foto → PDF Aktif!</b>\nKirim satu per satu foto yang ingin digabungkan (maks 30 foto), lalu ketik <code>/done</code>.",
                            )
                            .await;
                        return;
                    }
                    if *param == "pdftoimg" {
                        let _ = self
                            .send_html(
                                chat_id,
                                "🖼️ <b>Konversi PDF → Gambar</b>\nKirim file PDF di sini lalu balas file tersebut dengan perintah <code>/toimage</code>.",
                            )
                            .await;
                        return;
                    }
                    if let Some(rest) = param.strip_prefix("secret_") {
                        let segs: Vec<&str> = rest.split('_').collect();
                        if segs.len() == 2 {
                            if let (Ok(sender), Ok(recipient)) =
                                (segs[0].parse::<i64>(), segs[1].parse::<i64>())
                            {
                                if user_id == recipient || user_id == sender {
                                    let secret = self
                                        .db
                                        .get_secret_message(sender, &recipient.to_string())
                                        .await
                                        .ok()
                                        .flatten()
                                        .unwrap_or_else(|| "Pesan tidak ditemukan.".into());
                                    let safe_secret = escape_html(&secret);
                                    let _ = self
                                        .send_html(chat_id, &format!("🔏 <b>Pesan Rahasia:</b>\n\n{safe_secret}"))
                                        .await;
                                } else {
                                    let _ = self
                                        .send_html(chat_id, "⛔ Pesan rahasia ini bukan untuk Anda.")
                                        .await;
                                }
                                return;
                            }
                        }
                    }
                }

                let (html, markup) = self.build_start_menu(user_id, first_name).await;
                let _ = self.send_html_with_markup(chat_id, &html, Some(markup)).await;
            }

            "riasales" => {
                self.send_mysales_summary(chat_id, user_id, first_name, chat_type == "private")
                    .await;
            }

            "status" | "profile" | "profil" => {
                let incoming_msg_id = msg.get("message_id").and_then(|v| v.as_i64());
                let last_name = msg
                    .pointer("/from/last_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let full_name = if last_name.is_empty() {
                    first_name.trim().to_string()
                } else if first_name.trim().is_empty() {
                    last_name.to_string()
                } else {
                    format!("{} {}", first_name.trim(), last_name)
                };
                let safe_name = if full_name.is_empty() {
                    user_id.to_string()
                } else {
                    escape_html(&full_name)
                };

                let role_status = if user_id == self.config.owner_id {
                    "<code>Founder</code>"
                } else if self.config.is_admin(user_id) || self.db.is_registered_seller(user_id).await {
                    "<code>Admin</code>"
                } else {
                    "<code>User</code>"
                };

                let exp_opt = self.db.get_date_end(user_id).await.ok().flatten();
                let habis = exp_opt
                    .map(|dt| dt.with_timezone(&Jakarta).format("%d-%B-%Y").to_string())
                    .unwrap_or_else(|| "None".to_string());

                let has_ubot = self.db.get_ubot(user_id).await.ok().flatten().is_some();
                let has_active_sub = exp_opt.is_some_and(|dt| dt > Utc::now());
                let plan_str = if has_ubot || has_active_sub || self.config.is_admin(user_id) {
                    let raw_plan = self
                        .db
                        .get_plan(user_id)
                        .await
                        .unwrap_or_else(|_| "join".to_string());
                    if cilik_db::is_pro_plan(&raw_plan) {
                        "RiaaPro".to_string()
                    } else {
                        "Ria".to_string()
                    }
                } else {
                    "None".to_string()
                };

                let raw_prefs = if self.clients.is_online(user_id) {
                    self.clients.get_prefixes(user_id)
                } else {
                    self.db
                        .get_prefixes(user_id)
                        .await
                        .unwrap_or_else(|_| vec![".".into()])
                };
                let prefix_disp = escape_html(&cilik_plugins::command::format_prefixes_display(&raw_prefs));
                let ubot_status = if self.clients.is_online(user_id) {
                    "Running"
                } else {
                    "Stopped"
                };

                let clean_bot = self.config.username_bot.trim().trim_start_matches('@');
                let bot_uname = if clean_bot.is_empty() {
                    "Riaa_userbot"
                } else {
                    clean_bot
                };

                let status_html = format!(
                    "<a href=\"https://t.me/{bot_uname}\"><b>Riaa Ubot</b></a>\n\n\
                     • Ubot Status: {ubot_status} | {role_status}\n\
                     • Plan: <b><i>{}</i></b>\n\
                     • Name: <a href=\"tg://openmessage?user_id={user_id}\">{safe_name}</a>\n\
                     • Prefixes: <code>{prefix_disp}</code>\n\
                     • Expired on: {habis}",
                    escape_html(&plan_str)
                );
                let markup = json!({
                    "inline_keyboard": [[
                        { "text": "Close", "callback_data": format!("close {user_id}") }
                    ]]
                });
                let _ = self
                    .send_html_reply_with_markup(chat_id, incoming_msg_id, &status_html, Some(markup))
                    .await;
            }

            "owner" => {
                if user_id != self.config.owner_id {
                    let _ = self
                        .send_html(chat_id, "⛔ Perintah ini khusus Owner.")
                        .await;
                    return;
                }
                let (html, markup) = self.build_owner_panel(chat_type == "private").await;
                let _ = self
                    .send_html_with_markup(chat_id, &html, Some(markup))
                    .await;
            }

            "control" => {
                if chat_type == "private" {
                    self.send_control_panel(chat_id, user_id).await;
                } else {
                    let bot_uname = &self.config.username_bot;
                    let markup = json!({
                        "inline_keyboard": [[{"text": "⚙️ Buka Panel Control", "url": format!("https://t.me/{bot_uname}?start=control")}]]
                    });
                    let _ = self
                        .send_html_with_markup(chat_id, "⚙️ <b>CONTROL PANEL</b>", Some(markup))
                        .await;
                }
            }

            "setting" | "settings" => {
                if chat_type == "private" {
                    self.show_setting_ubot(user_id, None, chat_id).await;
                } else {
                    let bot_uname = self.config.username_bot.trim().trim_start_matches('@');
                    let markup = json!({
                        "inline_keyboard": [[{"text": "⚙️ Buka Setting Ubot", "url": format!("https://t.me/{bot_uname}?start=setting_my_ubot")}]]
                    });
                    let _ = self
                        .send_html_with_markup(chat_id, "⚙️ <b>Setting Userbot</b>", Some(markup))
                        .await;
                }
            }

            "notes" if chat_type == "private" => {
                self.show_notes_manager(user_id, 0, None, chat_id).await;
            }

            "buatbot" if chat_type == "private" => {
                if !self.can_create_userbot(user_id).await {
                    let markup = json!({
                        "inline_keyboard": [
                            [{"text": "Beli Userbot", "callback_data": "start_payment"}]
                        ]
                    });
                    let _ = self
                        .send_html_with_markup(
                            chat_id,
                            "👋🏻 Halo kak, silahkan order terlebih dahulu untuk membuat <b>Riaa Userbot</b>.",
                            Some(markup),
                        )
                        .await;
                    return;
                }

                // Manual v1 flow: `/buatbot <api_id> <api_hash>`
                if parts.len() >= 3 {
                    self.start_manual_buatbot(chat_id, user_id, parts[1], parts[2])
                        .await;
                    return;
                }
                if parts.len() == 2 {
                    let _ = self
                        .send_html(
                            chat_id,
                            "<b>Format perintah tidak lengkap.</b>\nGunakan: <code>/buatbot api_id api_hash</code>\nContoh: <code>/buatbot 1234567 1a2b3c4d5e6f7g8h9i0j1k2l3m4n5o6p</code>",
                        )
                        .await;
                    return;
                }

                let web_url = self.active_webapp_url().await;
                let markup = json!({
                    "inline_keyboard": [
                        [{"text": "Buat via Web App", "web_app": {"url": format!("{web_url}/webapp")}}],
                        [{"text": "Tutorial", "url": "https://t.me/riiaastore/93"}]
                    ]
                });
                let _ = self
                    .send_html_with_markup(
                        chat_id,
                        "Silakan buat userbot Anda dengan menekan tombol <b>Buat via Web App</b> di bawah ini, atau gunakan cara manual dengan mengetik:\n<code>/buatbot api_id api_hash</code>",
                        Some(markup),
                    )
                    .await;
            }

            "join" | "joinpro" => {
                if !self.config.is_seller_group(chat_id) && !self.config.is_admin(user_id) {
                    let _ = self
                        .send_html(chat_id, "❌ Perintah seller hanya dapat digunakan di grup seller resmi.")
                        .await;
                    return;
                }
                let incoming_msg_id = msg.get("message_id").and_then(|v| v.as_i64());
                let seller_uname = msg
                    .pointer("/from/username")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let seller_last = msg
                    .pointer("/from/last_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let seller_full_name = if seller_last.is_empty() {
                    first_name.to_string()
                } else {
                    format!("{first_name} {seller_last}")
                };

                // 1. Auto-register (or update name/username) seller on every `/small` or `/smallpro`
                let seller_opt = self
                    .db
                    .upsert_seller(user_id, seller_uname, &seller_full_name)
                    .await
                    .ok();

                // Support: `/small <@username|user_id> <1-12>` (or replying to a user with `/small <1-12>`)
                let (target_res, months_arg, raw_target_arg) =
                    if parts.len() == 2 && msg.pointer("/reply_to_message/from/id").is_some() {
                        (
                            self.resolve_target_user(msg, None).await,
                            parts.get(1).copied(),
                            msg.pointer("/reply_to_message/from/username")
                                .and_then(|v| v.as_str())
                                .unwrap_or(""),
                        )
                    } else if parts.len() >= 3 {
                        (
                            self.resolve_target_user(msg, Some(parts[1])).await,
                            parts.get(2).copied(),
                            parts[1],
                        )
                    } else {
                        if let Some(ref s) = seller_opt {
                            let _ = self
                                .db
                                .record_seller_activity(
                                    s,
                                    &cmd,
                                    0,
                                    "",
                                    "",
                                    &cmd,
                                    0,
                                    "Failed",
                                    "Format argumen kurang",
                                )
                                .await;
                        }
                        let _ = self
                            .send_html_reply_with_markup(
                                chat_id,
                                incoming_msg_id,
                                &format!(
                                    "Usage: <code>/{cmd} &lt;@username|user_id&gt; &lt;1-12 bulan&gt;</code>"
                                ),
                                None,
                            )
                            .await;
                        return;
                    };
                let (target_uid, target_label) = match target_res {
                    Ok(v) => v,
                    Err(err_html) => {
                        if let Some(ref s) = seller_opt {
                            let _ = self
                                .db
                                .record_seller_activity(
                                    s,
                                    &cmd,
                                    0,
                                    raw_target_arg,
                                    "",
                                    &cmd,
                                    0,
                                    "Failed",
                                    "Target user tidak valid / tidak ditemukan",
                                )
                                .await;
                        }
                        let _ = self
                            .send_html_reply_with_markup(chat_id, incoming_msg_id, &format!("❌ {err_html}"), None)
                            .await;
                        return;
                    }
                };
                let target_uname = if raw_target_arg.starts_with('@') {
                    raw_target_arg.trim_start_matches('@')
                } else {
                    msg.pointer("/reply_to_message/from/username")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                };
                let target_name_str = target_label.as_deref().unwrap_or("");

                let Some(months) = months_arg.and_then(|s| s.parse::<i64>().ok()) else {
                    if let Some(ref s) = seller_opt {
                        let _ = self
                            .db
                            .record_seller_activity(
                                s,
                                &cmd,
                                target_uid,
                                target_uname,
                                target_name_str,
                                &cmd,
                                0,
                                "Failed",
                                "Durasi bukan angka valid",
                            )
                            .await;
                    }
                    let _ = self
                        .send_html_reply_with_markup(
                            chat_id,
                            incoming_msg_id,
                            "❌ Durasi paket harus angka 1–12 bulan.",
                            None,
                        )
                        .await;
                    return;
                };

                if !(1..=12).contains(&months) {
                    if let Some(ref s) = seller_opt {
                        let _ = self
                            .db
                            .record_seller_activity(
                                s,
                                &cmd,
                                target_uid,
                                target_uname,
                                target_name_str,
                                &cmd,
                                months,
                                "Failed",
                                "Durasi di luar batas 1-12 bulan",
                            )
                            .await;
                    }
                    let _ = self
                        .send_html_reply_with_markup(
                            chat_id,
                            incoming_msg_id,
                            "❌ Durasi paket harus antara 1 hingga 12 bulan.",
                            None,
                        )
                        .await;
                    return;
                }

                // Typo guard for large durations (>= 4 months): quick 1-click confirmation before charging!
                if months >= 4 {
                    let prices = self.db.get_plan_prices().await.ok();
                    let is_pro_cmd = cilik_db::is_pro_plan(&cmd);
                    let unit_p = prices
                        .map(|p| if is_pro_cmd { p.smallpro } else { p.small })
                        .unwrap_or(0);
                    let est_total = cilik_db::calculate_sale_amount(unit_p, months);
                    let p_code = if is_pro_cmd { "p" } else { "s" };
                    let target_disp = if !target_uname.is_empty() {
                        format!("@{} (<code>{target_uid}</code>)", escape_html(target_uname))
                    } else if !target_name_str.is_empty() {
                        format!("<b>{}</b> (<code>{target_uid}</code>)", escape_html(target_name_str))
                    } else {
                        format!("<code>{target_uid}</code>")
                    };
                    let confirm_html = format!(
                        "⚠️ <b>Konfirmasi Durasi Besar</b>\n\n\
                         Yakin ingin mengaktifkan paket berikut?\n\
                         • <b>Plan:</b> <b>{}</b>\n\
                         • <b>Target:</b> {target_disp}\n\
                         • <b>Durasi:</b> <b><code>{months} bulan</code></b>\n\
                         • <b>Estimasi Tagihan:</b> <b><code>{}</code></b>",
                        cmd.to_uppercase(),
                        cilik_db::format_idr(est_total),
                    );
                    let markup = json!({
                        "inline_keyboard": [[
                            { "text": "✅ Ya, Proses", "callback_data": format!("confirm_grant:{user_id}:{p_code}:{target_uid}:{months}") },
                            { "text": "❌ Batal", "callback_data": format!("cancel_grant:{user_id}") }
                        ]]
                    });
                    let _ = self
                        .send_html_reply_with_markup(chat_id, incoming_msg_id, &confirm_html, Some(markup))
                        .await;
                    return;
                }

                let source_key = format!(
                    "{chat_id}:{}",
                    incoming_msg_id.unwrap_or_else(|| Utc::now().timestamp_millis())
                );
                match self
                    .execute_and_record_seller_grant(
                        chat_id,
                        user_id,
                        first_name,
                        seller_opt.as_ref(),
                        &cmd,
                        target_uid,
                        target_uname,
                        target_name_str,
                        months,
                        &source_key,
                    )
                    .await
                {
                    Ok((full_reply, markup)) => {
                        let _ = self
                            .send_html_reply_with_markup(chat_id, incoming_msg_id, &full_reply, Some(markup))
                            .await;
                    }
                    Err(err_html) => {
                        let _ = self
                            .send_html_reply_with_markup(chat_id, incoming_msg_id, &err_html, None)
                            .await;
                    }
                }
            }

            "uppro" => {
                if !self.config.is_seller_group(chat_id) && !self.config.is_admin(user_id) {
                    return;
                }
                let (target_uid, target_label) = match self.resolve_target_user(msg, parts.get(1).copied()).await {
                    Ok(v) => v,
                    Err(err_html) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("Usage: <code>/{cmd} &lt;@username|user_id&gt;</code>\n\n❌ {err_html}"),
                            )
                            .await;
                        return;
                    }
                };
                let cur_plan = self.db.get_plan(target_uid).await.unwrap_or_default();
                if cilik_db::is_pro_plan(&cur_plan) {
                    let _ = self
                        .send_html(chat_id, &format!("ℹ️ User <code>{target_uid}</code> sudah memiliki plan <b>RiaaPro</b>."))
                        .await;
                    return;
                }
                if self.db.set_plan(target_uid, "RiaaPro").await.is_ok() {
                    self.clients
                        .hot_cache()
                        .set_plan(target_uid, "RiaaPro".to_string());
                    let extra = target_label
                        .as_deref()
                        .map(|n| format!(" ({})", escape_html(n)))
                        .unwrap_or_default();
                    let _ = self
                        .send_html(chat_id, &format!("✅ <b>Done Upgrade!</b>\nUser ID: <code>{target_uid}</code>{extra} → <b>RiaaPro</b>"))
                        .await;
                }
            }

            "onjoin" => {
                if !self.config.is_seller_group(chat_id) && !self.config.is_admin(user_id) {
                    return;
                }
                let (target_uid, target_label) = match self.resolve_target_user(msg, parts.get(1).copied()).await {
                    Ok(v) => v,
                    Err(err_html) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("Usage: <code>/{cmd} &lt;@username|user_id&gt;</code>\n\n❌ {err_html}"),
                            )
                            .await;
                        return;
                    }
                };
                let exp = self.db.get_date_end(target_uid).await.ok().flatten();
                if is_subscription_expired(exp, Utc::now()) {
                    let _ = self
                        .send_html(chat_id, &format!("❌ User <code>{target_uid}</code> tidak terdaftar atau masa aktifnya sudah expired."))
                        .await;
                    return;
                }
                let _ = self.db.add_prem(target_uid).await;
                let extra = target_label
                    .as_deref()
                    .map(|n| format!(" ({})", escape_html(n)))
                    .unwrap_or_default();
                let _ = self
                    .send_html(chat_id, &format!("✅ <b>Done Onjoin!</b>\nAkses /buatbot dibuka kembali untuk <code>{target_uid}</code>{extra}."))
                    .await;
            }

            "pindahria" => {
                if !self.config.is_seller_group(chat_id) && !self.config.is_admin(user_id) {
                    return;
                }
                let incoming_msg_id = msg.get("message_id").and_then(|v| v.as_i64());
                let Some(old_arg) = parts.get(1).copied() else {
                    let _ = self
                        .send_html_reply_with_markup(
                            chat_id,
                            incoming_msg_id,
                            "Usage: <code>/pindahria &lt;user_id_lama&gt; &lt;@username_baru|user_id_baru&gt;</code>\n\n\
                             Contoh: <code>/pindahria 111222333 @akunbaru</code>\n\
                             <i>(Memindahkan sisa masa aktif murni tanpa bonus &amp; tanpa menambah tagihan seller)</i>",
                            None,
                        )
                        .await;
                    return;
                };
                let old_uid = match old_arg.trim().parse::<i64>() {
                    Ok(id) => id,
                    Err(_) => match self.resolve_target_user(msg, Some(old_arg)).await {
                        Ok((id, _)) => id,
                        Err(e) => {
                            let _ = self
                                .send_html_reply_with_markup(chat_id, incoming_msg_id, &format!("❌ Akun lama tidak valid: {e}"), None)
                                .await;
                            return;
                        }
                    },
                };
                let (new_uid, new_label) = match self.resolve_target_user(msg, parts.get(2).copied()).await {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = self
                            .send_html_reply_with_markup(
                                chat_id,
                                incoming_msg_id,
                                &format!("Usage: <code>/pindahria &lt;user_id_lama&gt; &lt;@username_baru|user_id_baru&gt;</code>\n\n❌ Akun baru tidak valid: {e}"),
                                None,
                            )
                            .await;
                        return;
                    }
                };
                if old_uid == new_uid {
                    let _ = self
                        .send_html_reply_with_markup(chat_id, incoming_msg_id, "❌ User ID lama dan baru tidak boleh sama.", None)
                        .await;
                    return;
                }

                let now_utc = Utc::now();
                let old_exp = self.db.get_date_end(old_uid).await.ok().flatten();
                let remaining_secs = old_exp
                    .map(|dt| (dt - now_utc).num_seconds())
                    .unwrap_or(0);
                if remaining_secs <= 0 {
                    let _ = self
                        .send_html_reply_with_markup(
                            chat_id,
                            incoming_msg_id,
                            &format!("❌ User lama <code>{old_uid}</code> tidak terdaftar atau sisa masa aktifnya sudah habis."),
                            None,
                        )
                        .await;
                    return;
                }

                let plan = self
                    .db
                    .get_plan(old_uid)
                    .await
                    .unwrap_or_else(|_| "join".to_string());
                let revoked_list = self.db.get_revoked().await.unwrap_or_default();
                let old_status_note = if self.clients.is_online(old_uid) {
                    "⚠️ Masih Online (Aktif)"
                } else if revoked_list.contains(&old_uid) {
                    "Revoked / Keban ✅"
                } else {
                    "Offline / Belum Login"
                };
                let new_uname = parts
                    .get(2)
                    .copied()
                    .filter(|s| s.starts_with('@'))
                    .map(|s| s.trim_start_matches('@'))
                    .unwrap_or("");
                let seller_rec = self.db.get_seller_by_telegram_id(user_id).await.ok().flatten();
                let seller_id_str = seller_rec
                    .as_ref()
                    .map(|s| s.seller_id.as_str())
                    .unwrap_or("");

                // Owner executes immediately; Seller submits 1-click approval to Owner PM
                if user_id == self.config.owner_id {
                    match self.execute_account_transfer(old_uid, new_uid).await {
                        Ok((done_plan, rem_secs, new_exp)) => {
                            let _ = self
                                .db
                                .create_account_transfer_request(
                                    user_id,
                                    first_name,
                                    seller_id_str,
                                    old_uid,
                                    new_uid,
                                    new_uname,
                                    &done_plan,
                                    rem_secs,
                                    old_status_note,
                                    "Approved",
                                    0,
                                    0,
                                )
                                .await;
                            let rem_str = cilik_db::format_remaining_duration(rem_secs);
                            let exp_wib = new_exp
                                .with_timezone(&Jakarta)
                                .format("%d-%B-%Y %H:%M WIB")
                                .to_string();
                            let target_extra = new_label
                                .as_deref()
                                .map(|n| format!(" ({})", escape_html(n)))
                                .unwrap_or_default();
                            let ok_html = format!(
                                "✅ <b>Pindah Akun Berhasil!</b>\n\n\
                                 • <b>Akun Lama:</b> <code>{old_uid}</code> <i>(dicabut)</i>\n\
                                 • <b>Akun Baru:</b> <code>{new_uid}</code>{target_extra}\n\
                                 • <b>Plan:</b> <b>{}</b>\n\
                                 • <b>Sisa Dipindahkan:</b> <code>{rem_str}</code>\n\
                                 • <b>Expired Baru:</b> <code>{exp_wib}</code>\n\
                                 • <b>Tagihan Seller:</b> <code>Rp0 (Kompensasi)</code>",
                                done_plan.to_uppercase(),
                            );
                            let _ = self
                                .send_html_reply_with_markup(chat_id, incoming_msg_id, &ok_html, None)
                                .await;
                        }
                        Err(e) => {
                            let _ = self
                                .send_html_reply_with_markup(chat_id, incoming_msg_id, &format!("❌ Gagal pindah akun: {e}"), None)
                                .await;
                        }
                    }
                } else {
                    let rem_str = cilik_db::format_remaining_duration(remaining_secs);
                    let wait_html = format!(
                        "⏳ <b>Menunggu Persetujuan Pindah Akun dari Owner</b>\n\n\
                         • <b>Akun Lama:</b> <code>{old_uid}</code> ({old_status_note})\n\
                         • <b>Akun Baru:</b> <code>{new_uid}</code>{}\n\
                         • <b>Plan:</b> <b>{}</b> | <b>Sisa:</b> <code>{rem_str}</code>\n\n\
                         <i>Pengajuan telah dikirim ke Owner. Pesan ini akan otomatis diperbarui setelah Owner konfirmasi.</i>",
                        if new_uname.is_empty() {
                            String::new()
                        } else {
                            format!(" (@{})", escape_html(new_uname))
                        },
                        plan.to_uppercase(),
                    );
                    let sent_msg_id = self
                        .send_html_reply_returning_id(chat_id, incoming_msg_id, &wait_html)
                        .await
                        .unwrap_or(0);
                    match self
                        .db
                        .create_account_transfer_request(
                            user_id,
                            first_name,
                            seller_id_str,
                            old_uid,
                            new_uid,
                            new_uname,
                            &plan,
                            remaining_secs,
                            old_status_note,
                            "Pending",
                            chat_id,
                            sent_msg_id,
                        )
                        .await
                    {
                        Ok(trf) => {
                            self.notify_owner_transfer_request(&trf).await;
                        }
                        Err(e) => {
                            if sent_msg_id != 0 {
                                let tgt = EditTarget::Chat {
                                    chat_id,
                                    message_id: sent_msg_id,
                                };
                                self.edit_target_html(&tgt, &format!("❌ {e}"), None).await;
                            } else {
                                let _ = self
                                    .send_html_reply_with_markup(chat_id, incoming_msg_id, &format!("❌ {e}"), None)
                                    .await;
                            }
                        }
                    }
                }
            }

            "cekria" => {
                if !self.config.is_seller_group(chat_id) && !self.config.is_admin(user_id) {
                    return;
                }
                let (target_uid, target_label) = match self.resolve_target_user(msg, parts.get(1).copied()).await {
                    Ok(v) => v,
                    Err(err_html) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("Usage: <code>/cekria &lt;@username|user_id&gt;</code>\n\n❌ {err_html}"),
                            )
                            .await;
                        return;
                    }
                };
                let status = if self.clients.is_online(target_uid) {
                    "Running ✅"
                } else {
                    "Stopped ❌"
                };
                let plan = self.db.get_plan(target_uid).await.unwrap_or_else(|_| "join".into());
                let prefs = cilik_plugins::command::format_prefixes_display(
                    &self
                        .db
                        .get_prefixes(target_uid)
                        .await
                        .unwrap_or_else(|_| vec![".".into()]),
                );
                let exp = self
                    .db
                    .get_date_end(target_uid)
                    .await
                    .ok()
                    .flatten()
                    .map(|d| d.with_timezone(&Jakarta).format("%d-%B-%Y %H:%M WIB").to_string())
                    .unwrap_or_else(|| "Null".into());

                let name_line = target_label
                    .as_deref()
                    .map(|n| format!("\n• <b>Nama:</b> {}", escape_html(n)))
                    .unwrap_or_default();
                let info_html = format!(
                    "<b>📋 Information User</b>\n\n\
                     • <b>Status:</b> <code>{status}</code>\n\
                     • <b>Plan:</b> <b><i>{}</i></b>\n\
                     • <b>ID:</b> <code>{target_uid}</code>{name_line}\n\
                     • <b>Prefix:</b> <code>{}</code>\n\
                     • <b>Expired:</b> <code>{exp}</code>",
                    escape_html(&plan),
                    escape_html(&prefs),
                );
                let _ = self.send_html(chat_id, &info_html).await;
            }

            "set" => {
                if parts.len() < 2 {
                    let _ = self
                        .send_html(
                            chat_id,
                            "Usage: <code>/set &lt;@username|user_id&gt; &lt;hari|now&gt;</code>",
                        )
                        .await;
                    return;
                }
                let (target_uid, _) = match self.resolve_target_user(msg, Some(parts[1])).await {
                    Ok(v) => v,
                    Err(err_html) => {
                        let _ = self.send_html(chat_id, &format!("❌ {err_html}")).await;
                        return;
                    }
                };
                let days_or_now = parts.get(2).copied().unwrap_or("now");
                match self
                    .handle_admin_set_expiry(user_id, target_uid, days_or_now)
                    .await
                {
                    Ok(reply) => {
                        let _ = self.send_html(chat_id, &reply).await;
                    }
                    Err(e) => {
                        let _ = self.send_html(chat_id, &format!("⛔ {e}")).await;
                    }
                }
            }

            "setup" => {
                if user_id != self.config.owner_id {
                    return;
                }
                let _ = self
                    .send_html(chat_id, "⏳ Memulai staggered reload seluruh client dari MongoDB...")
                    .await;
                let clients = self.clients.clone();
                let bot_c = self.clone();
                tokio::spawn(async move {
                    match clients.boot_all_staggered().await {
                        Ok(_) => {
                            let _ = bot_c
                                .send_html(
                                    chat_id,
                                    &format!("✅ Setup selesai! Online: <code>{}</code> client.", clients.active_count()),
                                )
                                .await;
                        }
                        Err(e) => {
                            let _ = bot_c.send_html(chat_id, &format!("❌ Setup error: <code>{e}</code>")).await;
                        }
                    }
                });
            }

            "delubot" => {
                if !self.config.is_admin(user_id) {
                    return;
                }
                let (target_uid, _) = match self.resolve_target_user(msg, parts.get(1).copied()).await {
                    Ok(v) => v,
                    Err(err_html) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("Usage: <code>/delubot &lt;@username|user_id&gt;</code>\n\n❌ {err_html}"),
                            )
                            .await;
                        return;
                    }
                };
                self.clients.hot_remove_client(target_uid).await;
                let _ = self.db.remove_ubot(target_uid).await;
                let _ = self.db.remove_active_client(target_uid).await;
                let _ = self.db.remove_date_end(target_uid).await;
                let _ = self
                    .send_html(chat_id, &format!("🗑️ Userbot <code>{target_uid}</code> berhasil dihentikan & dihapus."))
                    .await;
            }

            "broadcast" => {
                if !self.config.is_admin(user_id) {
                    return;
                }
                let bc_text = text.splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim().to_string();
                if bc_text.is_empty() {
                    let _ = self.send_html(chat_id, "Usage: <code>/broadcast pesan pengumuman</code>").await;
                    return;
                }
                let _ = self.send_html(chat_id, "📢 Mengirim broadcast ke seluruh pengguna userbot...").await;
                let bot_c = self.clone();
                tokio::spawn(async move {
                    let (ok_cnt, fail_cnt) = bot_c.broadcast_to_users_detailed(&bc_text).await;
                    let total = ok_cnt + fail_cnt;
                    let _ = bot_c
                        .send_html(
                            chat_id,
                            &format!(
                                "✅ <b>Broadcast Selesai!</b>\n\n\
                                 • <b>Total Target:</b> <code>{total}</code>\n\
                                 • <b>Berhasil:</b> <code>{ok_cnt}</code>\n\
                                 • <b>Gagal:</b> <code>{fail_cnt}</code>"
                            ),
                        )
                        .await;
                });
            }

            "getid" => {
                let _ = self
                    .send_html(
                        chat_id,
                        &format!("🆔 <b>Chat ID:</b> <code>{chat_id}</code>\n👤 <b>Your ID:</b> <code>{user_id}</code>"),
                    )
                    .await;
            }

            "help" | "menu" => {
                let prefixes = self.clients.get_prefixes(user_id);
                let (html, markup) = build_v1_help_page(0, &prefixes, &format!("close {user_id}"));
                let _ = self.send_html_with_markup(chat_id, &html, Some(markup)).await;
            }

            "imgtopdf" if chat_type == "private" => {
                self.pdf_collectors
                    .insert(user_id, (Vec::new(), 0, Instant::now()));
                let _ = self
                    .send_html(
                        chat_id,
                        "📄 <b>Mode Gabung Foto → PDF Aktif!</b>\nKirim satu per satu foto yang ingin digabungkan (maks 30 foto), lalu ketik <code>/done</code> jika selesai.",
                    )
                    .await;
            }

            "done" if chat_type == "private" => {
                let Some((_, (photos, _, _))) = self.pdf_collectors.remove(&user_id) else {
                    let _ = self
                        .send_html(chat_id, "ℹ️ Tidak ada sesi <code>/imgtopdf</code> aktif.")
                        .await;
                    return;
                };
                if photos.is_empty() {
                    let _ = self
                        .send_html(chat_id, "❗ Belum ada foto yang dikirim. Sesi dibatalkan.")
                        .await;
                    return;
                }
                let _ = self
                    .send_html(chat_id, &format!("🔄 Menggabungkan <b>{}</b> foto menjadi PDF...", photos.len()))
                    .await;
                let pdf_res = tokio::task::spawn_blocking(move || crate::pdf_tools::jpegs_to_pdf(&photos)).await;
                match pdf_res {
                    Ok(Ok(pdf_bytes)) => {
                        if let Err(e) = self
                            .send_document_bytes(chat_id, "cilik_converted.pdf", pdf_bytes, "📄 <b>PDF berhasil dibuat!</b>")
                            .await
                        {
                            let _ = self
                                .send_html(chat_id, &format!("❌ Gagal mengirim PDF: <code>{}</code>", escape_html(&e.to_string())))
                                .await;
                        }
                    }
                    Ok(Err(e)) => {
                        let _ = self
                            .send_html(chat_id, &format!("❌ Gagal membuat PDF: <code>{}</code>", escape_html(&e.to_string())))
                            .await;
                    }
                    Err(e) => {
                        let _ = self
                            .send_html(chat_id, &format!("❌ Worker PDF gagal: <code>{}</code>", escape_html(&e.to_string())))
                            .await;
                    }
                }
            }

            "toimage" => {
                let doc = msg.pointer("/reply_to_message/document");
                let mime = doc
                    .and_then(|d| d.get("mime_type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let fid = doc.and_then(|d| d.get("file_id")).and_then(|v| v.as_str());
                if mime != "application/pdf" || fid.is_none() {
                    let _ = self
                        .send_html(chat_id, "⚠️ Balas ke file <b>PDF</b> lalu ketik <code>/toimage</code>.")
                        .await;
                    return;
                }
                let file_id = fid.unwrap().to_string();
                let _ = self
                    .send_html(chat_id, "📄 <code>Mengonversi halaman PDF ke gambar...</code>")
                    .await;
                let bot_c = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = bot_c.convert_pdf_to_images(chat_id, &file_id).await {
                        let _ = bot_c
                            .send_html(chat_id, &format!("❌ Gagal konversi PDF: <code>{e}</code>"))
                            .await;
                    }
                });
            }

            "saran" => {
                let saran_text = text.splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim();
                if saran_text.is_empty() {
                    let _ = self
                        .send_html(chat_id, "Usage: <code>/saran isi saran atau keluhan Anda</code>")
                        .await;
                    return;
                }
                match self
                    .db
                    .add_suggestion(saran_text, Some(user_id), first_name, username)
                    .await
                {
                    Ok(ticket) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("✅ Saran Anda diterima dengan nomor tiket <b>#{ticket}</b>. Admin akan segera membalas."),
                            )
                            .await;
                    }
                    Err(e) => {
                        let _ = self.send_html(chat_id, &format!("❌ Gagal menyimpan saran: {e}")).await;
                    }
                }
            }

            "stats" => {
                if !self.config.is_admin(user_id) {
                    return;
                }
                let total_db = self.db.get_userbots().await.map(|v| v.len()).unwrap_or(0);
                let online = self.clients.active_count();
                let mongo_ok = if self.db.ping_mongo().await { "✅" } else { "❌" };
                let redis_ok = if self.db.ping_redis().await { "✅" } else { "⚠️ fallback" };
                let msg = format!(
                    "📊 <b>Statistik Riaa Userbot</b>\n\n\
                     • <b>Clients Online:</b> <code>{online}/{total_db}</code>\n\
                     • <b>MongoDB:</b> {mongo_ok}\n\
                     • <b>Redis:</b> {redis_ok}"
                );
                let _ = self.send_html(chat_id, &msg).await;
            }

            _ => {}
        }
    }

    async fn send_control_panel(&self, chat_id: i64, user_id: i64) {
        let online = self.clients.is_online(user_id);
        let has_record = self.db.get_ubot(user_id).await.ok().flatten().is_some();
        if !has_record {
            let _ = self
                .send_html(
                    chat_id,
                    "Anda belum memiliki sesi userbot aktif.\nGunakan <code>/buatbot</code> untuk memulai pemasangan.",
                )
                .await;
            return;
        }
        let status = if online { "Online" } else { "Offline" };
        let markup = json!({
            "inline_keyboard": [
                [{"text": "Restart Ubot", "callback_data": "restart_client"}],
                [
                    {"text": "Setting Ubot", "callback_data": "setting_ubot"},
                    {"text": "Setting Notes", "callback_data": "notes_set"}
                ]
            ]
        });
        let _ = self
            .send_html_with_markup(
                chat_id,
                &format!("<b>Control Panel</b>\n\n• <b>User ID:</b> <code>{user_id}</code>\n• <b>Status:</b> <code>{status}</code>"),
                Some(markup),
            )
            .await;
    }

    async fn handle_callback_query(&self, cb: &Value) {
        let cb_id = cb.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let data = cb.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let actor_id = cb.pointer("/from/id").and_then(|v| v.as_i64()).unwrap_or(0);
        let actor_name = cb
            .pointer("/from/first_name")
            .and_then(|v| v.as_str())
            .unwrap_or("Player");
        let actor_uname = cb
            .pointer("/from/username")
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        let chat_id = cb
            .pointer("/message/chat/id")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let msg_id = cb
            .pointer("/message/message_id")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let inline_msg_id = cb
            .get("inline_message_id")
            .and_then(|v| v.as_str())
            .map(String::from);
        let target = if let Some(imid) = inline_msg_id {
            EditTarget::Inline(imid)
        } else {
            EditTarget::Chat {
                chat_id,
                message_id: msg_id,
            }
        };

        // 1. Secret Message Popup (`read <sender_id> <recipient_id>`)
        if let Some(rest) = data.strip_prefix("read ") {
            let segs: Vec<&str> = rest.split_whitespace().collect();
            if segs.len() == 2 {
                if let (Ok(sender_id), Ok(recipient_id)) =
                    (segs[0].parse::<i64>(), segs[1].parse::<i64>())
                {
                    if actor_id != recipient_id && actor_id != sender_id {
                        self.answer_callback(cb_id, "❌ Pesan rahasia ini bukan untuk Anda!", true)
                            .await;
                        return;
                    }
                    let secret = self
                        .db
                        .get_secret_message(sender_id, &recipient_id.to_string())
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "Pesan tidak ditemukan.".into());
                    self.answer_callback(cb_id, &secret, true).await;
                    return;
                }
            }
        }

        // 2. Suit PvP Callback (`suit:<p1>:<p2>:<move>`) — keyed by `target.key()` so inline games never collide!
        if let Some(rest) = data.strip_prefix("suit:") {
            let segs: Vec<&str> = rest.split(':').collect();
            if segs.len() == 3 {
                if let (Ok(p1), Ok(p2)) = (segs[0].parse::<i64>(), segs[1].parse::<i64>()) {
                    let mv = segs[2];
                    if actor_id != p1 && actor_id != p2 {
                        self.answer_callback(cb_id, "⛔ Anda bukan pemain di ronde ini!", true)
                            .await;
                        return;
                    }
                    let key = format!("{}:{p1}:{p2}", target.key());
                    let mut done_moves: Option<(String, String)> = None;
                    {
                        let mut entry = self
                            .suit_games
                            .entry(key.clone())
                            .or_insert_with(|| (crate::SuitState::default(), Instant::now()));
                        entry.1 = Instant::now();
                        if actor_id == p1 {
                            entry.0.p1_move = Some(mv.to_string());
                        } else {
                            entry.0.p2_move = Some(mv.to_string());
                        }
                        if let (Some(m1), Some(m2)) = (&entry.0.p1_move, &entry.0.p2_move) {
                            done_moves = Some((m1.clone(), m2.clone()));
                        }
                    }

                    self.answer_callback(cb_id, &format!("✅ Kamu memilih: {mv}"), false)
                        .await;

                    if let Some((m1, m2)) = done_moves {
                        self.suit_games.remove(&key);
                        let verdict = evaluate_suit_winner(&m1, &m2);
                        let res_text = format!(
                            "✊✌️✋ <b>Hasil Suit PvP</b>\n\n\
                             • <a href=\"tg://user?id={p1}\">Pemain 1</a>: <b>{m1}</b>\n\
                             • <a href=\"tg://user?id={p2}\">Pemain 2</a>: <b>{m2}</b>\n\n\
                             🏆 <b>{verdict}</b>"
                        );
                        self.edit_target_html(&target, &res_text, None).await;
                    }
                    return;
                }
            }
        }

        // 3. UNO Lobby Callback (`uno:join|start|play:<chat_id>`) — ZERO `.await` while holding DashMap guard!
        if let Some(rest) = data.strip_prefix("uno:") {
            let segs: Vec<&str> = rest.split(':').collect();
            if segs.len() == 2 {
                let action = segs[0];
                let lobby_chat = segs[1].parse::<i64>().unwrap_or(chat_id);

                enum UnoOutcome {
                    ToastOnly { text: String, alert: bool },
                    ToastAndEdit { toast: String, html: String },
                    None,
                }

                let outcome = {
                    let mut entry = self
                        .uno_lobbies
                        .entry(lobby_chat)
                        .or_insert_with(|| (UnoLobby::default(), Instant::now()));
                    entry.1 = Instant::now();
                    let lobby = &mut entry.0;

                    match action {
                        "join" => {
                            let safe_actor = escape_html(actor_name);
                            let toast = if !lobby.players.iter().any(|(id, _)| *id == actor_id) {
                                lobby.players.push((actor_id, safe_actor));
                                "✅ Berhasil bergabung ke UNO!".to_string()
                            } else {
                                "ℹ️ Kamu sudah bergabung.".to_string()
                            };
                            let plist = lobby
                                .players
                                .iter()
                                .map(|(_, n)| format!("• {n}"))
                                .collect::<Vec<_>>()
                                .join("\n");
                            let html = format!(
                                "🃏 <b>UNO Game Lobby</b>\n\n<b>Pemain ({}):</b>\n{plist}",
                                lobby.players.len()
                            );
                            UnoOutcome::ToastAndEdit { toast, html }
                        }
                        "start" => {
                            if lobby.players.len() < 2 {
                                UnoOutcome::ToastOnly {
                                    text: "⚠️ Minimal 2 pemain untuk mulai UNO!".to_string(),
                                    alert: true,
                                }
                            } else {
                                lobby.started = true;
                                lobby.turn_idx = 0;
                                lobby.top_card = random_uno_card();
                                let cur_player = lobby.players[0].1.clone();
                                let card = lobby.top_card.clone();
                                UnoOutcome::ToastAndEdit {
                                    toast: "▶️ Game UNO dimulai!".to_string(),
                                    html: format!(
                                        "🃏 <b>UNO Dimulai!</b>\n\nKartu di meja: <b>{card}</b>\nGiliran: <b>{cur_player}</b>"
                                    ),
                                }
                            }
                        }
                        "play" => {
                            if !lobby.started || lobby.players.is_empty() {
                                UnoOutcome::ToastOnly {
                                    text: "⚠️ Game belum dimulai!".to_string(),
                                    alert: true,
                                }
                            } else {
                                let (cur_uid, cur_name) = lobby.players[lobby.turn_idx].clone();
                                if actor_id != cur_uid {
                                    UnoOutcome::ToastOnly {
                                        text: format!("⏳ Sekarang giliran {cur_name}!"),
                                        alert: true,
                                    }
                                } else {
                                    let played = random_uno_card();
                                    lobby.top_card = played.clone();
                                    lobby.turn_idx = (lobby.turn_idx + 1) % lobby.players.len();
                                    let next_name = lobby.players[lobby.turn_idx].1.clone();
                                    UnoOutcome::ToastAndEdit {
                                        toast: format!("🃏 Kamu memainkan {played}"),
                                        html: format!(
                                            "🃏 <b>UNO Berlangsung</b>\n\n<b>{cur_name}</b> menurunkan: <b>{played}</b>\nGiliran berikutnya: <b>{next_name}</b>"
                                        ),
                                    }
                                }
                            }
                        }
                        _ => UnoOutcome::None,
                    }
                }; // <-- DashMap shard lock ALWAYS released before any `.await`!

                match outcome {
                    UnoOutcome::ToastOnly { text, alert } => {
                        self.answer_callback(cb_id, &text, alert).await;
                        return;
                    }
                    UnoOutcome::ToastAndEdit { toast, html } => {
                        self.answer_callback(cb_id, &toast, false).await;
                        self.edit_target_uno(&target, &html, lobby_chat).await;
                        return;
                    }
                    UnoOutcome::None => {}
                }
            }
        }

        // 4. Interactive Inline Calculator (`calc:<token>`), Font (`font:<uid>:<style>`), Settings (`setting:<act>:<uid>`)
        if let Some(tok) = data.strip_prefix("calc:") {
            let key = target.key();
            self.handle_calc_callback(cb_id, &key, tok, &target).await;
            return;
        }
        if let Some(rest) = data.strip_prefix("font:") {
            let segs: Vec<&str> = rest.splitn(2, ':').collect();
            if segs.len() == 2 {
                if let Ok(owner_uid) = segs[0].parse::<i64>() {
                    self.handle_font_callback(cb_id, owner_uid, segs[1], &target)
                        .await;
                    return;
                }
            }
        }
        if let Some(rest) = data.strip_prefix("setting:") {
            let segs: Vec<&str> = rest.splitn(2, ':').collect();
            if segs.len() == 2 {
                if let Ok(owner_uid) = segs[1].parse::<i64>() {
                    self.handle_setting_callback(cb_id, actor_id, owner_uid, segs[0], &target)
                        .await;
                    return;
                }
            }
        }

        // 4d. Owner Control Panel (`owner_panel_refresh` / `owner_panel_close`)
        if data == "owner_panel_refresh" || data == "owner_panel_close" {
            if actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Khusus Owner.", true).await;
                return;
            }
            if data == "owner_panel_close" {
                self.answer_callback(cb_id, "", false).await;
                if chat_id != 0 && msg_id != 0 {
                    let _ = self
                        .http
                        .post(self.api_url("deleteMessage"))
                        .json(&json!({ "chat_id": chat_id, "message_id": msg_id }))
                        .send()
                        .await;
                }
                return;
            }
            self.answer_callback(cb_id, "🔄 Memperbarui status server...", false)
                .await;
            let is_private = chat_id > 0;
            let (html, markup) = self.build_owner_panel(is_private).await;
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }

        // 4e. Rolling Cut-Off Settlement: Seller clicks `💳 Sudah Setor`
        if let Some(uid_str) = data.strip_prefix("seller_settle_req:") {
            let expected_uid = uid_str.trim().parse::<i64>().unwrap_or(0);
            if expected_uid != 0 && actor_id != expected_uid {
                self.answer_callback(
                    cb_id,
                    "⛔ Tombol ini hanya untuk pemilik akun seller tersebut.",
                    true,
                )
                .await;
                return;
            }
            let Some(seller) = self
                .db
                .get_seller_by_telegram_id(actor_id)
                .await
                .ok()
                .flatten()
            else {
                self.answer_callback(cb_id, "❌ Akun seller tidak ditemukan.", true)
                    .await;
                return;
            };
            match self.db.create_settlement_request(&seller.seller_id).await {
                Ok(stl) => {
                    self.answer_callback(
                        cb_id,
                        &format!(
                            "✅ Pengajuan {} dikirim ke Owner untuk konfirmasi!",
                            stl.settlement_id
                        ),
                        true,
                    )
                    .await;
                    self.notify_owner_settlement_request(&stl).await;
                    let (html, markup) = self
                        .build_mysales_payload(actor_id, actor_name, chat_id > 0)
                        .await;
                    self.edit_target_html(&target, &html, markup).await;
                }
                Err(e) => {
                    self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                }
            }
            return;
        }

        // 4f. Rolling Cut-Off Settlement: Owner approves/rejects from Telegram PM
        if let Some(stl_id) = data
            .strip_prefix("stl_approve ")
            .or_else(|| data.strip_prefix("stl_reject "))
        {
            if actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Khusus Owner.", true).await;
                return;
            }
            let approve = data.starts_with("stl_approve ");
            let stl_id = stl_id.trim();
            let res = if approve {
                self.db.approve_settlement(stl_id).await
            } else {
                self.db.reject_settlement(stl_id).await
            };
            match res {
                Ok(stl) => {
                    let period = cilik_db::format_period_range(&stl.period_start, &stl.period_end);
                    if approve {
                        self.answer_callback(cb_id, "✅ Setoran dikonfirmasi LUNAS!", false)
                            .await;
                        let done_html = format!(
                            "✅ <b>SETORAN DIKONFIRMASI LUNAS</b>\n\n\
                             • <b>ID Setoran:</b> <code>{}</code>\n\
                             • <b>Seller:</b> <b>{}</b> (<code>{}</code>)\n\
                             • <b>Periode:</b> <code>{}</code>\n\
                             • <b>Transaksi:</b> <code>{} trx</code>\n\
                             • <b>Total:</b> <b><code>{}</code></b>\n\
                             • <b>Dikonfirmasi:</b> <code>{}</code>",
                            escape_html(&stl.settlement_id),
                            escape_html(&stl.seller_name),
                            escape_html(&stl.seller_id),
                            escape_html(&period),
                            stl.tx_count,
                            cilik_db::format_idr(stl.amount),
                            escape_html(&stl.confirmed_at),
                        );
                        self.edit_target_html(&target, &done_html, None).await;
                        self.notify_seller_settlement_result(&stl, true).await;
                    } else {
                        self.answer_callback(cb_id, "❌ Pengajuan setoran ditolak.", false)
                            .await;
                        let rej_html = format!(
                            "❌ <b>PENGAJUAN SETORAN DITOLAK</b>\n\n\
                             • <b>ID Setoran:</b> <code>{}</code>\n\
                             • <b>Seller:</b> <b>{}</b> (<code>{}</code>)\n\
                             • <b>Periode:</b> <code>{}</code>\n\
                             • <b>Total:</b> <code>{}</code>\n\
                             • <b>Waktu:</b> <code>{}</code>\n\n\
                             <i>Tagihan transaksi dikembalikan ke status belum disetor.</i>",
                            escape_html(&stl.settlement_id),
                            escape_html(&stl.seller_name),
                            escape_html(&stl.seller_id),
                            escape_html(&period),
                            cilik_db::format_idr(stl.amount),
                            escape_html(&stl.confirmed_at),
                        );
                        self.edit_target_html(&target, &rej_html, None).await;
                        self.notify_seller_settlement_result(&stl, false).await;
                    }
                }
                Err(e) => {
                    self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                }
            }
            return;
        }

        // 4g. Large-duration Typo Guard Confirm / Cancel (`confirm_grant:...` / `cancel_grant:...`)
        if let Some(uid_str) = data.strip_prefix("cancel_grant:") {
            let expected_uid = uid_str.trim().parse::<i64>().unwrap_or(0);
            if expected_uid != 0 && actor_id != expected_uid && actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Hanya seller yang membuat perintah ini.", true)
                    .await;
                return;
            }
            self.answer_callback(cb_id, "❌ Aktivasi dibatalkan.", false)
                .await;
            self.edit_target_html(&target, "❌ <b>Aktivasi dibatalkan oleh seller.</b>", None)
                .await;
            return;
        }
        if let Some(rest) = data.strip_prefix("confirm_grant:") {
            let segs: Vec<&str> = rest.split(':').collect();
            if segs.len() == 4 {
                let expected_uid = segs[0].parse::<i64>().unwrap_or(0);
                let plan_cmd = if segs[1] == "p" { "joinpro" } else { "join" };
                let target_uid = segs[2].parse::<i64>().unwrap_or(0);
                let months = segs[3].parse::<i64>().unwrap_or(1);
                if expected_uid != 0 && actor_id != expected_uid {
                    self.answer_callback(cb_id, "⛔ Hanya seller yang membuat perintah ini.", true)
                        .await;
                    return;
                }
                self.answer_callback(cb_id, "⏳ Memproses aktivasi...", false)
                    .await;
                let seller_opt = self
                    .db
                    .upsert_seller(actor_id, actor_uname, actor_name)
                    .await
                    .ok();
                let source_key = format!("{chat_id}:cg:{msg_id}");
                match self
                    .execute_and_record_seller_grant(
                        chat_id,
                        actor_id,
                        actor_name,
                        seller_opt.as_ref(),
                        plan_cmd,
                        target_uid,
                        "",
                        "",
                        months,
                        &source_key,
                    )
                    .await
                {
                    Ok((full_reply, markup)) => {
                        self.edit_target_html(&target, &full_reply, Some(markup))
                            .await;
                    }
                    Err(err_html) => {
                        self.edit_target_html(&target, &err_html, None).await;
                    }
                }
                return;
            }
        }

        // 4h. Transaction Cancel / Duration Correction Menu (`tx_menu:` / `tx_back:` / `tx_cancel:` / `tx_months:` / `tx_setm:`)
        if let Some(tx_id) = data.strip_prefix("tx_menu:") {
            let Some(tx) = self.db.get_transaction_by_id(tx_id.trim()).await.ok().flatten() else {
                self.answer_callback(cb_id, "❌ Transaksi tidak ditemukan.", true)
                    .await;
                return;
            };
            if actor_id != tx.seller_telegram_id && actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Hanya seller pemilik transaksi atau Owner.", true)
                    .await;
                return;
            }
            if tx.status != "Success" {
                self.answer_callback(
                    cb_id,
                    &format!("ℹ️ Transaksi ini sudah berstatus {}.", tx.status),
                    true,
                )
                .await;
                return;
            }
            let buyer_has_ubot = self.db.get_ubot(tx.target_user_id).await.ok().flatten().is_some();
            let can_auto = cilik_db::is_auto_undo_eligible(&tx, Utc::now().timestamp(), buyer_has_ubot);
            let cancel_label = if can_auto {
                "↩️ Batalkan Langsung (Auto-Undo)"
            } else {
                "↩️ Ajukan Pembatalan ke Owner"
            };
            let menu_html = format!(
                "✏️ <b>Koreksi / Batal Transaksi</b>\n\n\
                 • <b>ID:</b> <code>{}</code>\n\
                 • <b>Target:</b> <code>{}</code>{}\n\
                 • <b>Plan:</b> <b>{}</b> | <code>{} bulan</code> (<code>{}</code>)\n\
                 • <b>Status Buyer:</b> <code>{}</code>\n\n\
                 Pilih tindakan di bawah:",
                escape_html(&tx.transaction_id),
                tx.target_user_id,
                if tx.target_username.is_empty() {
                    String::new()
                } else {
                    format!(" (@{})", escape_html(&tx.target_username))
                },
                escape_html(&tx.plan.to_uppercase()),
                tx.months,
                cilik_db::format_idr(tx.price),
                if buyer_has_ubot {
                    "Sudah Login Userbot"
                } else {
                    "Belum Login Userbot"
                },
            );
            let markup = json!({
                "inline_keyboard": [
                    [{ "text": cancel_label, "callback_data": format!("tx_cancel:{}", tx.transaction_id) }],
                    [{ "text": "🔢 Ubah Durasi Bulan", "callback_data": format!("tx_months:{}", tx.transaction_id) }],
                    [{ "text": "🔙 Kembali", "callback_data": format!("tx_back:{}", tx.transaction_id) }]
                ]
            });
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(&target, &menu_html, Some(markup)).await;
            return;
        }

        if let Some(tx_id) = data.strip_prefix("tx_back:") {
            let Some(tx) = self.db.get_transaction_by_id(tx_id.trim()).await.ok().flatten() else {
                self.answer_callback(cb_id, "❌ Transaksi tidak ditemukan.", true)
                    .await;
                return;
            };
            if actor_id != tx.seller_telegram_id && actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Akses ditolak.", true).await;
                return;
            }
            self.answer_callback(cb_id, "", false).await;
            let (html, markup) = self.build_transaction_receipt_view(&tx).await;
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }

        if let Some(tx_id) = data.strip_prefix("tx_cancel:") {
            let Some(tx) = self.db.get_transaction_by_id(tx_id.trim()).await.ok().flatten() else {
                self.answer_callback(cb_id, "❌ Transaksi tidak ditemukan.", true)
                    .await;
                return;
            };
            if actor_id != tx.seller_telegram_id && actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Hanya seller pemilik transaksi atau Owner.", true)
                    .await;
                return;
            }
            if tx.status != "Success" {
                self.answer_callback(
                    cb_id,
                    &format!("ℹ️ Transaksi sudah berstatus {}.", tx.status),
                    true,
                )
                .await;
                return;
            }
            let buyer_has_ubot = self.db.get_ubot(tx.target_user_id).await.ok().flatten().is_some();
            let can_auto = cilik_db::is_auto_undo_eligible(&tx, Utc::now().timestamp(), buyer_has_ubot);

            if can_auto || actor_id == self.config.owner_id {
                match self
                    .execute_cancel_transaction_and_rollback(&tx.transaction_id)
                    .await
                {
                    Ok(cancelled) => {
                        let _ = self
                            .db
                            .record_auto_undo_adjustment(
                                &cancelled,
                                if actor_id == self.config.owner_id {
                                    "Dibatalkan langsung oleh Owner"
                                } else {
                                    "Auto-Undo Seller (≤10 menit & buyer belum login)"
                                },
                            )
                            .await;
                        self.answer_callback(
                            cb_id,
                            "✅ Transaksi dibatalkan & akses user dicabut!",
                            true,
                        )
                        .await;
                        let cancelled_html = format!(
                            "↩️ <b>TRANSAKSI DIBATALKAN (AUTO-UNDO)</b>\n\n\
                             • <b>ID:</b> <code>{}</code>\n\
                             • <b>Target:</b> <code>{}</code>\n\
                             • <b>Plan:</b> <b>{}</b> | <code>{} bulan</code> (<code>{}</code>)\n\
                             • <b>Status:</b> <code>Cancelled (Tagihan Rp0)</code>\n\n\
                             <i>Akses userbot &amp; masa aktif user tujuan telah dicabut kembali.</i>",
                            escape_html(&cancelled.transaction_id),
                            cancelled.target_user_id,
                            escape_html(&cancelled.plan.to_uppercase()),
                            cancelled.months,
                            cilik_db::format_idr(cancelled.price),
                        );
                        self.edit_target_html(&target, &cancelled_html, None).await;
                        // Transparency log to Owner PM (when done by non-owner seller)
                        if self.config.owner_id != 0 && actor_id != self.config.owner_id {
                            let log_html = format!(
                                "↩️ <b>Info Auto-Undo Seller</b>\n\n\
                                 • <b>Seller:</b> <b>{}</b> (<code>{}</code>)\n\
                                 • <b>ID Transaksi:</b> <code>{}</code>\n\
                                 • <b>Target:</b> <code>{}</code> (belum login)\n\
                                 • <b>Nominal Dibatalkan:</b> <code>{}</code>\n\
                                 <i>Akses &amp; masa aktif otomatis dicabut.</i>",
                                escape_html(&cancelled.seller_name),
                                escape_html(&cancelled.seller_id),
                                escape_html(&cancelled.transaction_id),
                                cancelled.target_user_id,
                                cilik_db::format_idr(cancelled.price),
                            );
                            let _ = self.send_html(self.config.owner_id, &log_html).await;
                        }
                    }
                    Err(e) => {
                        self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                    }
                }
            } else {
                match self
                    .db
                    .create_adjustment_request(
                        &tx.transaction_id,
                        "cancel",
                        0,
                        "Salah User / Buyer Gajadi",
                        chat_id,
                        msg_id,
                    )
                    .await
                {
                    Ok(adj) => {
                        self.answer_callback(
                            cb_id,
                            &format!("⏳ Pengajuan {} dikirim ke Owner!", adj.adjustment_id),
                            true,
                        )
                        .await;
                        self.notify_owner_adjustment_request(&adj, buyer_has_ubot)
                            .await;
                        let wait_html = format!(
                            "⏳ <b>Menunggu Persetujuan Pembatalan dari Owner</b>\n\n\
                             • <b>ID Pengajuan:</b> <code>{}</code>\n\
                             • <b>Transaksi:</b> <code>{}</code> (<code>{}</code>)\n\
                             • <b>Target:</b> <code>{}</code>\n\n\
                             <i>Notifikasi telah dikirim ke Owner. Anda akan mendapat info begitu dikonfirmasi.</i>",
                            escape_html(&adj.adjustment_id),
                            escape_html(&adj.transaction_id),
                            cilik_db::format_idr(adj.old_price),
                            adj.target_user_id,
                        );
                        self.edit_target_html(&target, &wait_html, None).await;
                    }
                    Err(e) => {
                        self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                    }
                }
            }
            return;
        }

        if let Some(tx_id) = data.strip_prefix("tx_months:") {
            let Some(tx) = self.db.get_transaction_by_id(tx_id.trim()).await.ok().flatten() else {
                self.answer_callback(cb_id, "❌ Transaksi tidak ditemukan.", true)
                    .await;
                return;
            };
            if actor_id != tx.seller_telegram_id && actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Hanya seller pemilik transaksi atau Owner.", true)
                    .await;
                return;
            }
            let choices = [1_i64, 2, 3, 6, 12];
            let mut row1 = Vec::new();
            let mut row2 = Vec::new();
            for m in choices {
                if m == tx.months {
                    continue;
                }
                let btn = json!({
                    "text": format!("{m} Bln ({})", cilik_db::format_idr(cilik_db::calculate_sale_amount(tx.unit_price, m))),
                    "callback_data": format!("tx_setm:{}:{m}", tx.transaction_id)
                });
                if row1.len() < 2 {
                    row1.push(btn);
                } else {
                    row2.push(btn);
                }
            }
            let mut rows = Vec::new();
            if !row1.is_empty() {
                rows.push(row1);
            }
            if !row2.is_empty() {
                rows.push(row2);
            }
            rows.push(vec![json!({
                "text": "🔙 Kembali",
                "callback_data": format!("tx_menu:{}", tx.transaction_id)
            })]);
            let html = format!(
                "🔢 <b>Pilih Durasi yang Benar</b>\n\n\
                 • <b>Transaksi:</b> <code>{}</code>\n\
                 • <b>Durasi Saat Ini:</b> <code>{} bulan</code> (<code>{}</code>)\n\n\
                 <i>• Tambah bulan: langsung diproses otomatis.\n\
                 • Kurangi bulan: butuh 1-klik persetujuan Owner.</i>",
                escape_html(&tx.transaction_id),
                tx.months,
                cilik_db::format_idr(tx.price),
            );
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(&target, &html, Some(json!({ "inline_keyboard": rows })))
                .await;
            return;
        }

        if let Some(rest) = data.strip_prefix("tx_setm:") {
            let segs: Vec<&str> = rest.split(':').collect();
            if segs.len() == 2 {
                let tx_id = segs[0].trim();
                let new_m = segs[1].trim().parse::<i64>().unwrap_or(0);
                let Some(tx) = self.db.get_transaction_by_id(tx_id).await.ok().flatten() else {
                    self.answer_callback(cb_id, "❌ Transaksi tidak ditemukan.", true)
                        .await;
                    return;
                };
                if actor_id != tx.seller_telegram_id && actor_id != self.config.owner_id {
                    self.answer_callback(cb_id, "⛔ Hanya seller pemilik transaksi atau Owner.", true)
                        .await;
                    return;
                }
                if tx.status != "Success" {
                    self.answer_callback(
                        cb_id,
                        &format!("ℹ️ Transaksi sudah berstatus {}.", tx.status),
                        true,
                    )
                    .await;
                    return;
                }
                if !(tx.settlement_status.is_empty() || tx.settlement_status == "Unpaid") {
                    self.answer_callback(
                        cb_id,
                        &format!(
                            "⚠️ Transaksi sudah masuk setoran ({}) sehingga tidak bisa diubah.",
                            tx.settlement_status
                        ),
                        true,
                    )
                    .await;
                    return;
                }

                // Increasing duration (`new_m > tx.months`) or Owner direct edit -> apply IMMEDIATELY without approval!
                if new_m > tx.months || actor_id == self.config.owner_id {
                    let old_m = tx.months;
                    let old_p = tx.price;
                    match self
                        .execute_change_transaction_months(&tx.transaction_id, new_m)
                        .await
                    {
                        Ok((updated_tx, _delta, _new_exp)) => {
                            let _ = self
                                .db
                                .record_auto_upgrade_adjustment(&updated_tx, old_m, old_p)
                                .await;
                            self.answer_callback(
                                cb_id,
                                &format!(
                                    "✅ Durasi diubah ke {} bulan ({})!",
                                    updated_tx.months,
                                    cilik_db::format_idr(updated_tx.price)
                                ),
                                true,
                            )
                            .await;
                            let note = format!(
                                "✨ <i>Durasi diperbarui: {} bln → {} bln ({})</i>",
                                old_m,
                                updated_tx.months,
                                cilik_db::format_idr(updated_tx.price)
                            );
                            let (html, markup) = self
                                .build_transaction_receipt_view_with_note(&updated_tx, Some(&note))
                                .await;
                            self.edit_target_html(&target, &html, Some(markup)).await;
                            if self.config.logs_database_ubot != 0 {
                                let log_msg = format!(
                                    "✨ <b>TAMBAH DURASI</b>\nSeller: <b>{}</b> (<code>{}</code>)\nTransaksi: <code>{}</code>\nTarget: <code>{}</code>\nDurasi: <code>{} bln ({})</code> → <b><code>{} bln ({})</code></b>",
                                    escape_html(&updated_tx.seller_name),
                                    escape_html(&updated_tx.seller_id),
                                    escape_html(&updated_tx.transaction_id),
                                    updated_tx.target_user_id,
                                    old_m,
                                    cilik_db::format_idr(old_p),
                                    updated_tx.months,
                                    cilik_db::format_idr(updated_tx.price),
                                );
                                let _ = self.send_html(self.config.logs_database_ubot, &log_msg).await;
                            }
                        }
                        Err(e) => {
                            self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                        }
                    }
                    return;
                }

                // Reducing duration (`new_m < tx.months`) -> requires 1-click Owner approval
                let buyer_has_ubot = self.db.get_ubot(tx.target_user_id).await.ok().flatten().is_some();
                match self
                    .db
                    .create_adjustment_request(
                        &tx.transaction_id,
                        "change_months",
                        new_m,
                        &format!("Koreksi durasi {} -> {} bulan", tx.months, new_m),
                        chat_id,
                        msg_id,
                    )
                    .await
                {
                    Ok(adj) => {
                        self.answer_callback(
                            cb_id,
                            &format!("⏳ Pengajuan {} dikirim ke Owner!", adj.adjustment_id),
                            true,
                        )
                        .await;
                        self.notify_owner_adjustment_request(&adj, buyer_has_ubot)
                            .await;
                        let wait_html = format!(
                            "⏳ <b>Menunggu Persetujuan Koreksi Durasi dari Owner</b>\n\n\
                             • <b>ID Pengajuan:</b> <code>{}</code>\n\
                             • <b>Transaksi:</b> <code>{}</code>\n\
                             • <b>Perubahan:</b> <code>{} bln ({})</code> → <b><code>{} bln ({})</code></b>\n\n\
                             <i>Userbot buyer tetap aktif normal. Menunggu 1-klik konfirmasi Owner.</i>",
                            escape_html(&adj.adjustment_id),
                            escape_html(&adj.transaction_id),
                            adj.old_months,
                            cilik_db::format_idr(adj.old_price),
                            adj.new_months,
                            cilik_db::format_idr(adj.new_price),
                        );
                        self.edit_target_html(&target, &wait_html, None).await;
                    }
                    Err(e) => {
                        self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                    }
                }
                return;
            }
        }

        // 4i. Owner Approves / Rejects Cancel or Duration Correction from PM (`adj_approve ` / `adj_reject `)
        if let Some(adj_id) = data
            .strip_prefix("adj_approve ")
            .or_else(|| data.strip_prefix("adj_reject "))
        {
            if actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Khusus Owner.", true).await;
                return;
            }
            let approve = data.starts_with("adj_approve ");
            let adj_id = adj_id.trim();
            let Some(adj_cur) = self.db.get_adjustment_by_id(adj_id).await.ok().flatten() else {
                self.answer_callback(cb_id, "❌ Data pengajuan tidak ditemukan.", true)
                    .await;
                return;
            };
            if adj_cur.status != "Pending" {
                self.answer_callback(
                    cb_id,
                    &format!("ℹ️ Pengajuan {} sudah berstatus {}.", adj_cur.adjustment_id, adj_cur.status),
                    true,
                )
                .await;
                return;
            }

            if approve {
                let apply_res = if adj_cur.kind == "change_months" {
                    self.execute_change_transaction_months(&adj_cur.transaction_id, adj_cur.new_months)
                        .await
                        .map(|_| ())
                } else {
                    self.execute_cancel_transaction_and_rollback(&adj_cur.transaction_id)
                        .await
                        .map(|_| ())
                };
                match apply_res {
                    Ok(()) => {
                        if let Ok(done_adj) = self.db.resolve_adjustment_status(adj_id, "Approved").await {
                            self.answer_callback(cb_id, "✅ Koreksi disetujui & diterapkan!", false)
                                .await;
                            let detail_line = if done_adj.kind == "change_months" {
                                format!(
                                    "<code>{} bln ({})</code> → <b><code>{} bln ({})</code></b>",
                                    done_adj.old_months,
                                    cilik_db::format_idr(done_adj.old_price),
                                    done_adj.new_months,
                                    cilik_db::format_idr(done_adj.new_price),
                                )
                            } else {
                                format!(
                                    "<b>Dibatalkan &amp; Akses Dicabut</b> (<code>{}</code> → <code>Rp0</code>)",
                                    cilik_db::format_idr(done_adj.old_price)
                                )
                            };
                            let done_html = format!(
                                "✅ <b>KOREKSI DISETUJUI</b>\n\n\
                                 • <b>ID Pengajuan:</b> <code>{}</code>\n\
                                 • <b>Transaksi:</b> <code>{}</code>\n\
                                 • <b>Seller:</b> <b>{}</b> (<code>{}</code>)\n\
                                 • <b>Target:</b> <code>{}</code>\n\
                                 • <b>Hasil:</b> {detail_line}\n\
                                 • <b>Waktu:</b> <code>{}</code>",
                                escape_html(&done_adj.adjustment_id),
                                escape_html(&done_adj.transaction_id),
                                escape_html(&done_adj.seller_name),
                                escape_html(&done_adj.seller_id),
                                done_adj.target_user_id,
                                escape_html(&done_adj.resolved_at),
                            );
                            self.edit_target_html(&target, &done_html, None).await;
                            self.update_origin_adjustment_message(&done_adj, true).await;
                            self.notify_seller_adjustment_result(&done_adj, true).await;
                        }
                    }
                    Err(e) => {
                        self.answer_callback(cb_id, &format!("⚠️ Gagal: {e}"), true)
                            .await;
                    }
                }
            } else {
                match self.db.resolve_adjustment_status(adj_id, "Rejected").await {
                    Ok(rej_adj) => {
                        self.answer_callback(cb_id, "❌ Pengajuan koreksi ditolak.", false)
                            .await;
                        let rej_html = format!(
                            "❌ <b>KOREKSI DITOLAK</b>\n\n\
                             • <b>ID Pengajuan:</b> <code>{}</code>\n\
                             • <b>Transaksi:</b> <code>{}</code>\n\
                             • <b>Seller:</b> <b>{}</b> (<code>{}</code>)\n\
                             • <b>Waktu:</b> <code>{}</code>\n\n\
                             <i>Transaksi &amp; masa aktif buyer tetap tidak berubah.</i>",
                            escape_html(&rej_adj.adjustment_id),
                            escape_html(&rej_adj.transaction_id),
                            escape_html(&rej_adj.seller_name),
                            escape_html(&rej_adj.seller_id),
                            escape_html(&rej_adj.resolved_at),
                        );
                        self.edit_target_html(&target, &rej_html, None).await;
                        self.update_origin_adjustment_message(&rej_adj, false).await;
                        self.notify_seller_adjustment_result(&rej_adj, false).await;
                    }
                    Err(e) => {
                        self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                    }
                }
            }
            return;
        }

        // 4j. Owner Approves / Rejects Account Transfer (`trf_approve ` / `trf_reject `)
        if let Some(trf_id) = data
            .strip_prefix("trf_approve ")
            .or_else(|| data.strip_prefix("trf_reject "))
        {
            if actor_id != self.config.owner_id {
                self.answer_callback(cb_id, "⛔ Khusus Owner.", true).await;
                return;
            }
            let approve = data.starts_with("trf_approve ");
            let trf_id = trf_id.trim();
            let Some(trf_cur) = self
                .db
                .get_account_transfer_by_id(trf_id)
                .await
                .ok()
                .flatten()
            else {
                self.answer_callback(cb_id, "❌ Pengajuan pindah akun tidak ditemukan.", true)
                    .await;
                return;
            };
            if trf_cur.status != "Pending" {
                self.answer_callback(
                    cb_id,
                    &format!("ℹ️ Pengajuan {} sudah berstatus {}.", trf_cur.transfer_id, trf_cur.status),
                    true,
                )
                .await;
                return;
            }

            if approve {
                match self
                    .execute_account_transfer(trf_cur.old_user_id, trf_cur.new_user_id)
                    .await
                {
                    Ok((done_plan, rem_secs, new_exp)) => {
                        if let Ok(done_trf) = self
                            .db
                            .resolve_account_transfer_status(trf_id, "Approved")
                            .await
                        {
                            self.answer_callback(cb_id, "✅ Pindah akun disetujui & selesai!", false)
                                .await;
                            let rem_str = cilik_db::format_remaining_duration(rem_secs);
                            let exp_wib = new_exp
                                .with_timezone(&Jakarta)
                                .format("%d-%B-%Y %H:%M WIB")
                                .to_string();
                            let done_html = format!(
                                "✅ <b>PINDAH AKUN DISETUJUI</b>\n\n\
                                 • <b>ID:</b> <code>{}</code>\n\
                                 • <b>Pengaju:</b> <b>{}</b>\n\
                                 • <b>Akun Lama:</b> <code>{}</code> <i>(dicabut)</i>\n\
                                 • <b>Akun Baru:</b> <code>{}</code>\n\
                                 • <b>Plan:</b> <b>{}</b> | <b>Sisa:</b> <code>{rem_str}</code>\n\
                                 • <b>Expired Baru:</b> <code>{exp_wib}</code>\n\
                                 • <b>Tagihan Seller:</b> <code>Rp0 (Kompensasi)</code>",
                                escape_html(&done_trf.transfer_id),
                                escape_html(&done_trf.requester_name),
                                done_trf.old_user_id,
                                done_trf.new_user_id,
                                done_plan.to_uppercase(),
                            );
                            self.edit_target_html(&target, &done_html, None).await;
                            self.update_origin_transfer_message(&done_trf, true, Some(new_exp))
                                .await;
                            self.notify_requester_transfer_result(&done_trf, true, Some(new_exp))
                                .await;
                        }
                    }
                    Err(e) => {
                        self.answer_callback(cb_id, &format!("⚠️ Gagal: {e}"), true)
                            .await;
                    }
                }
            } else {
                match self
                    .db
                    .resolve_account_transfer_status(trf_id, "Rejected")
                    .await
                {
                    Ok(rej_trf) => {
                        self.answer_callback(cb_id, "❌ Pengajuan pindah akun ditolak.", false)
                            .await;
                        let rej_html = format!(
                            "❌ <b>PINDAH AKUN DITOLAK</b>\n\n\
                             • <b>ID:</b> <code>{}</code>\n\
                             • <b>Pengaju:</b> <b>{}</b>\n\
                             • <b>Akun Lama:</b> <code>{}</code> → <code>{}</code>\n\
                             • <b>Waktu:</b> <code>{}</code>",
                            escape_html(&rej_trf.transfer_id),
                            escape_html(&rej_trf.requester_name),
                            rej_trf.old_user_id,
                            rej_trf.new_user_id,
                            escape_html(&rej_trf.resolved_at),
                        );
                        self.edit_target_html(&target, &rej_html, None).await;
                        self.update_origin_transfer_message(&rej_trf, false, None)
                            .await;
                        self.notify_requester_transfer_result(&rej_trf, false, None)
                            .await;
                    }
                    Err(e) => {
                        self.answer_callback(cb_id, &format!("⚠️ {e}"), true).await;
                    }
                }
            }
            return;
        }

        // 4c. Inline YouTube Download buttons (`download_video <id>` / `download_audio <id>`)
        if let Some(vid) = data
            .strip_prefix("download_video ")
            .or_else(|| data.strip_prefix("download_audio "))
        {
            let video_id = vid.trim().to_string();
            let is_audio = data.starts_with("download_audio ");
            self.answer_callback(
                cb_id,
                if is_audio {
                    "🎵 Mengunduh audio YouTube..."
                } else {
                    "🎬 Mengunduh video YouTube..."
                },
                false,
            )
            .await;
            let bot = self.clone();
            let target_owned = target.clone();
            tokio::spawn(async move {
                bot.handle_yt_download_callback(actor_id, video_id, is_audio, target_owned)
                    .await;
            });
            return;
        }

        // 4b. Bot PM Settings (`setting_ubot`), Interactive Notes Manager (`notes_set`, etc.),
        // Live Callback Note Switching (`call_notes_sample`), & Markdown Help Toggle (`mrkdwn_user`/`mrkdwn_back`)
        if self
            .handle_notes_and_settings_callback(
                cb_id,
                data,
                actor_id,
                actor_name,
                actor_uname,
                chat_id,
                &target,
            )
            .await
        {
            return;
        }

        // 5. v1-Parity Help Pagination, Sub-menus, Ignore & Close buttons!
        if data == "ignore" {
            self.answer_callback(cb_id, "📍 Posisi menu", false).await;
            return;
        }

        if data == "0_cls" {
            self.answer_callback(cb_id, "", false).await;
            if let EditTarget::Chat { chat_id: cid, message_id: mid } = &target {
                let _ = self
                    .http
                    .post(self.api_url("deleteMessage"))
                    .json(&json!({"chat_id": cid, "message_id": mid}))
                    .send()
                    .await;
            }
            return;
        }

        if let Some(rest) = data.strip_prefix("close ") {
            let segs: Vec<&str> = rest.split_whitespace().collect();
            let owner_uid = segs.first().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            if owner_uid != 0 && actor_id != owner_uid {
                self.answer_callback(cb_id, "❌ ini bukan button anda", true)
                    .await;
                return;
            }
            self.answer_callback(cb_id, "", false).await;

            let orig_msg_id = segs.get(1).and_then(|s| s.parse::<i32>().ok());
            let target_chat_id = segs.get(2).and_then(|s| s.parse::<i64>().ok());

            match &target {
                EditTarget::Chat { chat_id: cid, message_id: mid } => {
                    let _ = self
                        .http
                        .post(self.api_url("deleteMessage"))
                        .json(&json!({"chat_id": cid, "message_id": mid}))
                        .send()
                        .await;
                }
                EditTarget::Inline(inline_id) => {
                    // Unpack Telegram `inline_message_id` (20-byte & 24-byte MTProto formats) just like v1 `unpackInlineMessage`
                    // so the userbot truly DELETES BOTH the inline `.help`/`.alive`/note message AND the original command message!
                    let unpacked = cilik_plugins::manager::unpack_inline_message_id(inline_id);
                    let decoded_chat = unpacked.map(|(c, _)| c);
                    let inline_mid = unpacked.map(|(_, m)| m);

                    let effective_chat = target_chat_id.or(decoded_chat).unwrap_or(owner_uid);
                    let bare_chat = cilik_plugins::manager::bare_id_from_chat_id(effective_chat);
                    let cached_orig = self
                        .last_inline_orig_msg
                        .remove(&(owner_uid, bare_chat))
                        .map(|(_, (m, _))| m);

                    let mut ids_to_delete: Vec<i32> = Vec::with_capacity(2);
                    if let Some(m) = inline_mid.filter(|&id| id > 0) {
                        ids_to_delete.push(m);
                    }
                    if let Some(m) = orig_msg_id.or(cached_orig).filter(|&id| id > 0) {
                        if !ids_to_delete.contains(&m) {
                            ids_to_delete.push(m);
                        }
                    }

                    let mut deleted = false;
                    if !ids_to_delete.is_empty() {
                        deleted = self
                            .clients
                            .delete_messages_for_user(owner_uid, effective_chat, &ids_to_delete)
                            .await;
                        if !deleted {
                            if let Some(dc) = decoded_chat {
                                if dc != effective_chat {
                                    deleted = self
                                        .clients
                                        .delete_messages_for_user(owner_uid, dc, &ids_to_delete)
                                        .await;
                                }
                            }
                        }
                    }
                    if !deleted {
                        warn!(
                            owner_uid,
                            effective_chat,
                            ?ids_to_delete,
                            "Inline close could not delete message via userbot client"
                        );
                    }
                }
            }
            return;
        }

        if let Some(inner) = data.strip_prefix("help_module(").and_then(|s| s.strip_suffix(')')) {
            if let Some((slug, page_str)) = inner.rsplit_once(',') {
                let page = page_str.parse::<usize>().unwrap_or(0);
                let prefixes = self.get_user_prefixes_live(actor_id).await;
                self.answer_callback(cb_id, "", false).await;
                let (html, markup) = build_v1_module_detail(slug, page, actor_id, &prefixes);
                self.edit_target_html(&target, &html, Some(markup)).await;
                return;
            }
        }
        if let Some(inner) = data.strip_prefix("help_prev(").and_then(|s| s.strip_suffix(')')) {
            let curr = inner.parse::<usize>().unwrap_or(0);
            let max_pages = ((HELP_MODULES.len() + 1) / 2 + 3) / 4;
            let prev = if curr == 0 { max_pages.saturating_sub(1) } else { curr - 1 };
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            let (html, markup) = build_v1_help_page(prev, &prefixes, &format!("close {actor_id}"));
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }
        if let Some(inner) = data.strip_prefix("help_next(").and_then(|s| s.strip_suffix(')')) {
            let curr = inner.parse::<usize>().unwrap_or(0);
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            let (html, markup) =
                build_v1_help_page(curr + 1, &prefixes, &format!("close {actor_id}"));
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }
        if let Some(inner) = data.strip_prefix("help_back(").and_then(|s| s.strip_suffix(')')) {
            let page = inner.parse::<usize>().unwrap_or(0);
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            let (html, markup) = build_v1_help_page(page, &prefixes, &format!("close {actor_id}"));
            self.answer_callback(cb_id, "", false).await;
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }
        if let Some(rest) = data.strip_prefix("admin ") {
            let segs: Vec<&str> = rest.split_whitespace().collect();
            let action = segs.first().copied().unwrap_or("admin_back");
            let page = segs.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            self.answer_callback(cb_id, "", false).await;
            let (html, markup) = build_v1_admin_submenu(action, page, actor_id, &prefixes);
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }
        if let Some(rest) = data.strip_prefix("game_help ") {
            let segs: Vec<&str> = rest.split_whitespace().collect();
            let action = segs.first().copied().unwrap_or("back");
            let page = segs.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            self.answer_callback(cb_id, "", false).await;
            let (html, markup) = build_v1_game_submenu(action, page, actor_id, &prefixes);
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }
        if let Some(rest) = data.strip_prefix("trans_code ") {
            let segs: Vec<&str> = rest.split_whitespace().collect();
            let action = segs.first().copied().unwrap_or("lang_back");
            let page = segs.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            self.answer_callback(cb_id, "", false).await;
            let (html, markup) = build_v1_trans_submenu(action, page, actor_id, &prefixes);
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }
        if let Some(rest) = data.strip_prefix("fun_code ") {
            let segs: Vec<&str> = rest.split_whitespace().collect();
            let action = segs.first().copied().unwrap_or("un_fun_back");
            let page = segs.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            self.answer_callback(cb_id, "", false).await;
            let (html, markup) = build_v1_fun_submenu(action, page, actor_id, &prefixes);
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }
        if data.starts_with("prev_anim ")
            || data.starts_with("next_anim ")
            || data.starts_with("custom_anim ")
            || data.starts_with("anim_menu ")
        {
            let segs: Vec<&str> = data.split_whitespace().collect();
            let kind = segs.first().copied().unwrap_or("");
            let range = segs.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
            let back_page = segs.get(2).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
            let prefixes = self.get_user_prefixes_live(actor_id).await;
            match kind {
                "prev_anim" => {
                    if range > 1 {
                        self.answer_callback(cb_id, "", false).await;
                        let (html, markup) =
                            build_v1_anim_page(range - 1, back_page, actor_id, &prefixes);
                        self.edit_target_html(&target, &html, Some(markup)).await;
                    } else {
                        self.answer_callback(cb_id, "next »", true).await;
                    }
                }
                "next_anim" => {
                    if range < 3 {
                        self.answer_callback(cb_id, "", false).await;
                        let (html, markup) =
                            build_v1_anim_page(range + 1, back_page, actor_id, &prefixes);
                        self.edit_target_html(&target, &html, Some(markup)).await;
                    } else {
                        self.answer_callback(cb_id, "« prev", true).await;
                    }
                }
                "custom_anim" => {
                    self.answer_callback(cb_id, "", false).await;
                    let (html, markup) =
                        build_v1_custom_anim_help(range, back_page, actor_id, &prefixes);
                    self.edit_target_html(&target, &html, Some(markup)).await;
                }
                _ => {
                    self.answer_callback(cb_id, "", false).await;
                    let (html, markup) = build_v1_anim_page(range, back_page, actor_id, &prefixes);
                    self.edit_target_html(&target, &html, Some(markup)).await;
                }
            }
            return;
        }
        // Backwards compatibility for any old `help:page:` buttons still in chat
        if let Some(rest) = data.strip_prefix("help:") {
            self.answer_callback(cb_id, "", false).await;
            let prefixes = self.clients.get_prefixes(actor_id);
            let page = rest
                .strip_prefix("page:")
                .and_then(|p| p.parse::<usize>().ok())
                .unwrap_or(0);
            let (html, markup) = build_v1_help_page(page, &prefixes, &format!("close {actor_id}"));
            self.edit_target_html(&target, &html, Some(markup)).await;
            return;
        }

        // 5. Restart Userbot (`restart_client`)
        if data == "restart_client" {
            self.answer_callback(cb_id, "Memulai ulang userbot...", false).await;
            if let Ok(Some(rec)) = self.db.get_ubot(actor_id).await {
                match self.clients.hot_add_client(rec).await {
                    Ok(_) => {
                        let prefs = self
                            .db
                            .get_prefixes(actor_id)
                            .await
                            .unwrap_or_else(|_| self.clients.get_prefixes(actor_id));
                        let first_prefix = prefs.first().map(String::as_str).unwrap_or(".");
                        let ping_cmd = escape_html(&format!("{first_prefix}ping"));
                        self.edit_html(
                            chat_id,
                            msg_id,
                            &format!(
                                "<b>Userbot berhasil di-restart.</b>\nKetik <code>{ping_cmd}</code> untuk melanjutkan."
                            ),
                        )
                        .await;
                    }
                    Err(e) => {
                        self.edit_html(
                            chat_id,
                            msg_id,
                            &format!(
                                "Gagal melakukan restart: <code>{}</code>\nGunakan <code>/buatbot</code> untuk login ulang.",
                                escape_html(&e.to_string())
                            ),
                        )
                        .await;
                    }
                }
            } else {
                self.edit_html(
                    chat_id,
                    msg_id,
                    "Data sesi tidak ditemukan. Gunakan <code>/buatbot</code> untuk memasang ulang.",
                )
                .await;
            }
            return;
        }

        self.answer_callback(cb_id, "", false).await;

        match data {
            "start_payment" if chat_id != 0 => {
                let msg = "🌟 <b>Order Riaa Userbot</b>\n\n\
                           • <b>Fitur Lengkap:</b> <a href=\"https://t.me/katalogbottelegram/3\">Lihat Fitur</a>\n\
                           • <b>Tutorial Pemasangan:</b> <a href=\"https://t.me/katalogbottelegram\">Lihat Tutorial</a>\n\
                           • <b>Grup Support:</b> @Cuapcuapin\n\n\
                           <i>ORDER = SETUJU DAN PAHAM RESIKO</i>";
                let markup = json!({
                    "inline_keyboard": [
                        [{"text": "✅ Setuju & Lanjutkan", "callback_data": "start_buy_admin_random"}],
                        [{"text": "❌ Batalkan", "callback_data": "start_back"}]
                    ]
                });
                self.edit_target_html(&target, msg, Some(markup)).await;
            }
            "start_buy_admin_random" if chat_id != 0 => {
                let admin_id = self
                    .config
                    .admins
                    .iter()
                    .copied()
                    .find(|id| *id != self.config.owner_id)
                    .unwrap_or(self.config.owner_id);
                let msg = "👨🏻‍💻 Silahkan hubungi admin dibawah ini untuk order userbot <b>Riaa Userbot.</b>";
                let markup = json!({
                    "inline_keyboard": [
                        [{"text": "👮‍♂ Admin", "url": format!("tg://openmessage?user_id={admin_id}")}],
                        [{"text": "Kembali", "callback_data": "start_payment"}]
                    ]
                });
                self.edit_target_html(&target, msg, Some(markup)).await;
            }
            "about_start" if chat_id != 0 => {
                let msg = "Dengan <b>Riaa Userbot</b>, Anda dapat melakukan hal-hal berikut:\n\n\
                           • Gcast pesan ke semua grup/pengguna\n\
                           • Kelola grup/channel\n\
                           • Unduh media dari TikTok, Instagram, dll\n\
                           • Konversi media (video ⇌ mp3)\n\
                           • Simpan media dari pesan terbatas\n\
                           • Auto-responder pesan &amp; PM Welcome\n\
                           • Fake OS &amp; join voice chat dengan bot\n\
                           • Gunakan AI / ChatGPT\n\
                           • Buat stiker\n\n\
                           <i>...dan banyak lagi!</i>";
                let markup = json!({
                    "inline_keyboard": [[{"text": "Kembali", "callback_data": "start_back"}]]
                });
                self.edit_target_html(&target, msg, Some(markup)).await;
            }
            "start_home" | "start_back" if chat_id != 0 => {
                let (html, markup) = self.build_start_menu(actor_id, actor_name).await;
                self.edit_target_html(&target, &html, Some(markup)).await;
            }
            "saya_start" if chat_id != 0 => {
                let plan = self.db.get_plan(actor_id).await.unwrap_or_else(|_| "Belum Aktif".into());
                let exp_opt = self.db.get_date_end(actor_id).await.ok().flatten();
                let exp = exp_opt
                    .map(|d| {
                        let rem_days = (d - Utc::now()).num_days().max(0);
                        format!(
                            "{} | Sisa {} hari",
                            d.with_timezone(&Jakarta).format("%d-%B-%Y"),
                            rem_days
                        )
                    })
                    .unwrap_or_else(|| "-".into());
                let prefs = cilik_plugins::command::format_prefixes_display(
                    &self.get_user_prefixes_live(actor_id).await,
                );
                let role = if actor_id == self.config.owner_id {
                    "Founder"
                } else if self.config.is_admin(actor_id) {
                    "Admin"
                } else {
                    "User"
                };
                let online = if self.clients.is_online(actor_id) { "Running 🟢" } else { "Stopped 🔴" };
                let seller_admin = self
                    .db
                    .get_seller_buyer(actor_id)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(self.config.owner_id);
                let markup = json!({
                    "inline_keyboard": [
                        [
                            {"text": "💳 Perpanjang", "url": format!("tg://openmessage?user_id={seller_admin}")},
                            {"text": "⚙️ Setting Ubot", "callback_data": "setting_ubot"}
                        ],
                        [
                            {"text": "📝 Setting Notes", "callback_data": "notes_set"},
                            {"text": "🔄 Restart Ubot", "callback_data": "restart_client"}
                        ],
                        [
                            {"text": "🔙 Kembali", "callback_data": "start_back"}
                        ]
                    ]
                });
                let profile_html = format!(
                    "<a href=\"https://t.me/riaa_userbot\"><b>Riaa Userbot</b></a>\n\n\
                     • <b>Status:</b> {online} | {role}\n\
                     • <b>Plan:</b> <b><i>{}</i></b>\n\
                     • <b>ID:</b> <code>{actor_id}</code>\n\
                     • <b>Prefix:</b> <code>{}</code>\n\
                     • <b>Expired:</b> <code>{exp}</code>",
                    escape_html(&plan),
                    escape_html(&prefs),
                );
                self.edit_target_html(&target, &profile_html, Some(markup)).await;
            }
            "tutorial" if chat_id != 0 => {
                let markup = json!({
                    "inline_keyboard": [
                        [{"text": "Tutorial Video", "url": "https://t.me/katalogbottelegram"}],
                        [{"text": "Kembali", "callback_data": "start_back"}]
                    ]
                });
                self.edit_target_html(
                    &target,
                    "<b>Panduan Pemasangan Riaa Userbot</b>\n\n\
                     1. Hubungi seller atau admin untuk aktivasi paket.\n\
                     2. Ketik <code>/buatbot</code> lalu tekan <b>Buat via Web App</b>, atau gunakan cara manual <code>/buatbot api_id api_hash</code> (ambil dari my.telegram.org/apps).\n\
                     3. Selesaikan proses login (QR Code atau Nomor HP + OTP) serta verifikasi 2FA jika aktif.\n\
                     4. Userbot akan aktif secara otomatis.",
                    Some(markup),
                )
                .await;
            }
            _ => {}
        }
    }

    pub(crate) async fn answer_callback(&self, cb_id: &str, text: &str, show_alert: bool) {
        let mut payload = json!({
            "callback_query_id": cb_id,
            "show_alert": show_alert
        });
        if !text.is_empty() {
            payload["text"] = json!(text);
        }
        let _ = self
            .http
            .post(self.api_url("answerCallbackQuery"))
            .json(&payload)
            .send()
            .await;
    }

    pub(crate) async fn edit_target_html(
        &self,
        target: &EditTarget,
        html: &str,
        markup: Option<Value>,
    ) {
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
        let _ = self
            .http
            .post(self.api_url("editMessageText"))
            .json(&payload)
            .send()
            .await;
    }

    async fn edit_target_uno(&self, target: &EditTarget, html: &str, lobby_chat: i64) {
        let markup = json!({
            "inline_keyboard": [
                [
                    {"text": "➕ Gabung UNO", "callback_data": format!("uno:join:{lobby_chat}")},
                    {"text": "▶️ Mulai Game", "callback_data": format!("uno:start:{lobby_chat}")}
                ],
                [
                    {"text": "🃏 Tarik Kartu / Main", "callback_data": format!("uno:play:{lobby_chat}")}
                ]
            ]
        });
        self.edit_target_html(target, html, Some(markup)).await;
    }

    async fn edit_html(&self, chat_id: i64, message_id: i64, html: &str) {
        self.edit_target_html(
            &EditTarget::Chat { chat_id, message_id },
            html,
            None,
        )
        .await;
    }

    async fn download_bot_file(&self, file_id: &str) -> anyhow::Result<Vec<u8>> {
        let resp: Value = self
            .http
            .get(self.api_url("getFile"))
            .query(&[("file_id", file_id)])
            .send()
            .await?
            .json()
            .await?;
        let file_size = resp
            .pointer("/result/file_size")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        if file_size > MAX_BOT_DOWNLOAD_BYTES {
            anyhow::bail!("Ukuran file melebihi batas 20 MB");
        }
        let file_path = resp
            .pointer("/result/file_path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("file_path tidak ditemukan dari Bot API"))?;
        let url = format!(
            "https://api.telegram.org/file/bot{}/{file_path}",
            self.config.bot_token
        );
        let bytes = self.http.get(url).send().await?.bytes().await?;
        if bytes.len() > MAX_BOT_DOWNLOAD_BYTES {
            anyhow::bail!("Ukuran file melebihi batas 20 MB");
        }
        Ok(bytes.to_vec())
    }

    async fn send_document_bytes(
        &self,
        chat_id: i64,
        filename: &str,
        bytes: Vec<u8>,
        caption: &str,
    ) -> anyhow::Result<()> {
        let form = reqwest::multipart::Form::new()
            .text("chat_id", chat_id.to_string())
            .text("caption", caption.to_string())
            .text("parse_mode", "HTML")
            .part(
                "document",
                reqwest::multipart::Part::bytes(bytes).file_name(filename.to_string()),
            );
        self.http
            .post(self.api_url("sendDocument"))
            .multipart(form)
            .send()
            .await?;
        Ok(())
    }

    async fn send_photo_bytes(&self, chat_id: i64, filename: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        let form = reqwest::multipart::Form::new()
            .text("chat_id", chat_id.to_string())
            .part(
                "photo",
                reqwest::multipart::Part::bytes(bytes).file_name(filename.to_string()),
            );
        self.http
            .post(self.api_url("sendPhoto"))
            .multipart(form)
            .send()
            .await?;
        Ok(())
    }

    async fn convert_pdf_to_images(&self, chat_id: i64, file_id: &str) -> anyhow::Result<()> {
        let pdf_bytes = self.download_bot_file(file_id).await?;
        let dir = tempfile::tempdir()?;
        let pdf_path = dir.path().join("input.pdf");
        tokio::fs::write(&pdf_path, &pdf_bytes).await?;

        let out_prefix = dir.path().join("page");
        let mut cmd = tokio::process::Command::new("pdftoppm");
        cmd.args([
            "-jpeg",
            "-r",
            "150",
            "-l",
            "20",
            pdf_path.to_str().unwrap_or(""),
            out_prefix.to_str().unwrap_or(""),
        ])
        .kill_on_drop(true);
        let status = tokio::time::timeout(Duration::from_secs(60), cmd.status())
            .await
            .map_err(|_| anyhow::anyhow!("Konversi PDF timeout (>60 detik)"))?
            .map_err(|_| anyhow::anyhow!("Utilitas pdftoppm (poppler-utils) belum terpasang di server"))?;
        if !status.success() {
            anyhow::bail!("pdftoppm gagal merender PDF");
        }

        let mut pages = Vec::new();
        let mut rd = tokio::fs::read_dir(dir.path()).await?;
        while let Some(entry) = rd.next_entry().await? {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("jpg") {
                pages.push(p);
            }
        }
        pages.sort();
        if pages.is_empty() {
            anyhow::bail!("Tidak ada halaman gambar yang dihasilkan");
        }

        for (i, page_path) in pages.into_iter().take(20).enumerate() {
            if let Ok(bytes) = tokio::fs::read(&page_path).await {
                let _ = self
                    .send_photo_bytes(chat_id, &format!("page_{}.jpg", i + 1), bytes)
                    .await;
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
        }
        Ok(())
    }

    /// Resolve a target user from numeric `user_id`, Telegram `text_mention`, `@username` / `t.me/username`
    /// (via an online MTProto client), or `reply_to_message.from`.
    async fn resolve_target_user(
        &self,
        msg: &Value,
        arg: Option<&str>,
    ) -> std::result::Result<(i64, Option<String>), String> {
        if let Some(raw) = arg {
            let trimmed = raw.trim();
            if let Ok(uid) = trimmed.parse::<i64>() {
                if uid > 0 {
                    return Ok((uid, None));
                }
            }
            if let Some(entities) = msg.get("entities").and_then(|v| v.as_array()) {
                for ent in entities {
                    if ent.get("type").and_then(|v| v.as_str()) == Some("text_mention") {
                        if let Some(uid) = ent.pointer("/user/id").and_then(|v| v.as_i64()) {
                            let name = ent
                                .pointer("/user/first_name")
                                .and_then(|v| v.as_str())
                                .map(String::from);
                            return Ok((uid, name));
                        }
                    }
                }
            }
            return self
                .clients
                .resolve_username_user(trimmed)
                .await
                .map(|(uid, name)| (uid, Some(name)));
        }

        if let Some(uid) = msg.pointer("/reply_to_message/from/id").and_then(|v| v.as_i64()) {
            let name = msg
                .pointer("/reply_to_message/from/first_name")
                .and_then(|v| v.as_str())
                .map(String::from);
            return Ok((uid, name));
        }

        Err("Berikan <code>@username</code>, <code>user_id</code>, atau balas pesan user.".to_string())
    }

    /// Returns `true` only if the user is an Admin/Owner OR is registered (`prem`) AND has an unexpired `date_end`.
    async fn can_create_userbot(&self, user_id: i64) -> bool {
        if self.config.is_admin(user_id) {
            return true;
        }
        let prem = self.db.get_prem().await.unwrap_or_default();
        let exp = self.db.get_date_end(user_id).await.ok().flatten();
        let expired = is_subscription_expired(exp, Utc::now());
        if expired {
            if prem.contains(&user_id) {
                let _ = self.db.remove_prem(user_id).await;
            }
            return false;
        }
        prem.contains(&user_id)
    }

    async fn build_start_menu(&self, user_id: i64, display_name: &str) -> (String, Value) {
        let eligible = self.can_create_userbot(user_id).await;
        let mut rows: Vec<Value> = Vec::new();
        if eligible {
            let web_url = self.active_webapp_url().await;
            rows.push(json!([
                {"text": "🚀 Buat Userbot", "web_app": {"url": format!("{web_url}/webapp")}}
            ]));
        }
        rows.push(json!([{"text": "🌟 Beli Userbot", "callback_data": "start_payment"}]));
        rows.push(json!([
            {"text": "🤖 About", "callback_data": "about_start"},
            {"text": "👤 Profile", "callback_data": "saya_start"}
        ]));
        rows.push(json!([
            {"text": "🔔 Channel", "url": "https://t.me/katalogbottelegram"},
            {"text": "📮 Bantuan", "url": "https://t.me/iaamat"}
        ]));
        rows.push(json!([{"text": "❓ Tutorial", "callback_data": "tutorial"}]));

        let safe_name = escape_html(display_name);
        let html = format!(
            "👋🏻 Wellcome <a href=\"tg://openmessage?user_id={user_id}\">{safe_name}</a>!\n\n\
             Info lengkap bot ini\n\
             <a href=\"https://t.me/riiaastore/68\">klik disini</a>\n\
             Cek fitur bot\n\
             <a href=\"https://t.me/riiaastore/92\">klik disini</a>\n\
             tutorial pemasangan\n\
             <a href=\"https://t.me/riiaastore/93\">klik disini</a>\n\
             testi riaa store\n\
             <a href=\"https://t.me/+IXNLW0a6NGw1N2I1\">klik disini</a>\n\n\
             ORDER = SETUJU DAN PAHAM RESIKO\n\
             belum paham resiko?\n\
             <a href=\"https://t.me/cek_id_telegram/43\">BACA INI</a>"
        );
        (html, json!({ "inline_keyboard": rows }))
    }

    async fn build_mysales_payload(
        &self,
        user_id: i64,
        first_name: &str,
        is_private: bool,
    ) -> (String, Option<Value>) {
        let seller_opt = self.db.get_seller_by_telegram_id(user_id).await.ok().flatten();
        let Some(seller) = seller_opt else {
            let html = format!(
                "📊 <b>Penjualan Saya</b>\n\n\
                 Halo <b>{}</b>, Anda belum terdaftar sebagai seller.\n\
                 Akun seller akan otomatis terdaftar saat pertama kali menjalankan perintah <code>/join</code> atau <code>/joinpro</code> di grup seller.",
                escape_html(first_name)
            );
            return (html, None);
        };

        let detail = self
            .db
            .get_seller_detail(&seller.seller_id, None, None)
            .await
            .ok()
            .flatten();

        let (
            small_sold,
            smallpro_sold,
            today_rev,
            month_rev,
            month_tx,
            failed_cnt,
            unpaid_start,
            unpaid_end,
            unpaid_tx_count,
            unpaid_amount,
            pending_stl,
            settlements,
        ) = match detail {
            Some(d) => (
                d.small_sold,
                d.smallpro_sold,
                d.today_revenue,
                d.month_revenue,
                d.month_transactions,
                d.failed_count,
                d.unpaid_period_start,
                d.unpaid_period_end,
                d.unpaid_tx_count,
                d.unpaid_amount,
                d.pending_settlement,
                d.settlements,
            ),
            None => (0, 0, 0, 0, 0, 0, None, None, 0, 0, None, Vec::new()),
        };

        let period_line = if unpaid_tx_count > 0 {
            let rng = cilik_db::format_period_range(
                unpaid_start.as_deref().unwrap_or(""),
                unpaid_end.as_deref().unwrap_or(""),
            );
            format!(
                "• <b>Periode Belum Disetor:</b> <code>{}</code> (<code>{} trx</code>)\n",
                escape_html(&rng),
                unpaid_tx_count
            )
        } else if pending_stl.is_some() {
            "• <b>Periode Belum Disetor:</b> <code>Rp0 (sedang menunggu konfirmasi)</code>\n"
                .to_string()
        } else {
            "• <b>Periode Belum Disetor:</b> <code>Semua lunas ✅</code>\n".to_string()
        };

        let pending_block = if let Some(ref p) = pending_stl {
            let prng = cilik_db::format_period_range(&p.period_start, &p.period_end);
            format!(
                "\n⏳ <b>Menunggu Konfirmasi Owner</b>\n\
                 • <b>ID:</b> <code>{}</code> | <b>Periode:</b> <code>{}</code>\n\
                 • <b>Jumlah:</b> <code>{} trx</code> • <b><code>{}</code></b>\n",
                escape_html(&p.settlement_id),
                escape_html(&prng),
                p.tx_count,
                cilik_db::format_idr(p.amount),
            )
        } else {
            String::new()
        };

        let recent_paid: Vec<String> = settlements
            .iter()
            .filter(|s| s.status == "Approved")
            .take(3)
            .map(|s| {
                let rng = cilik_db::format_period_range(&s.period_start, &s.period_end);
                format!(
                    "• ✅ <code>{}</code> | <code>{}</code> (<code>{} trx</code> • <code>{}</code>)",
                    escape_html(&s.settlement_id),
                    escape_html(&rng),
                    s.tx_count,
                    cilik_db::format_idr(s.amount),
                )
            })
            .collect();
        let history_block = if recent_paid.is_empty() {
            String::new()
        } else {
            format!(
                "\n🧾 <b>Riwayat Setoran Lunas Terakhir</b>\n{}",
                recent_paid.join("\n")
            )
        };

        let html = format!(
            "📊 <b>Ringkasan Penjualan Seller</b>\n\n\
             • <b>Seller ID:</b> <code>{}</code>\n\
             • <b>Nama:</b> <b>{}</b>\n\
             • <b>Status:</b> <code>{}</code>\n\n\
             <b>📈 Statistik Transaksi</b>\n\
             • <b>Transaksi Berhasil:</b> <code>{}</code> (Gagal: <code>{failed_cnt}</code>)\n\
             • <b>Riaa Terjual:</b> <code>{small_sold}</code> | <b>Riaa Pro:</b> <code>{smallpro_sold}</code>\n\
             • <b>Transaksi Bulan Ini:</b> <code>{month_tx}</code>\n\n\
             <b>💰 Omzet &amp; Tagihan</b>\n\
             • <b>Omzet Hari Ini:</b> <code>{}</code>\n\
             • <b>Omzet Bulan Ini:</b> <code>{}</code>\n\
             • <b>Total Omzet Keseluruhan:</b> <code>{}</code>\n\
             • <b>Sudah Disetor (Lunas):</b> <code>{}</code>\n\
             • <b>Total yang Harus Dibayar:</b> <b><code>{}</code></b>\n\
             {period_line}{pending_block}{history_block}",
            escape_html(&seller.seller_id),
            escape_html(&seller.name),
            escape_html(&seller.status),
            seller.total_transactions,
            cilik_db::format_idr(today_rev),
            cilik_db::format_idr(month_rev),
            cilik_db::format_idr(seller.total_revenue),
            cilik_db::format_idr(seller.paid_amount),
            cilik_db::format_idr(unpaid_amount),
        );

        let base_url = self.active_webapp_url().await;
        let seller_app_url = format!("{base_url}/seller-webapp");
        let bot_uname = self.config.username_bot.trim().trim_start_matches('@');

        let detail_btn = if is_private && seller_app_url.starts_with("https://") {
            json!({"text": "📊 Detail Penjualan (Web App)", "web_app": {"url": seller_app_url}})
        } else if !is_private && !bot_uname.is_empty() {
            json!({"text": "📊 Buka Detail Penjualan di Bot", "url": format!("https://t.me/{bot_uname}?start=riasales")})
        } else {
            json!({"text": "📊 Detail Penjualan", "url": seller_app_url})
        };

        let mut rows: Vec<Vec<Value>> = Vec::new();
        if unpaid_amount > 0 && pending_stl.is_none() {
            rows.push(vec![json!({
                "text": format!("💳 Sudah Setor ({})", cilik_db::format_idr(unpaid_amount)),
                "callback_data": format!("seller_settle_req:{user_id}")
            })]);
        }
        rows.push(vec![detail_btn]);

        (html, Some(json!({ "inline_keyboard": rows })))
    }

    async fn send_mysales_summary(
        &self,
        chat_id: i64,
        user_id: i64,
        first_name: &str,
        is_private: bool,
    ) {
        let (html, markup) = self
            .build_mysales_payload(user_id, first_name, is_private)
            .await;
        let _ = self.send_html_with_markup(chat_id, &html, markup).await;
    }

    /// Notify Owner via Telegram PM with inline Approve / Reject buttons whenever a seller requests settlement.
    pub async fn notify_owner_settlement_request(&self, stl: &cilik_db::SellerSettlement) {
        if self.config.owner_id == 0 {
            return;
        }
        let period = cilik_db::format_period_range(&stl.period_start, &stl.period_end);
        let html = format!(
            "💳 <b>Pengajuan Setoran Seller</b>\n\n\
             • <b>ID Setoran:</b> <code>{}</code>\n\
             • <b>Seller:</b> <b>{}</b> (<code>{}</code>)\n\
             • <b>Telegram ID:</b> <code>{}</code>\n\
             • <b>Periode Penjualan:</b> <code>{}</code>\n\
             • <b>Jumlah Transaksi:</b> <code>{} trx</code>\n\
             • <b>Total Setoran:</b> <b><code>{}</code></b>\n\
             • <b>Waktu Ajuan:</b> <code>{}</code>\n\n\
             Silakan cek mutasi masuk lalu klik tombol konfirmasi di bawah:",
            escape_html(&stl.settlement_id),
            escape_html(&stl.seller_name),
            escape_html(&stl.seller_id),
            stl.seller_telegram_id,
            escape_html(&period),
            stl.tx_count,
            cilik_db::format_idr(stl.amount),
            escape_html(&stl.requested_at),
        );
        let markup = json!({
            "inline_keyboard": [[
                { "text": "✅ Konfirmasi Lunas", "callback_data": format!("stl_approve {}", stl.settlement_id) },
                { "text": "❌ Tolak", "callback_data": format!("stl_reject {}", stl.settlement_id) }
            ]]
        });
        let _ = self
            .send_html_with_markup(self.config.owner_id, &html, Some(markup))
            .await;
    }

    /// Notify Seller via Telegram PM when Owner approves or rejects their settlement.
    pub async fn notify_seller_settlement_result(
        &self,
        stl: &cilik_db::SellerSettlement,
        approved: bool,
    ) {
        if stl.seller_telegram_id == 0 {
            return;
        }
        let period = cilik_db::format_period_range(&stl.period_start, &stl.period_end);
        let html = if approved {
            format!(
                "✅ <b>Setoran Dikonfirmasi LUNAS!</b>\n\n\
                 • <b>ID Setoran:</b> <code>{}</code>\n\
                 • <b>Periode:</b> <code>{}</code>\n\
                 • <b>Jumlah Transaksi:</b> <code>{} trx</code>\n\
                 • <b>Total Disetor:</b> <b><code>{}</code></b>\n\
                 • <b>Dikonfirmasi:</b> <code>{}</code>\n\n\
                 Tagihan untuk periode tersebut sudah <b>LUNAS</b>. Terima kasih!",
                escape_html(&stl.settlement_id),
                escape_html(&period),
                stl.tx_count,
                cilik_db::format_idr(stl.amount),
                escape_html(&stl.confirmed_at),
            )
        } else {
            format!(
                "❌ <b>Pengajuan Setoran Ditolak</b>\n\n\
                 • <b>ID Setoran:</b> <code>{}</code>\n\
                 • <b>Periode:</b> <code>{}</code>\n\
                 • <b>Total:</b> <code>{}</code>\n\n\
                 Tagihan dikembalikan ke status belum disetor. Silakan hubungi Owner jika ada kendala.",
                escape_html(&stl.settlement_id),
                escape_html(&period),
                cilik_db::format_idr(stl.amount),
            )
        };
        let _ = self.send_html(stl.seller_telegram_id, &html).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_and_record_seller_grant(
        &self,
        chat_id: i64,
        user_id: i64,
        first_name: &str,
        seller_opt: Option<&cilik_db::SellerRecord>,
        cmd: &str,
        target_uid: i64,
        target_uname: &str,
        target_name_str: &str,
        months: i64,
        source_key: &str,
    ) -> Result<(String, Value), String> {
        // Capture pre-activation snapshot for clean rollback if cancelled later
        let prev_date_end_ts = self
            .db
            .get_date_end(target_uid)
            .await
            .ok()
            .flatten()
            .map(|dt| dt.timestamp());
        let had_prem_before = self
            .db
            .get_prem()
            .await
            .map(|v| v.contains(&target_uid))
            .unwrap_or(false);

        match self
            .handle_seller_activate(chat_id, user_id, target_uid, cmd, months)
            .await
        {
            Ok(reply) => {
                let mut created_tx_id: Option<String> = None;
                if let Some(s) = seller_opt {
                    let _ = self
                        .db
                        .record_seller_activity(
                            s,
                            cmd,
                            target_uid,
                            target_uname,
                            target_name_str,
                            cmd,
                            months,
                            "Success",
                            "",
                        )
                        .await;
                    if let Ok(Some(tx)) = self
                        .db
                        .record_seller_transaction(
                            source_key,
                            s,
                            cmd,
                            target_uid,
                            target_uname,
                            target_name_str,
                            cmd,
                            months,
                            prev_date_end_ts,
                            had_prem_before,
                        )
                        .await
                    {
                        created_tx_id = Some(tx.transaction_id);
                    }
                }
                let user_line = if !target_name_str.is_empty() {
                    format!("\nUser: <b>{}</b>", escape_html(target_name_str))
                } else {
                    String::new()
                };
                let bot_uname = self.config.username_bot.trim().trim_start_matches('@');
                let bot_tag = if bot_uname.is_empty() {
                    "riaa_userbot"
                } else {
                    bot_uname
                };
                let tx_line = created_tx_id
                    .as_deref()
                    .map(|id| format!("\nID Transaksi: <code>{}</code>", escape_html(id)))
                    .unwrap_or_default();
                let full_reply = format!("{reply}{user_line}{tx_line}\n\nBuat di @{bot_tag}");
                let mut row = vec![json!({
                    "text": "👤 User",
                    "url": format!("tg://openmessage?user_id={target_uid}")
                })];
                if let Some(ref tid) = created_tx_id {
                    row.push(json!({
                        "text": "✏️ Koreksi / Batal",
                        "callback_data": format!("tx_menu:{tid}")
                    }));
                }
                let markup = json!({ "inline_keyboard": [row] });
                if self.config.logs_database_ubot != 0 {
                    let safe_seller = escape_html(first_name);
                    let log_msg = format!(
                        "<b>{}</b>\nSeller: <code>{user_id}</code> ({safe_seller})\nTarget: <code>{target_uid}</code>{user_line}\nDurasi: <code>{months} bulan</code>{tx_line}",
                        cmd.to_uppercase()
                    );
                    let _ = self.send_html(self.config.logs_database_ubot, &log_msg).await;
                }
                Ok((full_reply, markup))
            }
            Err(e) => {
                if let Some(s) = seller_opt {
                    let _ = self
                        .db
                        .record_seller_activity(
                            s,
                            cmd,
                            target_uid,
                            target_uname,
                            target_name_str,
                            cmd,
                            months,
                            "Failed",
                            &e.to_string(),
                        )
                        .await;
                }
                Err(format!("❌ {e}"))
            }
        }
    }

    async fn build_transaction_receipt_view(
        &self,
        tx: &cilik_db::SellerTransaction,
    ) -> (String, Value) {
        self.build_transaction_receipt_view_with_note(tx, None).await
    }

    async fn build_transaction_receipt_view_with_note(
        &self,
        tx: &cilik_db::SellerTransaction,
        note_html: Option<&str>,
    ) -> (String, Value) {
        let exp_str = self
            .db
            .get_date_end(tx.target_user_id)
            .await
            .ok()
            .flatten()
            .map(|d| d.with_timezone(&Jakarta).format("%d-%B-%Y").to_string())
            .unwrap_or_else(|| "-".to_string());
        let bot_uname = self.config.username_bot.trim().trim_start_matches('@');
        let bot_tag = if bot_uname.is_empty() {
            "riaa_userbot"
        } else {
            bot_uname
        };
        let note_block = note_html
            .map(|n| format!("\n{n}"))
            .unwrap_or_default();
        let html = format!(
            "✅ Done!\n\n\
             User ID: <code>{}</code>\n\
             Plan: <b>{}</b> | <code>{} bulan</code>\n\
             Expired: <code>{exp_str}</code>\n\
             ID Transaksi: <code>{}</code>{note_block}\n\n\
             Buat di @{bot_tag}",
            tx.target_user_id,
            escape_html(&tx.plan),
            tx.months,
            escape_html(&tx.transaction_id),
        );
        let markup = json!({
            "inline_keyboard": [[
                { "text": "👤 User", "url": format!("tg://openmessage?user_id={}", tx.target_user_id) },
                { "text": "✏️ Koreksi / Batal", "callback_data": format!("tx_menu:{}", tx.transaction_id) }
            ]]
        });
        (html, markup)
    }

    /// Update the original seller-group message (that showed `⏳ Menunggu Persetujuan...`)
    /// once Owner approves or rejects from either Telegram PM or Admin Portal.
    pub async fn update_origin_adjustment_message(
        &self,
        adj: &cilik_db::SellerAdjustment,
        approved: bool,
    ) {
        if adj.origin_chat_id == 0 || adj.origin_message_id == 0 {
            return;
        }
        let target = EditTarget::Chat {
            chat_id: adj.origin_chat_id,
            message_id: adj.origin_message_id,
        };
        if approved {
            if adj.kind == "change_months" {
                if let Ok(Some(tx)) = self.db.get_transaction_by_id(&adj.transaction_id).await {
                    let note = format!(
                        "✅ <i>Durasi disetujui Owner: {} bln → {} bln ({})</i>",
                        adj.old_months,
                        adj.new_months,
                        cilik_db::format_idr(adj.new_price)
                    );
                    let (html, markup) = self
                        .build_transaction_receipt_view_with_note(&tx, Some(&note))
                        .await;
                    self.edit_target_html(&target, &html, Some(markup)).await;
                }
            } else {
                let html = format!(
                    "↩️ <b>TRANSAKSI DIBATALKAN (DISETUJUI OWNER)</b>\n\n\
                     • <b>ID Transaksi:</b> <code>{}</code>\n\
                     • <b>Target:</b> <code>{}</code>\n\
                     • <b>Plan:</b> <b>{}</b> | <code>{} bulan</code> (<code>{}</code> → <code>Rp0</code>)\n\
                     • <b>Dikonfirmasi:</b> <code>{}</code>\n\n\
                     <i>Akses &amp; masa aktif user tujuan telah dicabut kembali.</i>",
                    escape_html(&adj.transaction_id),
                    adj.target_user_id,
                    escape_html(&adj.plan.to_uppercase()),
                    adj.old_months,
                    cilik_db::format_idr(adj.old_price),
                    escape_html(&adj.resolved_at),
                );
                self.edit_target_html(&target, &html, None).await;
            }
        } else if let Ok(Some(tx)) = self.db.get_transaction_by_id(&adj.transaction_id).await {
            let note = "❌ <i>Pengajuan koreksi/pembatalan ditolak oleh Owner.</i>";
            let (html, markup) = self
                .build_transaction_receipt_view_with_note(&tx, Some(note))
                .await;
            self.edit_target_html(&target, &html, Some(markup)).await;
        }
    }

    /// Notify Owner via Telegram PM when a seller requests transaction cancellation or duration change.
    pub async fn notify_owner_adjustment_request(
        &self,
        adj: &cilik_db::SellerAdjustment,
        buyer_logged_in: bool,
    ) {
        if self.config.owner_id == 0 {
            return;
        }
        let target_disp = if !adj.target_username.is_empty() {
            format!("@{} (<code>{}</code>)", escape_html(&adj.target_username), adj.target_user_id)
        } else {
            format!("<code>{}</code>", adj.target_user_id)
        };
        let (title, change_line, approve_btn) = if adj.kind == "change_months" {
            (
                "✏️ <b>Pengajuan Koreksi Durasi</b>",
                format!(
                    "<code>{} bulan ({})</code> → <b><code>{} bulan ({})</code></b>",
                    adj.old_months,
                    cilik_db::format_idr(adj.old_price),
                    adj.new_months,
                    cilik_db::format_idr(adj.new_price),
                ),
                format!("✅ Ubah ke {} Bln", adj.new_months),
            )
        } else {
            (
                "↩️ <b>Pengajuan Pembatalan Transaksi</b>",
                format!(
                    "<b>Batalkan &amp; Cabut Akses</b> (<code>{} bln • {}</code> → <code>Rp0</code>)",
                    adj.old_months,
                    cilik_db::format_idr(adj.old_price),
                ),
                "✅ Setujui Batal & Cabut".to_string(),
            )
        };
        let html = format!(
            "{title}\n\n\
             • <b>ID Pengajuan:</b> <code>{}</code>\n\
             • <b>Transaksi:</b> <code>{}</code>\n\
             • <b>Seller:</b> <b>{}</b> (<code>{}</code>)\n\
             • <b>Buyer:</b> {target_disp} ({})\n\
             • <b>Plan:</b> <b>{}</b>\n\
             • <b>Perubahan:</b> {change_line}\n\
             • <b>Alasan:</b> <code>{}</code>\n\
             • <b>Waktu:</b> <code>{}</code>",
            escape_html(&adj.adjustment_id),
            escape_html(&adj.transaction_id),
            escape_html(&adj.seller_name),
            escape_html(&adj.seller_id),
            if buyer_logged_in { "Sudah Login ✅" } else { "Belum Login" },
            escape_html(&adj.plan.to_uppercase()),
            escape_html(&adj.reason),
            escape_html(&adj.requested_at),
        );
        let markup = json!({
            "inline_keyboard": [[
                { "text": approve_btn, "callback_data": format!("adj_approve {}", adj.adjustment_id) },
                { "text": "❌ Tolak", "callback_data": format!("adj_reject {}", adj.adjustment_id) }
            ]]
        });
        let _ = self
            .send_html_with_markup(self.config.owner_id, &html, Some(markup))
            .await;
    }

    /// Notify Seller via Telegram PM when Owner approves or rejects their cancel/duration correction.
    pub async fn notify_seller_adjustment_result(
        &self,
        adj: &cilik_db::SellerAdjustment,
        approved: bool,
    ) {
        if adj.seller_telegram_id == 0 {
            return;
        }
        let html = if approved {
            let change = if adj.kind == "change_months" {
                format!(
                    "Durasi diubah ke <b>{} bulan</b> (<code>{}</code>). Masa aktif buyer otomatis disesuaikan tanpa login ulang.",
                    adj.new_months,
                    cilik_db::format_idr(adj.new_price)
                )
            } else {
                "Transaksi dibatalkan (<b>Rp0</b>) dan akses user tujuan telah dicabut kembali.".to_string()
            };
            format!(
                "✅ <b>Koreksi Transaksi Disetujui Owner!</b>\n\n\
                 • <b>ID Pengajuan:</b> <code>{}</code>\n\
                 • <b>Transaksi:</b> <code>{}</code>\n\
                 • <b>Hasil:</b> {change}",
                escape_html(&adj.adjustment_id),
                escape_html(&adj.transaction_id),
            )
        } else {
            format!(
                "❌ <b>Pengajuan Koreksi Ditolak Owner</b>\n\n\
                 • <b>ID Pengajuan:</b> <code>{}</code>\n\
                 • <b>Transaksi:</b> <code>{}</code>\n\n\
                 Transaksi dan masa aktif buyer tetap tidak berubah.",
                escape_html(&adj.adjustment_id),
                escape_html(&adj.transaction_id),
            )
        };
        let _ = self.send_html(adj.seller_telegram_id, &html).await;
    }

    /// Notify Owner via PM with 1-click Approve / Reject buttons when a seller requests `/pindah`.
    pub async fn notify_owner_transfer_request(&self, trf: &cilik_db::AccountTransferRequest) {
        if self.config.owner_id == 0 {
            return;
        }
        let rem_str = cilik_db::format_remaining_duration(trf.remaining_secs);
        let new_disp = if !trf.new_username.is_empty() {
            format!("@{} (<code>{}</code>)", escape_html(&trf.new_username), trf.new_user_id)
        } else {
            format!("<code>{}</code>", trf.new_user_id)
        };
        let seller_tag = if trf.seller_id.is_empty() {
            format!("<code>{}</code>", trf.requester_id)
        } else {
            format!("<code>{}</code>", escape_html(&trf.seller_id))
        };
        let html = format!(
            "🔄 <b>Pengajuan Pindah Akun (Ganti Akun / Keban)</b>\n\n\
             • <b>ID:</b> <code>{}</code>\n\
             • <b>Pengaju:</b> <b>{}</b> ({seller_tag})\n\
             • <b>Akun Lama:</b> <code>{}</code>\n\
             • <b>Status Akun Lama:</b> <b>{}</b>\n\
             • <b>Akun Baru:</b> {new_disp}\n\
             • <b>Plan:</b> <b>{}</b>\n\
             • <b>Sisa Masa Aktif:</b> <b><code>{rem_str}</code></b> <i>(tanpa bonus)</i>\n\
             • <b>Tagihan Seller:</b> <code>Rp0 (Kompensasi)</code>\n\
             • <b>Waktu Ajuan:</b> <code>{}</code>",
            escape_html(&trf.transfer_id),
            escape_html(&trf.requester_name),
            trf.old_user_id,
            escape_html(&trf.old_status_note),
            escape_html(&trf.plan.to_uppercase()),
            escape_html(&trf.requested_at),
        );
        let markup = json!({
            "inline_keyboard": [[
                { "text": "✅ Setujui Pindah Akun", "callback_data": format!("trf_approve {}", trf.transfer_id) },
                { "text": "❌ Tolak", "callback_data": format!("trf_reject {}", trf.transfer_id) }
            ]]
        });
        let _ = self
            .send_html_with_markup(self.config.owner_id, &html, Some(markup))
            .await;
    }

    /// Live-edit the seller group's `⏳ Menunggu Persetujuan Pindah Akun` message once Owner decides.
    pub async fn update_origin_transfer_message(
        &self,
        trf: &cilik_db::AccountTransferRequest,
        approved: bool,
        new_expiry: Option<chrono::DateTime<Utc>>,
    ) {
        if trf.origin_chat_id == 0 || trf.origin_message_id == 0 {
            return;
        }
        let target = EditTarget::Chat {
            chat_id: trf.origin_chat_id,
            message_id: trf.origin_message_id,
        };
        let html = if approved {
            let rem_str = cilik_db::format_remaining_duration(trf.remaining_secs);
            let exp_line = new_expiry
                .map(|dt| {
                    format!(
                        "\n• <b>Expired Baru:</b> <code>{}</code>",
                        dt.with_timezone(&Jakarta).format("%d-%B-%Y %H:%M WIB")
                    )
                })
                .unwrap_or_default();
            format!(
                "✅ <b>PINDAH AKUN DISETUJUI OWNER!</b>\n\n\
                 • <b>ID:</b> <code>{}</code>\n\
                 • <b>Akun Lama:</b> <code>{}</code> <i>(dicabut)</i>\n\
                 • <b>Akun Baru:</b> <code>{}</code>\n\
                 • <b>Plan:</b> <b>{}</b> | <b>Sisa:</b> <code>{rem_str}</code>{exp_line}\n\
                 • <b>Tagihan Seller:</b> <code>Rp0 (Kompensasi)</code>\n\n\
                 <i>Akses /buatbot untuk akun baru sudah aktif &amp; settingan lama telah disalin.</i>",
                escape_html(&trf.transfer_id),
                trf.old_user_id,
                trf.new_user_id,
                escape_html(&trf.plan.to_uppercase()),
            )
        } else {
            format!(
                "❌ <b>PENGAJUAN PINDAH AKUN DITOLAK OWNER</b>\n\n\
                 • <b>ID:</b> <code>{}</code>\n\
                 • <b>Akun Lama:</b> <code>{}</code> → <code>{}</code>\n\n\
                 <i>Silakan hubungi Owner untuk informasi lebih lanjut.</i>",
                escape_html(&trf.transfer_id),
                trf.old_user_id,
                trf.new_user_id,
            )
        };
        self.edit_target_html(&target, &html, None).await;
    }

    /// Notify Seller via PM when Owner approves or rejects their `/pindah` request.
    pub async fn notify_requester_transfer_result(
        &self,
        trf: &cilik_db::AccountTransferRequest,
        approved: bool,
        new_expiry: Option<chrono::DateTime<Utc>>,
    ) {
        if trf.requester_id == 0 || trf.requester_id == self.config.owner_id {
            return;
        }
        let html = if approved {
            let rem_str = cilik_db::format_remaining_duration(trf.remaining_secs);
            let exp_str = new_expiry
                .map(|dt| dt.with_timezone(&Jakarta).format("%d-%m-%Y %H:%M WIB").to_string())
                .unwrap_or_else(|| "-".to_string());
            format!(
                "✅ <b>Pengajuan Pindah Akun Disetujui!</b>\n\n\
                 • <b>ID:</b> <code>{}</code>\n\
                 • <b>Akun Lama:</b> <code>{}</code> → <b>Akun Baru:</b> <code>{}</code>\n\
                 • <b>Plan:</b> <b>{}</b> | <b>Sisa:</b> <code>{rem_str}</code>\n\
                 • <b>Expired Baru:</b> <code>{exp_str}</code>\n\
                 • <b>Tagihan:</b> <code>Rp0</code>",
                escape_html(&trf.transfer_id),
                trf.old_user_id,
                trf.new_user_id,
                escape_html(&trf.plan.to_uppercase()),
            )
        } else {
            format!(
                "❌ <b>Pengajuan Pindah Akun Ditolak Owner</b>\n\n\
                 • <b>ID:</b> <code>{}</code>\n\
                 • <b>Akun Lama:</b> <code>{}</code> → <code>{}</code>",
                escape_html(&trf.transfer_id),
                trf.old_user_id,
                trf.new_user_id,
            )
        };
        let _ = self.send_html(trf.requester_id, &html).await;
    }

    async fn send_html_reply_returning_id(
        &self,
        chat_id: i64,
        reply_to_message_id: Option<i64>,
        html: &str,
    ) -> anyhow::Result<i64> {
        let mut payload = json!({
            "chat_id": chat_id,
            "text": html,
            "parse_mode": "HTML",
            "disable_web_page_preview": true
        });
        if let Some(mid) = reply_to_message_id {
            payload["reply_to_message_id"] = json!(mid);
        }
        let resp = self
            .http
            .post(self.api_url("sendMessage"))
            .json(&payload)
            .send()
            .await?;
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        Ok(val
            .pointer("/result/message_id")
            .and_then(|v| v.as_i64())
            .unwrap_or(0))
    }

    async fn build_owner_panel(&self, is_private: bool) -> (String, Value) {
        let stats = collect_owner_host_stats();
        let online_clients = self.clients.active_count();
        let all_ubots = self.db.get_userbots().await.unwrap_or_default();
        let total_ubots = all_ubots.len();
        let mut plan_small = 0usize;
        let mut plan_pro = 0usize;
        for u in &all_ubots {
            let p = self
                .db
                .get_plan(u.user_id)
                .await
                .unwrap_or_else(|_| "small".to_string());
            if p.to_ascii_lowercase().contains("pro") {
                plan_pro += 1;
            } else {
                plan_small += 1;
            }
        }
        let prem_count = self.db.get_prem().await.map(|v| v.len()).unwrap_or(0);
        let revoked_count = self.db.get_revoked().await.map(|v| v.len()).unwrap_or(0);
        let mongo_ok = self.db.ping_mongo().await;
        let redis_ok = self.db.ping_redis().await;
        let vc_health = self.clients.vc_client().health().await.ok();
        let (vc_status, vc_calls, vc_engines) = match vc_health {
            Some(h) if h.ok => ("Online ✅", h.active_calls, h.active_engines),
            _ => ("Offline ❌", 0, 0),
        };
        let bot_uptime = format_human_uptime(self.clients.uptime_secs());
        let host_uptime = if stats.host_uptime_secs > 0 {
            format_human_uptime(stats.host_uptime_secs)
        } else {
            "-".to_string()
        };
        let base_url = self.active_webapp_url().await;
        let admin_url = format!("{base_url}/");
        let safe_base = escape_html(&base_url);
        let safe_os = escape_html(&stats.os_name);

        let swap_line = if stats.swap_total_gb > 0.01 {
            format!(
                "• <b>Swap:</b> <code>{:.2} / {:.2} GB</code>\n",
                stats.swap_used_gb, stats.swap_total_gb
            )
        } else {
            "• <b>Swap:</b> <code>Tidak aktif</code>\n".to_string()
        };

        let html = format!(
            "👑 <b>Owner Control Panel</b>\n\n\
             <b>👥 Client &amp; Pengguna</b>\n\
             • <b>Client Online:</b> <code>{online_clients} / {total_ubots}</code>\n\
             • <b>Paket Small / Pro:</b> <code>{plan_small}</code> / <code>{plan_pro}</code>\n\
             • <b>Akses Prem:</b> <code>{prem_count}</code> | <b>Revoked:</b> <code>{revoked_count}</code>\n\
             • <b>Voice Chat Aktif:</b> <code>{vc_calls}</code> call (<code>{vc_engines}</code> engine)\n\n\
             <b>🖥️ Resource Server</b>\n\
             • <b>OS:</b> <code>{safe_os}</code> (<code>{} vCPU</code>)\n\
             • <b>CPU Load:</b> <code>{:.1}%</code> (<code>{}</code>)\n\
             • <b>RAM VPS:</b> <code>{:.2} / {:.2} GB</code> (<code>{:.1}%</code>)\n\
             • <b>RAM Proses Bot:</b> <code>{:.1} MB</code>\n\
             {swap_line}\
             • <b>Disk (/):</b> <code>{:.2} / {:.2} GB</code> (<code>{:.1}%</code> | Sisa: <code>{:.2} GB</code>)\n\n\
             <b>🔌 Layanan &amp; Uptime</b>\n\
             • <b>MongoDB:</b> <code>{}</code> | <b>Redis:</b> <code>{}</code>\n\
             • <b>VC Sidecar:</b> <code>{vc_status}</code>\n\
             • <b>Uptime Bot:</b> <code>{bot_uptime}</code>\n\
             • <b>Uptime VPS:</b> <code>{host_uptime}</code>\n\n\
             <b>🌐 Admin Portal</b>\n\
             • <code>{safe_base}/</code>",
            stats.cpu_cores,
            stats.cpu_pct,
            escape_html(&stats.load_avg),
            stats.ram_used_gb,
            stats.ram_total_gb,
            stats.ram_pct,
            stats.proc_rss_mb,
            stats.disk_used_gb,
            stats.disk_total_gb,
            stats.disk_pct,
            stats.disk_avail_gb,
            if mongo_ok { "Online ✅" } else { "Offline ❌" },
            if redis_ok { "Online ✅" } else { "Offline ❌" },
        );

        let admin_btn = if is_private && admin_url.starts_with("https://") {
            json!({"text": "🛠️ Admin Portal", "web_app": {"url": admin_url}})
        } else {
            json!({"text": "🛠️ Admin Portal", "url": admin_url})
        };

        let mut rows: Vec<Vec<Value>> = vec![vec![
            json!({"text": "🔄 Refresh", "callback_data": "owner_panel_refresh"}),
        ]];
        if base_url.starts_with("http://") || base_url.starts_with("https://") {
            rows.push(vec![
                json!({"text": "❌ Close", "callback_data": "owner_panel_close"}),
                admin_btn,
            ]);
        } else {
            rows.push(vec![
                json!({"text": "❌ Close", "callback_data": "owner_panel_close"}),
            ]);
        }

        (html, json!({ "inline_keyboard": rows }))
    }

    async fn get_user_prefixes_live(&self, user_id: i64) -> Vec<String> {
        if self.clients.is_online(user_id) {
            self.clients.get_prefixes(user_id)
        } else {
            self.db
                .get_prefixes(user_id)
                .await
                .unwrap_or_else(|_| self.clients.get_prefixes(user_id))
        }
    }

    async fn active_webapp_url(&self) -> String {
        self.db
            .get_var("SYSTEM", "WEB_APP_URL")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| self.config.web_app_url.clone())
            .trim_end_matches('/')
            .to_string()
    }

    pub async fn send_html_with_markup(
        &self,
        chat_id: i64,
        html: &str,
        reply_markup: Option<Value>,
    ) -> anyhow::Result<()> {
        self.send_html_reply_with_markup(chat_id, None, html, reply_markup)
            .await
    }

    pub async fn send_html_reply_with_markup(
        &self,
        chat_id: i64,
        reply_to_message_id: Option<i64>,
        html: &str,
        reply_markup: Option<Value>,
    ) -> anyhow::Result<()> {
        let mut payload = json!({
            "chat_id": chat_id,
            "text": html,
            "parse_mode": "HTML",
            "disable_web_page_preview": true
        });
        if let Some(mid) = reply_to_message_id {
            payload["reply_to_message_id"] = json!(mid);
        }
        if let Some(rm) = reply_markup {
            payload["reply_markup"] = rm;
        }
        let _ = self
            .http
            .post(self.api_url("sendMessage"))
            .json(&payload)
            .send()
            .await?;
        Ok(())
    }
}

#[derive(Debug, Default)]
struct OwnerHostStats {
    os_name: String,
    cpu_cores: usize,
    cpu_pct: f64,
    load_avg: String,
    ram_total_gb: f64,
    ram_used_gb: f64,
    ram_pct: f64,
    swap_total_gb: f64,
    swap_used_gb: f64,
    proc_rss_mb: f64,
    disk_total_gb: f64,
    disk_used_gb: f64,
    disk_avail_gb: f64,
    disk_pct: f64,
    host_uptime_secs: u64,
}

fn collect_owner_host_stats() -> OwnerHostStats {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let mut s = OwnerHostStats {
        os_name: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        cpu_cores,
        load_avg: "-".to_string(),
        ..Default::default()
    };

    if let Ok(os_rel) = std::fs::read_to_string("/etc/os-release") {
        for line in os_rel.lines() {
            if let Some(pretty) = line.strip_prefix("PRETTY_NAME=") {
                s.os_name = pretty.trim_matches('"').to_string();
                break;
            }
        }
    }

    if let Ok(loadavg) = std::fs::read_to_string("/proc/loadavg") {
        let cols: Vec<&str> = loadavg.split_whitespace().collect();
        if cols.len() >= 3 {
            s.load_avg = format!("{} / {} / {}", cols[0], cols[1], cols[2]);
            let load1 = cols[0].parse::<f64>().unwrap_or(0.0);
            s.cpu_pct = ((load1 / (cpu_cores as f64).max(1.0)) * 100.0).clamp(0.0, 100.0);
        }
    }

    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        let mut mem_total_kb = 0.0f64;
        let mut mem_avail_kb = 0.0f64;
        let mut swap_total_kb = 0.0f64;
        let mut swap_free_kb = 0.0f64;
        for line in meminfo.lines() {
            let mut parts = line.split_whitespace();
            let key = parts.next().unwrap_or("");
            let val = parts.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            match key {
                "MemTotal:" => mem_total_kb = val,
                "MemAvailable:" => mem_avail_kb = val,
                "SwapTotal:" => swap_total_kb = val,
                "SwapFree:" => swap_free_kb = val,
                _ => {}
            }
        }
        if mem_total_kb > 0.0 {
            let used_kb = (mem_total_kb - mem_avail_kb).max(0.0);
            s.ram_total_gb = mem_total_kb / (1024.0 * 1024.0);
            s.ram_used_gb = used_kb / (1024.0 * 1024.0);
            s.ram_pct = (used_kb / mem_total_kb) * 100.0;
        }
        if swap_total_kb > 0.0 {
            let sw_used = (swap_total_kb - swap_free_kb).max(0.0);
            s.swap_total_gb = swap_total_kb / (1024.0 * 1024.0);
            s.swap_used_gb = sw_used / (1024.0 * 1024.0);
        }
    }

    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                    s.proc_rss_mb = kb / 1024.0;
                }
                break;
            }
        }
    }

    if let Ok(up) = std::fs::read_to_string("/proc/uptime") {
        if let Some(secs) = up.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
            s.host_uptime_secs = secs.max(0.0) as u64;
        }
    }

    #[cfg(target_os = "linux")]
    if let Ok(out) = std::process::Command::new("df").args(["-k", "/"]).output() {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = stdout.lines().nth(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 5 {
                    let tot_kb = cols[1].parse::<f64>().unwrap_or(0.0);
                    let used_kb = cols[2].parse::<f64>().unwrap_or(0.0);
                    let avail_kb = cols[3].parse::<f64>().unwrap_or(0.0);
                    let pct = cols[4].trim_end_matches('%').parse::<f64>().unwrap_or(0.0);
                    s.disk_total_gb = tot_kb / (1024.0 * 1024.0);
                    s.disk_used_gb = used_kb / (1024.0 * 1024.0);
                    s.disk_avail_gb = avail_kb / (1024.0 * 1024.0);
                    s.disk_pct = pct;
                }
            }
        }
    }

    s
}

pub fn evaluate_suit_winner(m1: &str, m2: &str) -> &'static str {
    if m1 == m2 {
        return "Seri! 🤝";
    }
    match (m1, m2) {
        ("batu", "gunting") | ("gunting", "kertas") | ("kertas", "batu") => "Pemain 1 Menang! 🎉",
        _ => "Pemain 2 Menang! 🎉",
    }
}

fn random_uno_card() -> String {
    const COLORS: &[&str] = &["🔴 Merah", "🔵 Biru", "🟢 Hijau", "🟡 Kuning"];
    const VALUES: &[&str] = &["1", "2", "3", "4", "5", "6", "7", "8", "9", "+2", "Skip", "Reverse"];
    let mut rng = rand::rng();
    let c = COLORS[rng.random_range(0..COLORS.len())];
    let v = VALUES[rng.random_range(0..VALUES.len())];
    format!("{c} {v}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_suit_rules_correctly() {
        assert_eq!(evaluate_suit_winner("batu", "gunting"), "Pemain 1 Menang! 🎉");
        assert_eq!(evaluate_suit_winner("kertas", "gunting"), "Pemain 2 Menang! 🎉");
        assert_eq!(evaluate_suit_winner("batu", "batu"), "Seri! 🤝");
    }
}

use crate::help_menu::{build_v1_help_page, format_human_uptime};
use crate::notes_ui::MARKDOWN_GUIDE_HTML;
use crate::polling::EditTarget;
use crate::BotManager;
use chrono_tz::Asia::Jakarta;
use cilik_plugins::plugins::escape_html;
use cilik_plugins::plugins::media_dl::{
    download_url_to_temp_with_ua, download_via_yt_dlp, resolve_youtube_streams, search_image_items,
    search_youtube, transcode_file_to_mp3,
};
use cilik_plugins::plugins::utilities::{eval_math_expr, map_unicode_font, to_smallcaps};
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use std::time::Instant;
use tracing::warn;

const ABOUT_BOT_THUMB: &str = "https://i.imgur.com/zRglRz3.png";
const ROCKET_THUMB: &str = "https://i.imgur.com/PDaYHd8.png";
const YT_THUMB: &str = "https://i.imgur.com/7b1Z3yR.png";
const PIC_THUMB: &str = "https://i.imgur.com/v1XSJ1D.png";
const MAX_BOT_API_MEDIA_BYTES: usize = 48 * 1024 * 1024; // 48 MiB (Telegram Bot API 50MB cap)

impl BotManager {
    /// Handle all Telegram Bot API `inline_query` requests triggered by userbots (`via @username_bot`).
    pub async fn handle_inline_query(&self, iq: &Value) {
        let iq_id = iq.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let query = iq.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
        let from_id = iq.pointer("/from/id").and_then(|v| v.as_i64()).unwrap_or(0);
        let from_name = iq
            .pointer("/from/first_name")
            .and_then(|v| v.as_str())
            .unwrap_or("User");
        if iq_id.is_empty() {
            return;
        }

        let results = if query.is_empty() {
            let prefixes = self.clients.get_prefixes(from_id);
            let (help_html, help_markup) =
                build_v1_help_page(0, &prefixes, &format!("close {from_id}"));
            let about_html = "🤖 <b>Tentang Riaa Userbot</b>.\n\n\
                Dengan Riaa Userbot, Anda dapat melakukan hal-hal berikut:\n\n\
                • Mengirim pesan ke semua grup / pengguna secara bersamaan atau bisa disebut Gcast\n\
                • Mengelola grup / channel\n\
                • Mengunduh media, seperti foto dan video dari sosmed seperti TikTok, Instagram, dll.\n\
                • Mengonversi format media, seperti video jadi mp3 atau sebaliknya\n\
                • Menyimpan media yang ke restricted / dibatasi\n\
                • Balasan pesan otomatis\n\
                • Melakukan Fake OS / naik ke obrolan suara menggunakan bot\n\
                • Menggunakan Fitur AI / ChatGPT untuk mengerjakan tugas\n\
                • Membuat Sticker\n\n\
                <i>...Dan masih banyak lagi!</i>";
            let about_markup = json!({
                "inline_keyboard": [[
                    {"text": "🏠 Home", "url": "https://t.me/riaa_userbot"},
                    {"text": "💌 Support", "url": "https://t.me/Cuapcuapin"}
                ]]
            });
            let mut about_art = article_result(
                "about_0",
                "About Riaa Ubot",
                "Dengan bot ini anda dapat melakukan pembuatan Userbot dengan mudah",
                about_html,
                Some(about_markup),
            );
            about_art["thumbnail_url"] = json!(ABOUT_BOT_THUMB);

            let mut help_art = article_result(
                "help_0",
                "Daftar Perintah",
                "Daftar menu Riaa Userbot",
                &help_html,
                Some(help_markup),
            );
            help_art["thumbnail_url"] = json!(ROCKET_THUMB);

            vec![about_art, help_art]
        } else if query.eq_ignore_ascii_case("help")
            || query.eq_ignore_ascii_case("menu")
            || query.starts_with("user_help_command")
        {
            let parts: Vec<&str> = query.split_whitespace().collect();
            let target_uid = parts
                .get(2)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(from_id);
            let orig_msg_id = parts.get(1).and_then(|s| s.parse::<i32>().ok());
            let chat_id = parts.get(4).and_then(|s| s.parse::<i64>().ok());
            if let (Some(mid), Some(cid)) = (orig_msg_id, chat_id) {
                let bare_cid = cilik_plugins::manager::bare_id_from_chat_id(cid);
                self.last_inline_orig_msg
                    .insert((target_uid, bare_cid), (mid, Instant::now()));
            }
            let close_cb = match (orig_msg_id, chat_id) {
                (Some(mid), Some(cid)) => format!("close {target_uid} {mid} {cid}"),
                _ => format!("close {target_uid}"),
            };
            let prefixes = self.clients.get_prefixes(target_uid);
            let (html, markup) = build_v1_help_page(0, &prefixes, &close_cb);
            let mut art = article_result(
                "help_0",
                "Help Menu!",
                "Daftar menu Riaa Userbot",
                &html,
                Some(markup),
            );
            art["thumbnail_url"] = json!(ROCKET_THUMB);
            vec![art]
        } else if query.starts_with("user_alive_command") {
            let parts: Vec<&str> = query.split_whitespace().collect();
            let orig_msg_id = parts.get(1).copied().unwrap_or("0");
            let target_uid = parts
                .get(2)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(from_id);
            let dc_id = parts.get(3).copied().unwrap_or("5");
            let chat_id = parts.get(4).copied().unwrap_or("0");

            let status = if target_uid == self.config.owner_id {
                "founder"
            } else if self.config.is_admin(target_uid) {
                "admin"
            } else {
                "user"
            };
            let plan = self
                .db
                .get_plan(target_uid)
                .await
                .unwrap_or_else(|_| "small".to_string());
            let waktuhabis = self
                .db
                .get_date_end(target_uid)
                .await
                .ok()
                .flatten()
                .map(|d| d.with_timezone(&Jakarta).format("%d-%B-%Y").to_string())
                .unwrap_or_else(|| "None".to_string());
            let ping_started = Instant::now();
            let _ = self.http.get(self.api_url("getMe")).send().await;
            let ping_ms = ping_started.elapsed().as_secs_f64() * 1000.0;
            let uptime = format_human_uptime(self.clients.uptime_secs());

            let msg = format!(
                "<b>Riaa Userbot</b>\n\
                 \x20   <b>status:</b> <b><i>{}</i></b> | {status}\n\
                 \x20   • <b>expired:</b> <code>{waktuhabis}</code>\n\
                 \x20   • <b>dc_id:</b> <code>{dc_id}</code>\n\
                 \x20   • <b>ping_dc:</b> <code>{ping_ms:.2} ms</code>\n\
                 \x20   • <b>cilik_uptime:</b> <code>{uptime}</code>\n\n\
                 ® <i>small bot, but lots of features</i>",
                escape_html(&plan)
            );
            vec![article_result(
                "alive_0",
                "alive",
                "Riaa Userbot Alive Status",
                &msg,
                Some(json!({
                    "inline_keyboard": [[{
                        "text": "Close",
                        "callback_data": format!("close {target_uid} {orig_msg_id} {chat_id}")
                    }]]
                })),
            )]
        } else if query.eq_ignore_ascii_case("callculator") || query.eq_ignore_ascii_case("calculator") {
            vec![article_result(
                "calc_0",
                "🧮 Kalkulator Interaktif",
                "Kalkulator tombol inline",
                "🧮 <b>Kalkulator</b>\n\n<code>0</code>",
                Some(build_calc_keyboard()),
            )]
        } else if let Some(rest) = query.strip_prefix("get_font") {
            let text = rest.trim();
            let sample = if text.is_empty() { "Riaa Userbot" } else { text };
            self.font_texts
                .insert(from_id, (sample.to_string(), Instant::now()));
            let bold = escape_html(&map_unicode_font(sample, 0x1D400, 0x1D41A, Some(0x1D7CE)));
            vec![article_result(
                "font_0",
                "✨ Font Generator Interaktif",
                sample,
                &format!("✨ <b>Font Generator</b>\n\n<code>{bold}</code>"),
                Some(build_font_keyboard(from_id)),
            )]
        } else if let Some(rest) = query.strip_prefix("secret ") {
            let parts: Vec<&str> = rest.splitn(3, ' ').collect();
            let sender_id = parts.first().and_then(|s| s.parse::<i64>().ok()).unwrap_or(from_id);
            let target_id = parts.get(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let target_name = escape_html(parts.get(2).copied().unwrap_or("User"));
            vec![article_result(
                "secret_0",
                "🔏 Pesan Rahasia",
                &format!("Pesan rahasia untuk {target_name}"),
                &format!(
                    "🔏 <b>Pesan Rahasia untuk <a href=\"tg://user?id={target_id}\">{target_name}</a></b>"
                ),
                Some(json!({
                    "inline_keyboard": [[{
                        "text": "💬 Buka Pesan Rahasia",
                        "callback_data": format!("read {sender_id} {target_id}")
                    }]]
                })),
            )]
        } else if let Some(rest) = query.strip_prefix("suit_lobby ") {
            let parts: Vec<&str> = rest.splitn(3, ' ').collect();
            let p1 = parts.first().and_then(|s| s.parse::<i64>().ok()).unwrap_or(from_id);
            let p2 = parts.get(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let opp_name = escape_html(parts.get(2).copied().unwrap_or("Lawan"));
            vec![article_result(
                "suit_0",
                "✊✌️✋ Tantangan Suit PvP",
                &format!("Tantang {opp_name} main Suit!"),
                &format!(
                    "✊✌️✋ <b>Tantangan Suit PvP!</b>\n\n\
                     <a href=\"tg://user?id={p1}\">Penantang</a> vs <a href=\"tg://user?id={p2}\">{opp_name}</a>\n\
                     Pilih gerakanmu lewat tombol di bawah!"
                ),
                Some(json!({
                    "inline_keyboard": [[
                        {"text": "✊ Batu", "callback_data": format!("suit:{p1}:{p2}:batu")},
                        {"text": "✌️ Gunting", "callback_data": format!("suit:{p1}:{p2}:gunting")},
                        {"text": "✋ Kertas", "callback_data": format!("suit:{p1}:{p2}:kertas")}
                    ]]
                })),
            )]
        } else if let Some(rest) = query.strip_prefix("lobby_") {
            let chat_id = rest.trim().parse::<i64>().unwrap_or(from_id);
            vec![article_result(
                "uno_0",
                "🃏 UNO Game Lobby",
                "Mulai lobby UNO interaktif di grup",
                "🃏 <b>UNO Game Lobby</b>\n\nTekan <b>Gabung</b> untuk ikut bermain (min. 2 pemain), lalu tekan <b>Mulai</b>!",
                Some(json!({
                    "inline_keyboard": [
                        [
                            {"text": "➕ Gabung UNO", "callback_data": format!("uno:join:{chat_id}")},
                            {"text": "▶️ Mulai Game", "callback_data": format!("uno:start:{chat_id}")}
                        ],
                        [
                            {"text": "🃏 Tarik Kartu / Main", "callback_data": format!("uno:play:{chat_id}")}
                        ]
                    ]
                })),
            )]
        } else if let Some(url) = query.strip_prefix("tg_m ") {
            let clean_url = url.trim();
            let url_html = escape_html(clean_url);
            vec![article_result(
                "tgm_0",
                "🌐 Link Publik Siap",
                clean_url,
                &format!("✅ <b>Berhasil diunggah!</b>\n🔗 <code>{url_html}</code>"),
                Some(json!({
                    "inline_keyboard": [[
                        {"text": "🌐 Buka Link", "url": clean_url}
                    ]]
                })),
            )]
        } else if let Some(rest) = query.strip_prefix("info_user ") {
            let parts: Vec<&str> = rest.splitn(4, '|').collect();
            let uid = escape_html(parts.first().copied().unwrap_or("0"));
            let uname = escape_html(parts.get(1).copied().unwrap_or("-"));
            let flags = escape_html(parts.get(2).copied().unwrap_or("-"));
            let name = escape_html(parts.get(3).copied().unwrap_or("User"));
            vec![article_result(
                "whois_0",
                &format!("👤 User Info: {name}"),
                &format!("ID: {uid}"),
                &format!(
                    "<b>👤 User Info</b>\n\n\
                     • <b>ID:</b> <code>{uid}</code>\n\
                     • <b>Nama:</b> {name}\n\
                     • <b>Username:</b> <code>{uname}</code>\n\
                     • <b>Status:</b> <code>{flags}</code>"
                ),
                Some(json!({
                    "inline_keyboard": [[
                        {"text": "👤 Buka Profil", "url": format!("tg://user?id={uid}")}
                    ]]
                })),
            )]
        } else if let Some(rest) = query.strip_prefix("logsreceive ") {
            let parts: Vec<&str> = rest.splitn(6, '|').collect();
            let raw_chat_id = parts.first().copied().unwrap_or("0").trim();
            let raw_msg_id = parts.get(1).copied().unwrap_or("1").trim();
            let raw_uname = parts.get(2).copied().unwrap_or("-").trim();
            let chat_title = escape_html(parts.get(3).copied().unwrap_or(raw_chat_id));
            let sender = escape_html(parts.get(4).copied().unwrap_or("User"));
            let snippet = escape_html(parts.get(5).copied().unwrap_or(""));

            let bare_cid = raw_chat_id
                .strip_prefix("-100")
                .unwrap_or_else(|| raw_chat_id.trim_start_matches('-'));
            let msg_url = if !raw_uname.is_empty() && raw_uname != "-" {
                format!("https://t.me/{}/{raw_msg_id}", raw_uname.trim_start_matches('@'))
            } else {
                format!("https://t.me/c/{bare_cid}/{raw_msg_id}")
            };

            vec![article_result(
                "log_0",
                "🔔 Mention Logger",
                &sender,
                &format!(
                    "<blockquote><b>#TagMention</b></blockquote>\n\n\
                     <b>Name:</b> {sender}\n\
                     <b>Chat:</b> <b>{chat_title}</b>\n\n\
                     <b><u>Message:</u></b>\n\
                     <code>{snippet}</code>"
                ),
                Some(json!({
                    "inline_keyboard": [[
                        {"text": "🔗 Message Link", "url": msg_url}
                    ]]
                })),
            )]
        } else if let Some(rest) = query.strip_prefix("pmpermit ") {
            self.build_inline_pmpermit_result(from_id, from_name, rest).await
        } else if let Some(rest) = query.strip_prefix("notes_buttonsample ") {
            self.build_inline_note_result(from_id, from_name, rest).await
        } else if let Some(rest) = query.strip_prefix("filter_buttonsample ") {
            self.build_inline_filter_result(from_id, from_name, rest).await
        } else if query.eq_ignore_ascii_case("setting_ubotmu") {
            let (html, markup) = self.build_settings_panel(from_id).await;
            vec![article_result(
                "setting_0",
                "⚙️ Pengaturan Userbot",
                "Atur Notes, Prefix, PM Permit, dan Logger",
                &html,
                Some(markup),
            )]
        } else if query.starts_with("markdown_help") {
            let close_suffix = query
                .strip_prefix("markdown_help")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| from_id.to_string());
            let markup = json!({
                "inline_keyboard": [
                    [{"text": "👤 User Formatting", "callback_data": format!("mrkdwn_user {close_suffix}")}],
                    [{"text": "Close", "callback_data": format!("close {close_suffix}")}]
                ]
            });
            vec![article_result(
                "md_0",
                "📝 Panduan Format Markdown & Tombol",
                "Cara memformat Notes, Tombol URL & Callback",
                MARKDOWN_GUIDE_HTML,
                Some(markup),
            )]
        } else if query.eq_ignore_ascii_case("pic") || query.eq_ignore_ascii_case("image") {
            let bot_uname = &self.config.username_bot;
            let mut art = article_result(
                "pic_usage",
                "🔍 Image Search",
                &format!("Usage: @{bot_uname} pic <nama gambar>"),
                &format!(
                    "Usage: <code>@{bot_uname} pic &lt;nama gambar&gt;</code> atau <code>@{bot_uname} image &lt;nama gambar&gt;</code>"
                ),
                None,
            );
            art["thumbnail_url"] = json!(PIC_THUMB);
            vec![art]
        } else if let Some(rest) = strip_prefix_ci(query, "pic ")
            .or_else(|| strip_prefix_ci(query, "image "))
        {
            self.build_inline_pic_results(from_id, rest.trim()).await
        } else if query.eq_ignore_ascii_case("yt") || query.eq_ignore_ascii_case("youtube") {
            let bot_uname = &self.config.username_bot;
            let mut art = article_result(
                "yt_usage",
                "📥 YouTube Downloader",
                &format!("Usage: @{bot_uname} yt <judul atau link YouTube>"),
                &format!("Usage: <code>@{bot_uname} yt &lt;judul atau link YouTube&gt;</code>"),
                None,
            );
            art["thumbnail_url"] = json!(YT_THUMB);
            vec![art]
        } else if let Some(rest) = strip_prefix_ci(query, "yt ")
            .or_else(|| strip_prefix_ci(query, "youtube "))
        {
            self.build_inline_yt_results(from_id, rest.trim()).await
        } else if query.starts_with("pdftoimg") {
            let bot_uname = &self.config.username_bot;
            vec![article_result(
                "pdf2img_0",
                "🖼️ Konversi PDF ke Gambar",
                "Ubah file PDF menjadi gambar JPEG",
                "<b>Silakan kirim file PDF yang ingin dikonversi ke gambar di bot.</b>",
                Some(json!({
                    "inline_keyboard": [[
                        {"text": "📂 Kirim File PDF", "url": format!("https://t.me/{bot_uname}?start=pdftoimg")}
                    ]]
                })),
            )]
        } else if query.starts_with("imgtopdf") {
            let bot_uname = &self.config.username_bot;
            vec![article_result(
                "img2pdf_0",
                "📄 Gabungkan Foto ke PDF",
                "Gabungkan beberapa foto menjadi 1 file PDF",
                "<b>Silakan kirim foto-foto yang ingin dikonversi ke PDF di bot.</b>",
                Some(json!({
                    "inline_keyboard": [[
                        {"text": "📂 Kirim Foto", "url": format!("https://t.me/{bot_uname}?start=imgtopdf")}
                    ]]
                })),
            )]
        } else {
            let prefixes = self.clients.get_prefixes(from_id);
            let (html, markup) = build_v1_help_page(0, &prefixes, &format!("close {from_id}"));
            vec![article_result(
                "help_default",
                "Daftar Perintah",
                "Daftar menu Riaa Userbot",
                &html,
                Some(markup),
            )]
        };

        let resp = self
            .http
            .post(self.api_url("answerInlineQuery"))
            .json(&json!({
                "inline_query_id": iq_id,
                "results": results,
                "cache_time": 0,
                "is_personal": true
            }))
            .send()
            .await;

        if let Ok(r) = resp {
            if !r.status().is_success() {
                let body = r.text().await.unwrap_or_default();
                warn!(query, body = %body, "answerInlineQuery returned error");
            }
        }
    }

    async fn can_use_inline_media(&self, user_id: i64) -> bool {
        self.clients.is_online(user_id)
            || self.config.is_admin(user_id)
            || self.db.get_ubot(user_id).await.ok().flatten().is_some()
            || self
                .db
                .get_prem()
                .await
                .map(|v| v.contains(&user_id))
                .unwrap_or(false)
    }

    fn inline_not_member_result(&self) -> Vec<Value> {
        let bot_uname = &self.config.username_bot;
        vec![article_result(
            "not_member",
            &format!("Anda bukan pengguna @{bot_uname}"),
            "Silakan aktifkan paket Riaa Userbot untuk menggunakan fitur ini",
            &format!("Untuk menggunakan fitur ini, silakan pesan di @{bot_uname}."),
            None,
        )]
    }

    async fn build_inline_pic_results(&self, from_id: i64, search_q: &str) -> Vec<Value> {
        if !self.can_use_inline_media(from_id).await {
            return self.inline_not_member_result();
        }
        if search_q.is_empty() {
            return vec![article_result(
                "pic_empty",
                "🔍 Image Search",
                "Masukkan kata kunci gambar yang ingin dicari",
                "Masukkan nama gambar yang ingin dicari.",
                None,
            )];
        }

        let items = search_image_items(&self.http, search_q, 25).await;
        let safe_q = escape_html(search_q);
        // Short deterministic hash of query so Telegram never collides inline result IDs across queries
        let qhash = search_q
            .bytes()
            .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));

        let results: Vec<Value> = items
            .into_iter()
            .take(20)
            .enumerate()
            .map(|(i, item)| {
                json!({
                    "type": "photo",
                    "id": format!("pic_{qhash:x}_{i}"),
                    "photo_url": item.photo_url,
                    "thumbnail_url": item.thumb_url,
                    "title": search_q,
                    "caption": format!("Hasil pencarian untuk <code>{safe_q}</code>"),
                    "parse_mode": "HTML"
                })
            })
            .collect();

        if results.is_empty() {
            vec![article_result(
                "pic_none",
                "Gambar tidak ditemukan",
                &format!("Tidak ada gambar untuk '{search_q}'"),
                &format!("⚠️ Gambar <code>{safe_q}</code> tidak ditemukan."),
                None,
            )]
        } else {
            results
        }
    }

    async fn build_inline_yt_results(&self, from_id: i64, search_q: &str) -> Vec<Value> {
        if !self.can_use_inline_media(from_id).await {
            return self.inline_not_member_result();
        }
        if search_q.is_empty() {
            return vec![article_result(
                "yt_empty",
                "📥 YouTube Downloader",
                "Masukkan judul video atau link YouTube",
                "Masukkan judul video atau link YouTube.",
                None,
            )];
        }

        let items = search_youtube(&self.http, search_q, 10).await;
        if items.is_empty() {
            let safe_q = escape_html(search_q);
            return vec![article_result(
                "yt_none",
                "Video tidak ditemukan",
                &format!("Tidak ada hasil YouTube untuk '{search_q}'"),
                &format!("⚠️ Video YouTube <code>{safe_q}</code> tidak ditemukan."),
                None,
            )];
        }

        items
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                let safe_title = escape_html(&item.title);
                let safe_channel = escape_html(&item.channel);
                let safe_dur = escape_html(&item.duration);
                let watch_url = format!("https://www.youtube.com/watch?v={}", item.video_id);
                let caption = format!(
                    "<a href=\"{}\">&#8203;</a><a href=\"{watch_url}\">{safe_title}</a>\n\
                     📢 <b>Channel:</b> {safe_channel}\n\
                     🧭 <b>Durasi:</b> {safe_dur}",
                    item.thumbnail
                );
                let kb = json!({
                    "inline_keyboard": [[
                        {"text": "🎬 Download Video", "callback_data": format!("download_video {}", item.video_id)},
                        {"text": "🎵 Download Audio", "callback_data": format!("download_audio {}", item.video_id)}
                    ]]
                });
                json!({
                    "type": "article",
                    "id": format!("yt_{i}_{}", item.video_id),
                    "title": item.title,
                    "description": format!("Channel: {} | Durasi: {}", item.channel, item.duration),
                    "thumbnail_url": item.thumbnail,
                    "input_message_content": {
                        "message_text": caption,
                        "parse_mode": "HTML",
                        "disable_web_page_preview": false
                    },
                    "reply_markup": kb
                })
            })
            .collect()
    }

    /// Background handler for inline `@bot yt` `download_video <id>` & `download_audio <id>` callbacks.
    pub async fn handle_yt_download_callback(
        &self,
        actor_id: i64,
        video_id: String,
        is_audio: bool,
        target: EditTarget,
    ) {
        let watch_url = format!("https://www.youtube.com/watch?v={video_id}");
        self.edit_target_html(
            &target,
            if is_audio {
                "🚀 <b>Sedang mengunduh audio YouTube...</b>"
            } else {
                "🚀 <b>Sedang mengunduh video YouTube...</b>"
            },
            None,
        )
        .await;

        let mut meta_title = format!("YouTube ({video_id})");
        let mut meta_channel = "YouTube".to_string();
        let mut meta_dur_secs = 0u64;
        let media_type = if is_audio { "audio" } else { "video" };
        let mut downloaded: Option<(Vec<u8>, String)> = None;
        let mut last_err = String::new();

        match resolve_youtube_streams(&self.http, &video_id).await {
            Ok(stream) => {
                if !stream.title.is_empty() {
                    meta_title = stream.title.clone();
                }
                if !stream.channel.is_empty() {
                    meta_channel = stream.channel.clone();
                }
                meta_dur_secs = stream.duration_secs;
                let clean_name = sanitize_filename(&meta_title, &video_id);

                if is_audio {
                    if let Some(src_url) = stream.audio_url.as_deref().or(stream.video_url.as_deref()) {
                        match download_url_to_temp_with_ua(
                            &self.http,
                            src_url,
                            "mp4",
                            MAX_BOT_API_MEDIA_BYTES,
                            Some(&stream.user_agent),
                        )
                        .await
                        {
                            Ok(raw_tmp) => {
                                let (bytes, ext) = match transcode_file_to_mp3(raw_tmp.path()).await {
                                    Ok(mp3) => (tokio::fs::read(mp3.path()).await.unwrap_or_default(), "mp3"),
                                    Err(_) => (tokio::fs::read(raw_tmp.path()).await.unwrap_or_default(), "m4a"),
                                };
                                if !bytes.is_empty() {
                                    downloaded = Some((bytes, format!("{clean_name}.{ext}")));
                                }
                            }
                            Err(e) => last_err = e.to_string(),
                        }
                    }
                } else if let Some(src_url) = stream.video_url.as_deref() {
                    match download_url_to_temp_with_ua(
                        &self.http,
                        src_url,
                        "mp4",
                        MAX_BOT_API_MEDIA_BYTES,
                        Some(&stream.user_agent),
                    )
                    .await
                    {
                        Ok(vid_tmp) => {
                            let bytes = tokio::fs::read(vid_tmp.path()).await.unwrap_or_default();
                            if !bytes.is_empty() {
                                downloaded = Some((bytes, format!("{clean_name}.mp4")));
                            }
                        }
                        Err(e) => last_err = e.to_string(),
                    }
                }
            }
            Err(e) => last_err = e.to_string(),
        }

        // Automatic fallback to local `yt-dlp` if HTTP proxy streams failed
        if downloaded.is_none() {
            match download_via_yt_dlp(&watch_url, is_audio, 48).await {
                Ok((_dir, files)) => {
                    if let Some(first) = files.first() {
                        let bytes = tokio::fs::read(first).await.unwrap_or_default();
                        if !bytes.is_empty() && bytes.len() <= MAX_BOT_API_MEDIA_BYTES {
                            let fname = first
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(if is_audio { "audio.mp3" } else { "video.mp4" })
                                .to_string();
                            if meta_title.starts_with("YouTube (") {
                                if let Some(stem) = first.file_stem().and_then(|s| s.to_str()) {
                                    meta_title = stem.to_string();
                                }
                            }
                            downloaded = Some((bytes, fname));
                        }
                    }
                }
                Err(e) => {
                    if last_err.is_empty() {
                        last_err = e.to_string();
                    }
                }
            }
        }

        let Some((file_bytes, file_name)) = downloaded else {
            self.edit_target_html(
                &target,
                &format!(
                    "❌ Gagal mengunduh media YouTube: <code>{}</code>\n🔗 <a href=\"{watch_url}\">Buka di YouTube</a>",
                    escape_html(&last_err)
                ),
                None,
            )
            .await;
            return;
        };

        let safe_title = escape_html(&meta_title);
        let safe_channel = escape_html(&meta_channel);
        let dur_str = if meta_dur_secs > 0 {
            format!("{}:{:02}", meta_dur_secs / 60, meta_dur_secs % 60)
        } else {
            "-".to_string()
        };
        let caption = format!(
            "<b>🏷 Judul:</b> {safe_title}\n\
             <b>📢 Channel:</b> {safe_channel}\n\
             <b>🧭 Durasi:</b> {dur_str}\n\
             <b>🔗 Tautan:</b> <a href=\"{watch_url}\">YouTube</a>"
        );

        if file_bytes.is_empty() {
            self.edit_target_html(&target, "❌ File media kosong.", None).await;
            return;
        }

        // 1. Try direct multipart `editMessageMedia` with `attach://media_file`
        let mut media_obj = json!({
            "type": media_type,
            "media": "attach://media_file",
            "caption": caption,
            "parse_mode": "HTML"
        });
        if media_type == "video" {
            media_obj["supports_streaming"] = json!(true);
            if meta_dur_secs > 0 {
                media_obj["duration"] = json!(meta_dur_secs);
            }
        } else {
            media_obj["title"] = json!(meta_title);
            media_obj["performer"] = json!(meta_channel);
            if meta_dur_secs > 0 {
                media_obj["duration"] = json!(meta_dur_secs);
            }
        }

        let mut form = Form::new().text("media", media_obj.to_string()).part(
            "media_file",
            Part::bytes(file_bytes.clone()).file_name(file_name.clone()),
        );
        form = match &target {
            EditTarget::Chat { chat_id, message_id } => form
                .text("chat_id", chat_id.to_string())
                .text("message_id", message_id.to_string()),
            EditTarget::Inline(inline_id) => form.text("inline_message_id", inline_id.clone()),
        };

        let direct_ok = match self
            .http
            .post(self.api_url("editMessageMedia"))
            .multipart(form)
            .timeout(std::time::Duration::from_secs(120))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => true,
            Ok(r) => {
                let err_txt = r.text().await.unwrap_or_default();
                warn!(video_id, error = %err_txt, "Direct editMessageMedia failed — trying file_id relay");
                false
            }
            Err(e) => {
                warn!(video_id, error = %e, "Direct editMessageMedia network error");
                false
            }
        };
        if direct_ok {
            return;
        }

        // 2. Fallback for inline messages: upload to actor_id (or owner_id) to get Telegram `file_id`,
        // then call `editMessageMedia` using that cached `file_id`, and clean up the temporary PM message.
        let relay_candidates: Vec<i64> = if actor_id > 0 && actor_id != self.config.owner_id {
            vec![actor_id, self.config.owner_id]
        } else {
            vec![self.config.owner_id]
        };
        let (send_method, field_name) = if media_type == "video" {
            ("sendVideo", "video")
        } else {
            ("sendAudio", "audio")
        };

        for relay_chat in relay_candidates {
            if relay_chat <= 0 {
                continue;
            }
            let relay_form = Form::new()
                .text("chat_id", relay_chat.to_string())
                .part(
                    field_name,
                    Part::bytes(file_bytes.clone()).file_name(file_name.clone()),
                );
            let Ok(resp) = self
                .http
                .post(self.api_url(send_method))
                .multipart(relay_form)
                .timeout(std::time::Duration::from_secs(120))
                .send()
                .await
            else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(val) = resp.json::<Value>().await else {
                continue;
            };
            let temp_mid = val.pointer("/result/message_id").and_then(|v| v.as_i64());
            let file_id = val
                .pointer(&format!("/result/{field_name}/file_id"))
                .and_then(|v| v.as_str())
                .map(String::from);

            if let Some(fid) = file_id {
                media_obj["media"] = json!(fid);
                let payload = match &target {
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
                let edited = self
                    .http
                    .post(self.api_url("editMessageMedia"))
                    .json(&payload)
                    .send()
                    .await
                    .map(|r| r.status().is_success())
                    .unwrap_or(false);
                if let Some(mid) = temp_mid {
                    let _ = self
                        .http
                        .post(self.api_url("deleteMessage"))
                        .json(&json!({ "chat_id": relay_chat, "message_id": mid }))
                        .send()
                        .await;
                }
                if edited {
                    return;
                }
            }
        }

        self.edit_target_html(
            &target,
            &format!(
                "❌ Gagal mengunggah media ke pesan inline (mungkin melebihi batas 50MB Bot API).\n\
                 🔗 <a href=\"{watch_url}\">Buka di YouTube</a>"
            ),
            None,
        )
        .await;
    }

    pub async fn handle_calc_callback(&self, cb_id: &str, key: &str, token: &str, target: &EditTarget) {
        let mut expr = self
            .calc_buffers
            .get(key)
            .map(|v| v.0.clone())
            .unwrap_or_default();

        match token {
            "C" => expr.clear(),
            "DEL" => {
                expr.pop();
            }
            "=" => {
                if !expr.is_empty() {
                    match eval_math_expr(&expr) {
                        Ok(val) => {
                            let formatted = if val.fract().abs() < 1e-10 {
                                format!("{:.0}", val)
                            } else {
                                format!("{:.6}", val)
                                    .trim_end_matches('0')
                                    .trim_end_matches('.')
                                    .to_string()
                            };
                            expr = formatted;
                        }
                        Err(_) => {
                            self.answer_callback(cb_id, "❌ Ekspresi tidak valid!", true).await;
                            return;
                        }
                    }
                }
            }
            ch => {
                if expr.len() < 48 {
                    expr.push_str(ch);
                }
            }
        }

        self.calc_buffers
            .insert(key.to_string(), (expr.clone(), Instant::now()));
        self.answer_callback(cb_id, "", false).await;
        let display = if expr.is_empty() {
            "0".to_string()
        } else {
            escape_html(&expr)
        };
        self.edit_target_html(
            target,
            &format!("🧮 <b>Kalkulator</b>\n\n<code>{display}</code>"),
            Some(build_calc_keyboard()),
        )
        .await;
    }

    pub async fn handle_font_callback(
        &self,
        cb_id: &str,
        owner_uid: i64,
        style: &str,
        target: &EditTarget,
    ) {
        let source = self
            .font_texts
            .get(&owner_uid)
            .map(|v| v.0.clone())
            .unwrap_or_else(|| "Riaa Userbot".to_string());
        let (label, converted) = match style {
            "bold" => ("Bold", map_unicode_font(&source, 0x1D400, 0x1D41A, Some(0x1D7CE))),
            "italic" => ("Italic", map_unicode_font(&source, 0x1D434, 0x1D44E, None)),
            "mono" => ("Monospace", map_unicode_font(&source, 0x1D670, 0x1D68A, Some(0x1D7F6))),
            "double" => ("Double", map_unicode_font(&source, 0x1D538, 0x1D552, Some(0x1D7D8))),
            "smallcaps" => ("SmallCaps", to_smallcaps(&source)),
            _ => ("Normal", source),
        };
        let safe_converted = escape_html(&converted);
        self.answer_callback(cb_id, &format!("✨ Style: {label}"), false).await;
        self.edit_target_html(
            target,
            &format!("✨ <b>Font Generator ({label})</b>\n\n<code>{safe_converted}</code>"),
            Some(build_font_keyboard(owner_uid)),
        )
        .await;
    }

    pub async fn handle_setting_callback(
        &self,
        cb_id: &str,
        actor_id: i64,
        owner_uid: i64,
        action: &str,
        target: &EditTarget,
    ) {
        if actor_id != owner_uid && !self.config.is_admin(actor_id) {
            self.answer_callback(cb_id, "⛔ Hanya pemilik akun yang dapat mengubah pengaturan ini!", true)
                .await;
            return;
        }
        match action {
            "pm" => {
                let cur = self.clients.hot_cache().is_pmpermit_enabled(owner_uid);
                let next = !cur;
                self.clients.hot_cache().set_pmpermit_enabled(owner_uid, next);
                let _ = self.db.set_pmpermit_enabled(owner_uid, next).await;
            }
            "logs" => {
                let (cur, _) = self.clients.hot_cache().logs_and_spy_flags(owner_uid);
                let next = !cur;
                self.clients.hot_cache().set_logs_enabled(owner_uid, next);
                let _ = self.db.set_user_logs(owner_uid, if next { "on" } else { "off" }).await;
            }
            "spy" => {
                let (_, cur) = self.clients.hot_cache().logs_and_spy_flags(owner_uid);
                let next = !cur;
                self.clients.hot_cache().set_spy_enabled(owner_uid, next);
                let _ = self.db.set_spy_mode(owner_uid, if next { "on" } else { "off" }).await;
            }
            _ => {}
        }
        self.answer_callback(cb_id, "✅ Pengaturan diperbarui!", false).await;
        let (html, markup) = self.build_settings_panel(owner_uid).await;
        self.edit_target_html(target, &html, Some(markup)).await;
    }

    async fn build_settings_panel(&self, owner_uid: i64) -> (String, Value) {
        let pm = self.clients.hot_cache().is_pmpermit_enabled(owner_uid);
        let (logs, spy) = self.clients.hot_cache().logs_and_spy_flags(owner_uid);
        let badge = |b: bool| if b { "✅ ON" } else { "❌ OFF" };
        let bot_uname = self.config.username_bot.trim().trim_start_matches('@');
        let html = format!(
            "⚙️ <b>Pengaturan Cepat Userbot</b>\n\n\
             • <b>PM Permit:</b> {}\n\
             • <b>TagMention Logs:</b> {}\n\
             • <b>LogDel / TTL Spy:</b> {}\n\n\
             💡 <i>Untuk mengatur <b>Notes (Tombol/Media)</b> &amp; <b>Prefix</b>, tekan tombol <b>Go Setting</b> di bawah.</i>",
            badge(pm),
            badge(logs),
            badge(spy)
        );
        let markup = json!({
            "inline_keyboard": [
                [{"text": format!("🛡️ PM Permit: {}", badge(pm)), "callback_data": format!("setting:pm:{owner_uid}")}],
                [{"text": format!("🔔 Logs Mention: {}", badge(logs)), "callback_data": format!("setting:logs:{owner_uid}")}],
                [{"text": format!("🕵️ LogDel Spy: {}", badge(spy)), "callback_data": format!("setting:spy:{owner_uid}")}],
                [{"text": "▶️ Go Setting (Notes & Prefix)", "url": format!("https://t.me/{bot_uname}?start=setting_my_ubot")}]
            ]
        });
        (html, markup)
    }
}

fn article_result(
    id: &str,
    title: &str,
    description: &str,
    html: &str,
    reply_markup: Option<Value>,
) -> Value {
    let mut obj = json!({
        "type": "article",
        "id": id,
        "title": title,
        "description": description,
        "input_message_content": {
            "message_text": html,
            "parse_mode": "HTML",
            "disable_web_page_preview": true
        }
    });
    if let Some(rm) = reply_markup {
        obj["reply_markup"] = rm;
    }
    obj
}

fn build_calc_keyboard() -> Value {
    json!({
        "inline_keyboard": [
            [
                {"text": "7", "callback_data": "calc:7"},
                {"text": "8", "callback_data": "calc:8"},
                {"text": "9", "callback_data": "calc:9"},
                {"text": "÷", "callback_data": "calc:/"}
            ],
            [
                {"text": "4", "callback_data": "calc:4"},
                {"text": "5", "callback_data": "calc:5"},
                {"text": "6", "callback_data": "calc:6"},
                {"text": "×", "callback_data": "calc:*"}
            ],
            [
                {"text": "1", "callback_data": "calc:1"},
                {"text": "2", "callback_data": "calc:2"},
                {"text": "3", "callback_data": "calc:3"},
                {"text": "-", "callback_data": "calc:-"}
            ],
            [
                {"text": "C", "callback_data": "calc:C"},
                {"text": "0", "callback_data": "calc:0"},
                {"text": ".", "callback_data": "calc:."},
                {"text": "+", "callback_data": "calc:+"}
            ],
            [
                {"text": "⌫", "callback_data": "calc:DEL"},
                {"text": "=", "callback_data": "calc:="}
            ]
        ]
    })
}

fn build_font_keyboard(owner_uid: i64) -> Value {
    json!({
        "inline_keyboard": [
            [
                {"text": "𝐁𝐨𝐥𝐝", "callback_data": format!("font:{owner_uid}:bold")},
                {"text": "𝐼𝑡𝑎𝑙𝑖𝑐", "callback_data": format!("font:{owner_uid}:italic")},
                {"text": "𝙼𝚘𝚗𝚘", "callback_data": format!("font:{owner_uid}:mono")}
            ],
            [
                {"text": "𝔻𝕠𝕦𝕓𝕝𝕖", "callback_data": format!("font:{owner_uid}:double")},
                {"text": "ꜱᴍᴀʟʟᴄᴀᴘꜱ", "callback_data": format!("font:{owner_uid}:smallcaps")},
                {"text": "Normal", "callback_data": format!("font:{owner_uid}:normal")}
            ]
        ]
    })
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}

fn sanitize_filename(title: &str, fallback: &str) -> String {
    let cleaned: String = title
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(60)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calc_and_font_keyboards_are_valid_inline_markup() {
        let calc = build_calc_keyboard();
        let rows = calc["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[4][1]["callback_data"], "calc:=");

        let font = build_font_keyboard(12345);
        let frows = font["inline_keyboard"].as_array().unwrap();
        assert_eq!(frows.len(), 2);
        assert_eq!(frows[0][0]["callback_data"], "font:12345:bold");
        assert_eq!(frows[1][1]["callback_data"], "font:12345:smallcaps");
    }

    #[test]
    fn article_result_builds_html_payload_with_optional_markup() {
        let res = article_result(
            "help_0",
            "Menu",
            "Desc",
            "<b>Halo</b>",
            Some(build_calc_keyboard()),
        );
        assert_eq!(res["type"], "article");
        assert_eq!(res["id"], "help_0");
        assert_eq!(res["input_message_content"]["parse_mode"], "HTML");
        assert!(res.get("reply_markup").is_some());

        let plain = article_result("md_0", "MD", "Desc", "<i>ok</i>", None);
        assert!(plain.get("reply_markup").is_none());
    }

    #[test]
    fn edit_target_keys_distinguish_chat_and_inline_messages() {
        let chat = EditTarget::Chat {
            chat_id: -100123,
            message_id: 99,
        };
        let inline = EditTarget::Inline("AQAAinlineID".to_string());
        assert_eq!(chat.key(), "c:-100123:99");
        assert_eq!(inline.key(), "i:AQAAinlineID");
    }
}

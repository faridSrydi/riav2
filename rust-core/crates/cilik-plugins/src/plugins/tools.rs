use crate::plugins::{escape_html, parse_flood_wait_secs, CommandContext};
use chrono_tz::Asia::Jakarta;
use grammers_client::message::InputMessage;
use grammers_client::peer::Peer;
use grammers_session::types::PeerKind;
use grammers_tl_types as tl;
use rand::Rng;
use std::time::{Duration, Instant};

const DEFAULT_EMOJI_PONG: &str = "<emoji id=5269563867305879894>🏓</emoji>";
const DEFAULT_EMOJI_UPTIME: &str = "<emoji id=5316615057939897832>⏰</emoji>";
const DEFAULT_EMOJI_MENTION: &str = "<emoji id=6226371543065167427>👑</emoji>";

fn format_human_uptime(mut seconds: u64) -> String {
    if seconds == 0 {
        return "0s".to_string();
    }
    const UNITS: &[(&str, u64)] = &[
        ("w", 60 * 60 * 24 * 7),
        ("d", 60 * 60 * 24),
        ("h", 60 * 60),
        ("m", 60),
        ("s", 1),
    ];
    let mut parts = Vec::new();
    for (unit, div) in UNITS {
        let amt = seconds / div;
        seconds %= div;
        if amt > 0 {
            parts.push(format!("{amt}{unit}"));
        }
    }
    parts.join(":")
}

/// Parse stored emote format `<emoji id=5269563867305879894>🏓</emoji>` OR
/// `<tg-emoji emoji-id="5269563867305879894">🏓</tg-emoji>` into `(fallback_emoji, Some(doc_id))`.
fn parse_custom_emoji_tag(raw: &str, default_fallback: &str) -> (String, Option<i64>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (default_fallback.to_string(), None);
    }
    let normalized = crate::plugins::normalize_custom_emoji_tags(trimmed);
    if let Some(rest) = normalized.strip_prefix("<tg-emoji emoji-id=\"") {
        if let Some((id_part, after_gt)) = rest.split_once("\">") {
            let emoji_char = after_gt
                .split("</tg-emoji>")
                .next()
                .unwrap_or(default_fallback)
                .trim();
            if let Ok(doc_id) = id_part.trim().parse::<i64>() {
                let fb = if emoji_char.is_empty() {
                    default_fallback
                } else {
                    emoji_char
                };
                return (fb.to_string(), Some(doc_id));
            }
        }
    }
    (trimmed.to_string(), None)
}

/// Build v1-exact Telegram Premium `.ping` message with REAL `MessageEntityCustomEmoji` entities!
fn build_premium_ping_message(
    pong_raw: &str,
    uptime_raw: &str,
    mention_raw: &str,
    delta_ping_str: &str,
    uptime_str: &str,
    owner_uid: i64,
    owner_name: &str,
) -> (String, Vec<tl::enums::MessageEntity>) {
    let (e_pong, id_pong) = parse_custom_emoji_tag(pong_raw, "🏓");
    let (e_up, id_up) = parse_custom_emoji_tag(uptime_raw, "⏰");
    let (e_own, id_own) = parse_custom_emoji_tag(mention_raw, "👑");

    let mut text = String::new();
    let mut entities: Vec<tl::enums::MessageEntity> = Vec::new();
    let mut utf16_len = 0i32;

    let push = |buf: &mut String, off: &mut i32, s: &str| -> (i32, i32) {
        let start = *off;
        let len = s.encode_utf16().count() as i32;
        buf.push_str(s);
        *off += len;
        (start, len)
    };

    // Line 1: <b>{emot_pong} Pong:</b> <code>{delta_ping}ms</code>
    let (l1_start, _) = (utf16_len, 0);
    let (ep_off, ep_len) = push(&mut text, &mut utf16_len, &e_pong);
    if let Some(doc_id) = id_pong {
        entities.push(
            tl::types::MessageEntityCustomEmoji {
                offset: ep_off,
                length: ep_len,
                document_id: doc_id,
            }
            .into(),
        );
    }
    push(&mut text, &mut utf16_len, " Pong:");
    entities.push(
        tl::types::MessageEntityBold {
            offset: l1_start,
            length: utf16_len - l1_start,
        }
        .into(),
    );
    push(&mut text, &mut utf16_len, " ");
    let (p_off, p_len) = push(&mut text, &mut utf16_len, delta_ping_str);
    entities.push(
        tl::types::MessageEntityCode {
            offset: p_off,
            length: p_len,
        }
        .into(),
    );
    push(&mut text, &mut utf16_len, "\n");

    // Line 2: <b>{emot_uptime} Uptime:</b> <code>{uptime}</code>
    let l2_start = utf16_len;
    let (eu_off, eu_len) = push(&mut text, &mut utf16_len, &e_up);
    if let Some(doc_id) = id_up {
        entities.push(
            tl::types::MessageEntityCustomEmoji {
                offset: eu_off,
                length: eu_len,
                document_id: doc_id,
            }
            .into(),
        );
    }
    push(&mut text, &mut utf16_len, " Uptime:");
    entities.push(
        tl::types::MessageEntityBold {
            offset: l2_start,
            length: utf16_len - l2_start,
        }
        .into(),
    );
    push(&mut text, &mut utf16_len, " ");
    let (u_off, u_len) = push(&mut text, &mut utf16_len, uptime_str);
    entities.push(
        tl::types::MessageEntityCode {
            offset: u_off,
            length: u_len,
        }
        .into(),
    );
    push(&mut text, &mut utf16_len, "\n");

    // Line 3: <b>{emot_mention} Owner:</b> <a href="tg://user?id=...">Owner Name</a>
    let l3_start = utf16_len;
    let (eo_off, eo_len) = push(&mut text, &mut utf16_len, &e_own);
    if let Some(doc_id) = id_own {
        entities.push(
            tl::types::MessageEntityCustomEmoji {
                offset: eo_off,
                length: eo_len,
                document_id: doc_id,
            }
            .into(),
        );
    }
    push(&mut text, &mut utf16_len, " Owner:");
    entities.push(
        tl::types::MessageEntityBold {
            offset: l3_start,
            length: utf16_len - l3_start,
        }
        .into(),
    );
    push(&mut text, &mut utf16_len, " ");
    let safe_owner = if owner_name.trim().is_empty() {
        "Owner"
    } else {
        owner_name.trim()
    };
    let (o_off, o_len) = push(&mut text, &mut utf16_len, safe_owner);
    entities.push(
        tl::types::MessageEntityMentionName {
            offset: o_off,
            length: o_len,
            user_id: owner_uid,
        }
        .into(),
    );

    (text, entities)
}

/// Exact v1 `.ping`: real MTProto Ping latency + clean Owner/Non-Premium layout & Telegram Premium Custom Emoji layout!
pub async fn cmd_ping(ctx: &CommandContext<'_>) {
    let ping_id: i64 = {
        let mut rng = rand::rng();
        rng.random_range(1..=i32::MAX as i64)
    };
    let started = Instant::now();
    let _ = ctx.client.invoke(&tl::functions::Ping { ping_id }).await;
    let delta_ms = started.elapsed().as_secs_f64() * 1000.0;
    let delta_str = format!("{delta_ms:.3}ms");

    let me = ctx.client.get_me().await.ok();
    let is_premium = me
        .as_ref()
        .map(|u| matches!(&u.raw, tl::enums::User::User(raw) if raw.premium))
        .unwrap_or(false);

    if !is_premium {
        ctx.reply_html(format!("<b>🏓 Pong!</b>\n<code>{delta_str}</code>"))
            .await;
        return;
    }

    let uptime = format_human_uptime(ctx.mgr.uptime_secs());
    let (e_pong, e_up, e_own) = tokio::join!(
        ctx.mgr.db().get_user_emote(ctx.user_id, "EMOJI_PONG"),
        ctx.mgr.db().get_user_emote(ctx.user_id, "EMOJI_UPTIME"),
        ctx.mgr.db().get_user_emote(ctx.user_id, "EMOJI_MENTION"),
    );
    let pong_raw = e_pong
        .ok()
        .flatten()
        .unwrap_or_else(|| DEFAULT_EMOJI_PONG.to_string());
    let uptime_raw = e_up
        .ok()
        .flatten()
        .unwrap_or_else(|| DEFAULT_EMOJI_UPTIME.to_string());
    let mention_raw = e_own
        .ok()
        .flatten()
        .unwrap_or_else(|| DEFAULT_EMOJI_MENTION.to_string());
    let owner_name = me
        .as_ref()
        .map(|u| u.full_name())
        .unwrap_or_else(|| "Owner".to_string());

    let (plain, entities) = build_premium_ping_message(
        &pong_raw,
        &uptime_raw,
        &mention_raw,
        &delta_str,
        &uptime,
        ctx.user_id,
        &owner_name,
    );
    let fallback_html = format!(
        "<b>🏓 Pong:</b> <code>{delta_str}</code>\n\
         <b>⏰ Uptime:</b> <code>{uptime}</code>\n\
         <b>👑 Owner:</b> <a href=\"tg://user?id={}\">{}</a>",
        ctx.user_id,
        escape_html(&owner_name)
    );
    ctx.reply_entities_or_html(&plain, entities, &fallback_html)
        .await;
}

/// Exact v1 `.setemoji <pong|uptime|mention> <emoji|reset>` (or reply to an emoji) —
/// supports both standard and Telegram Premium custom emojis, even when invoked with an emoji prefix!
pub async fn cmd_setemoji(ctx: &CommandContext<'_>) {
    if ctx.cmd.args.is_empty() {
        ctx.reply_html(
            "Usage: <code>.setemoji &lt;pong|uptime|mention&gt; &lt;emoji|reset&gt;</code> (atau balas ke pesan berisi emoji premium).",
        )
        .await;
        return;
    }
    let (key, default_tag) = match ctx.cmd.args[0].to_ascii_lowercase().as_str() {
        "pong" => ("EMOJI_PONG", DEFAULT_EMOJI_PONG),
        "uptime" => ("EMOJI_UPTIME", DEFAULT_EMOJI_UPTIME),
        "mention" => ("EMOJI_MENTION", DEFAULT_EMOJI_MENTION),
        _ => {
            ctx.reply_html("<b>Mapping tidak ditemukan.</b> Gunakan: <code>pong</code>, <code>uptime</code>, atau <code>mention</code>.")
                .await;
            return;
        }
    };

    let (val_fallback, custom_id) = if ctx.cmd.args.len() >= 2 {
        let val_arg = ctx.cmd.args[1].trim();
        if val_arg.eq_ignore_ascii_case("reset") || val_arg.eq_ignore_ascii_case("default") {
            let (def_fb, def_id) = parse_custom_emoji_tag(default_tag, "🏓");
            match ctx.mgr.db().set_user_emote(ctx.user_id, key, default_tag).await {
                Ok(_) => {
                    let preview = match def_id {
                        Some(id) => format!("<tg-emoji emoji-id=\"{id}\">{}</tg-emoji>", escape_html(&def_fb)),
                        None => escape_html(&def_fb),
                    };
                    ctx.reply_html(format!("<b>🔄 <code>{key}</code> dikembalikan ke default:</b> {preview}"))
                        .await;
                }
                Err(e) => {
                    ctx.reply_html(format!(
                        "❌ Gagal reset emoji: <code>{}</code>",
                        escape_html(&e.to_string())
                    ))
                    .await;
                }
            }
            return;
        }
        // Only inspect CustomEmoji entities AT OR AFTER `val_arg` so a Premium Emoji prefix is NEVER mistaken for the value!
        let min_u16 = ctx
            .args_byte_offset(1)
            .map(|b| ctx.msg.text()[..b].encode_utf16().count() as i32)
            .unwrap_or(0);
        let found_id = ctx.msg.fmt_entities().and_then(|ents| {
            ents.iter().find_map(|e| match e {
                tl::enums::MessageEntity::CustomEmoji(ce) if ce.offset >= min_u16 => {
                    Some(ce.document_id)
                }
                _ => None,
            })
        });
        (val_arg.to_string(), found_id)
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        let rep_text = rep.text().trim();
        let found_ce = rep.fmt_entities().and_then(|ents| {
            ents.iter().find_map(|e| match e {
                tl::enums::MessageEntity::CustomEmoji(ce) => Some((ce.offset, ce.length, ce.document_id)),
                _ => None,
            })
        });
        if let Some((off, len, doc_id)) = found_ce {
            let u16s: Vec<u16> = rep.text().encode_utf16().collect();
            let s = (off.max(0) as usize).min(u16s.len());
            let e = (s + len.max(0) as usize).min(u16s.len());
            let fb = String::from_utf16_lossy(&u16s[s..e]);
            let fb_clean = if fb.trim().is_empty() {
                "✨".to_string()
            } else {
                fb
            };
            (fb_clean, Some(doc_id))
        } else if let Some(first_tok) = rep_text.split_whitespace().next() {
            (first_tok.to_string(), None)
        } else {
            ctx.reply_html("⚠️ Pesan yang dibalas tidak mengandung emoji.")
                .await;
            return;
        }
    } else {
        ctx.reply_html(
            "Usage: <code>.setemoji &lt;pong|uptime|mention&gt; &lt;emoji|reset&gt;</code> (atau balas ke pesan berisi emoji).",
        )
        .await;
        return;
    };

    let stored = match custom_id {
        Some(doc_id) => format!("<emoji id={doc_id}>{val_fallback}</emoji>"),
        None => val_fallback.clone(),
    };
    match ctx.mgr.db().set_user_emote(ctx.user_id, key, &stored).await {
        Ok(_) => {
            let rendered_val = match custom_id {
                Some(doc_id) => format!(
                    "<tg-emoji emoji-id=\"{doc_id}\">{}</tg-emoji>",
                    escape_html(&val_fallback)
                ),
                None => escape_html(&val_fallback),
            };
            ctx.reply_html(format!(
                "<b>✅ <code>{key}</code> berhasil diset ke:</b> {rendered_val}"
            ))
            .await;
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Gagal simpan emoji: <code>{}</code>",
                escape_html(&e.to_string())
            ))
            .await;
        }
    }
}

/// Exact v1 `.alive` — inline `SmallUbot` status card with `Close` button & HTML fallback.
pub async fn cmd_alive(ctx: &CommandContext<'_>) {
    let query = format!(
        "user_alive_command {} {} 5 {}",
        ctx.msg.id(),
        ctx.user_id,
        ctx.chat_id_signed()
    );
    if ctx.send_inline_bot_query_reply(&query).await {
        return;
    }
    let status = if ctx.user_id == ctx.mgr.config().owner_id {
        "founder"
    } else if ctx.mgr.config().is_admin(ctx.user_id) {
        "admin"
    } else {
        "user"
    };
    let plan = ctx.mgr.hot_cache().get_plan(ctx.user_id);
    let exp = ctx
        .mgr
        .db()
        .get_date_end(ctx.user_id)
        .await
        .ok()
        .flatten()
        .map(|d| d.with_timezone(&Jakarta).format("%d-%B-%Y").to_string())
        .unwrap_or_else(|| "None".to_string());
    let uptime = format_human_uptime(ctx.mgr.uptime_secs());
    ctx.reply_html(format!(
        "<b>Riaa Userbot</b>\n\
         \x20   <b>status:</b> <b><i>{}</i></b> | {status}\n\
         \x20   • <b>expired:</b> <code>{exp}</code>\n\
         \x20   • <b>cilik_uptime:</b> <code>{uptime}</code>\n\n\
         ® <i>small bot, but lots of features</i>",
        escape_html(&plan)
    ))
    .await;
}

pub async fn cmd_help(ctx: &CommandContext<'_>) {
    let p = ctx.cmd.prefix.as_str();
    if let Some(cat) = ctx.cmd.args.first().map(|s| s.to_ascii_lowercase()) {
        let section = match cat.as_str() {
            "copy" | "media" => format!(
                "<b>📥 Copy &amp; Media:</b>\n\
                 • <code>{p}copy &lt;link&gt;</code>, <code>{p}copyme &lt;link&gt;</code>\n\
                 • <code>{p}mcopy &lt;link&gt;</code> (Pro), <code>{p}scopy &lt;link&gt;</code> (Pro)\n\
                 • <code>{p}send</code>, <code>{p}sendme</code>, <code>{p}cancelcopy &lt;task_id&gt;</code>"
            ),
            "vc" | "voice" | "cilikai" => format!(
                "<b>🎙️ Voice Chat &amp; CilikAI:</b>\n\
                 • <code>{p}startvc</code>, <code>{p}stopvc</code>, <code>{p}vctitle</code>\n\
                 • <code>{p}joinvc</code> / <code>{p}naik</code>, <code>{p}gbut</code>, <code>{p}runyek</code>, <code>{p}leavevc</code> / <code>{p}turun</code>\n\
                 • <code>{p}cilikai on|off</code>, <code>{p}cilikai ask &lt;pertanyaan&gt;</code>"
            ),
            "dl" | "downloader" | "yt" => format!(
                "<b>⬇️ Downloader Sosmed &amp; YouTube:</b>\n\
                 • <code>{p}dl &lt;link&gt;</code> (TikTok/IG/FB/Twitter/YT)\n\
                 • <code>{p}pic &lt;query&gt;</code>, <code>{p}vid &lt;judul&gt;</code>, <code>{p}song &lt;judul&gt;</code>"
            ),
            "sticker" | "edit" | "converter" => format!(
                "<b>🎨 Stiker, Edit &amp; Converter:</b>\n\
                 • <code>{p}kang</code>, <code>{p}tosticker</code>, <code>{p}toimg</code>, <code>{p}tiny</code>, <code>{p}mmf</code>, <code>{p}stt</code>, <code>{p}packinfo</code>, <code>{p}q</code>\n\
                 • <code>{p}togif</code>, <code>{p}tomp3</code>, <code>{p}toogg</code>, <code>{p}totext</code>, <code>{p}carbon</code>, <code>{p}rmbg</code>, <code>{p}ocr</code>, <code>{p}write</code>, <code>{p}bon</code>, <code>{p}tolink</code>"
            ),
            "admin" | "gcast" | "locks" => format!(
                "<b>📢 Gcast, Admin &amp; Locks:</b>\n\
                 • <code>{p}gcast</code>, <code>{p}addbl</code>, <code>{p}delbl</code>, <code>{p}listbl</code>\n\
                 • <code>{p}ban</code>, <code>{p}unban</code>, <code>{p}mute</code>, <code>{p}unmute</code>, <code>{p}kick</code>, <code>{p}pin</code>, <code>{p}unpin</code>, <code>{p}del</code>, <code>{p}purge</code>, <code>{p}zombies</code>\n\
                 • <code>{p}lock</code>, <code>{p}unlock</code>, <code>{p}locks</code>, <code>{p}staff</code>, <code>{p}invite</code>, <code>{p}join</code>, <code>{p}leave</code>"
            ),
            _ => format!(
                "ℹ️ Kategori tersedia: <code>copy</code>, <code>vc</code>, <code>dl</code>, <code>sticker</code>, <code>admin</code>.\n\
                 Ketik <code>{p}help</code> untuk melihat semua perintah, atau <code>/help</code> di bot untuk menu tombol interaktif."
            ),
        };
        ctx.reply_html(section).await;
        return;
    }

    // Prefer exact v1 interactive inline paginated menu via `@username_bot`, fallback to HTML text if blocked.
    let inline_q = format!(
        "user_help_command {} {} 5 {}",
        ctx.msg.id(),
        ctx.user_id,
        ctx.chat_id_signed()
    );
    if ctx.send_inline_bot_query_reply(&inline_q).await {
        return;
    }

    let help = format!(
        "<b>🤖 Riaa Userbot v2 — Daftar Perintah</b>\n\n\
         <b>📥 Copy &amp; Media (Pipelined Anti-Stuck):</b>\n\
         • <code>{p}copy &lt;link&gt;</code> — Salin konten public/restricted\n\
         • <code>{p}copyme &lt;link&gt;</code> — Salin ke Saved Messages\n\
         • <code>{p}mcopy &lt;link&gt;</code> — Salin Media Group (Pro)\n\
         • <code>{p}scopy &lt;link&gt;</code> — Salin Story (Pro)\n\
         • <code>{p}send</code> / <code>{p}sendme</code> — Salin media reply/timer\n\
         • <code>{p}cancelcopy &lt;task_id&gt;</code> — Batalkan copy\n\n\
         <b>🎙️ Voice Chat (Hybrid ntgcalls):</b>\n\
         • <code>{p}startvc</code>, <code>{p}stopvc</code>, <code>{p}vctitle</code>\n\
         • <code>{p}joinvc</code> / <code>{p}naik</code>, <code>{p}leavevc</code> / <code>{p}turun</code>, <code>{p}runyek</code>\n\n\
         <b>📢 Gcast &amp; Moderasi:</b>\n\
         • <code>{p}gcast</code>, <code>{p}addbl</code>, <code>{p}delbl</code>, <code>{p}listbl</code>\n\
         • <code>{p}ban</code>, <code>{p}unban</code>, <code>{p}mute</code>, <code>{p}unmute</code>, <code>{p}kick</code>, <code>{p}pin</code>, <code>{p}unpin</code>\n\
         • <code>{p}del</code>, <code>{p}purge</code>, <code>{p}zombies</code>, <code>{p}join</code>, <code>{p}leave</code>\n\n\
         <b>🛡️ AFK, PM Permit, Notes, Filter &amp; AutoReact:</b>\n\
         • <code>{p}afk</code>, <code>{p}unafk</code>, <code>{p}pmpermit on|off</code>, <code>{p}ok</code>, <code>{p}no</code>\n\
         • <code>{p}save</code>, <code>{p}get</code>, <code>{p}notes</code>, <code>{p}clear</code>, <code>{p}filter</code>, <code>{p}filters</code>, <code>{p}stop</code>\n\
         • <code>{p}autoreact</code>, <code>{p}delreact</code>, <code>{p}listreact</code>, <code>{p}lock</code>, <code>{p}unlock</code>, <code>{p}locks</code>\n\n\
         <b>🧰 Tools, Downloader, Media, Stiker &amp; Games:</b>\n\
         • <code>{p}dl</code>, <code>{p}pic</code>, <code>{p}vid</code>, <code>{p}song</code>, <code>{p}cilikai on|off</code>\n\
         • <code>{p}kang</code>, <code>{p}tosticker</code>, <code>{p}toimg</code>, <code>{p}tiny</code>, <code>{p}mmf</code>, <code>{p}stt</code>, <code>{p}packinfo</code>, <code>{p}q</code>\n\
         • <code>{p}togif</code>, <code>{p}tomp3</code>, <code>{p}toogg</code>, <code>{p}totext</code>, <code>{p}carbon</code>, <code>{p}rmbg</code>, <code>{p}ocr</code>, <code>{p}write</code>, <code>{p}tolink</code>\n\
         • <code>{p}logs</code>, <code>{p}logdel</code>, <code>{p}setlogs</code>, <code>{p}post</code>, <code>{p}addpost</code>, <code>{p}delpost</code>, <code>{p}listpost</code>, <code>{p}msg</code>\n\
         • <code>{p}ai</code>, <code>{p}tr</code>, <code>{p}qrgen</code>, <code>{p}qrread</code>, <code>{p}font</code>, <code>{p}hitung</code>, <code>{p}tgm</code>, <code>{p}adzan</code>\n\
         • <code>{p}price</code>, <code>{p}conv</code>, <code>{p}remind</code>, <code>{p}remindme</code>, <code>{p}sremind</code> (Pro)\n\
         • <code>{p}tagall</code>, <code>{p}canceltag</code>, <code>{p}spam</code>, <code>{p}dspam</code>, <code>{p}staff</code>, <code>{p}invite</code>, <code>{p}stats</code>, <code>{p}limit</code>, <code>{p}sg</code>\n\
         • <code>{p}suit</code>, <code>{p}uno</code>, <code>{p}asupan</code>, <code>{p}ayang</code>, <code>{p}addanim</code>, <code>{p}delanim</code>, <code>{p}listanim</code>, <code>{p}love</code>, <code>{p}dino</code>, <code>{p}santet</code>\n\
         • <code>{p}id</code>, <code>{p}whois</code>, <code>{p}addsudo</code>, <code>{p}delsudo</code>, <code>{p}listsudo</code>, <code>{p}prefix</code>, <code>{p}ping</code>, <code>{p}saran</code>"
    );
    ctx.reply_html(help).await;
}

pub async fn cmd_prefix(ctx: &CommandContext<'_>) {
    if ctx.cmd.args.is_empty() {
        let cur = escape_html(&crate::command::format_prefixes_display(
            &ctx.mgr.get_prefixes(ctx.user_id),
        ));
        ctx.reply_html(format!(
            "⚙️ Prefix aktif: <code>{cur}</code>\n\
             💡 Contoh ubah: <code>.setprefix . - ! ^</code>, emoji / emoji premium <code>.setprefix 👑 ⚡️</code>, atau <code>.setprefix none</code> (tanpa prefix)."
        ))
        .await;
        return;
    }
    let refs: Vec<&str> = ctx.cmd.args.iter().map(String::as_str).collect();
    let new_prefs = match crate::command::parse_and_validate_prefixes(&refs) {
        Ok(p) => p,
        Err(msg) => {
            ctx.reply_html(format!("⚠️ {msg}")).await;
            return;
        }
    };
    match ctx.mgr.db().set_prefixes(ctx.user_id, &new_prefs).await {
        Ok(_) => {
            ctx.mgr.set_prefixes_cache(ctx.user_id, new_prefs.clone());
            let rich_args = ctx.args_byte_offset(0).map(|b| {
                crate::plugins::tl_message_to_telegram_html(
                    ctx.msg.text(),
                    ctx.msg.fmt_entities().map(Vec::as_slice).unwrap_or(&[]),
                    b,
                )
            });
            let hint = if new_prefs.iter().any(|p| p.is_empty()) {
                "\n💡 <i>Mode non-prefix aktif — kamu bisa ketik perintah langsung (contoh: <code>ping</code>, <code>help</code>, <code>setprefix .</code>).</i>"
            } else {
                ""
            };
            if let Some(rich) = rich_args.filter(|s| crate::plugins::html_has_custom_emoji(s)) {
                // Render Premium Custom Emojis outside <code> so Telegram animates them cleanly!
                ctx.reply_html(format!("✅ Prefix diperbarui: {rich}{hint}"))
                    .await;
            } else {
                let display = escape_html(&crate::command::format_prefixes_display(&new_prefs));
                ctx.reply_html(format!("✅ Prefix diperbarui: <code>{display}</code>{hint}"))
                    .await;
            }
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Gagal simpan prefix: <code>{}</code>",
                escape_html(&e.to_string())
            ))
            .await
        }
    }
}

pub async fn cmd_id(ctx: &CommandContext<'_>) {
    let chat_id = ctx.chat_id_signed();
    let mut text = format!(
        "<b>🆔 Informasi ID</b>\n• <b>Chat ID:</b> <code>{chat_id}</code>\n• <b>Your ID:</b> <code>{}</code>\n• <b>Message ID:</b> <code>{}</code>",
        ctx.user_id,
        ctx.msg.id()
    );
    if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        if let Some(sid) = rep.sender_id() {
            text.push_str(&format!("\n• <b>Replied User ID:</b> <code>{}</code>", sid.bare_id_unchecked()));
        }
        text.push_str(&format!("\n• <b>Replied Msg ID:</b> <code>{}</code>", rep.id()));
    }
    ctx.reply_html(text).await;
}

pub async fn cmd_whois(ctx: &CommandContext<'_>) {
    let peer_opt = if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.sender().cloned()
    } else if let Some(arg) = ctx.cmd.args.first() {
        ctx.client
            .resolve_username(arg.trim_start_matches('@'))
            .await
            .ok()
            .flatten()
    } else {
        ctx.msg.sender().cloned()
    };

    let Some(Peer::User(u)) = peer_opt else {
        ctx.reply_html("⚠️ Balas ke pesan user atau berikan <code>@username</code>.")
            .await;
        return;
    };

    let uid = u.id().bare_id_unchecked();
    let full_name = u.full_name();
    let uname = u
        .username()
        .map(|s| format!("@{s}"))
        .unwrap_or_else(|| "-".to_string());
    let flags = format!(
        "{}{}",
        if u.is_bot() { "Bot" } else { "User" },
        if u.verified() { " ✓" } else { "" }
    );
    let inline_q = format!(
        "info_user {uid}|{uname}|{flags}|{}",
        full_name.replace('|', " ")
    );
    if ctx.send_inline_bot_query(&inline_q).await {
        return;
    }

    let safe_name = escape_html(&full_name);
    let safe_uname = escape_html(&uname);
    let text = format!(
        "<b>👤 User Info</b>\n\n\
         • <b>ID:</b> <code>{uid}</code>\n\
         • <b>Nama:</b> {safe_name}\n\
         • <b>Username:</b> <code>{safe_uname}</code>\n\
         • <b>Bot:</b> <code>{}</code>\n\
         • <b>Verified:</b> <code>{}</code>",
        u.is_bot(),
        u.verified()
    );
    ctx.reply_html(text).await;
}

pub async fn cmd_tagall(ctx: &CommandContext<'_>) {
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    if chat.id.kind() == PeerKind::User {
        ctx.reply_html("⚠️ Perintah <code>.tagall</code> hanya untuk grup.")
            .await;
        return;
    }
    let chat_id = ctx.chat_id_signed();
    let cancel = ctx.mgr.register_tagall(ctx.user_id, chat_id);
    let client_cancel = ctx.cancel_token();
    let note = escape_html(if ctx.cmd.args_raw.is_empty() {
        "Halo semuanya!"
    } else {
        &ctx.cmd.args_raw
    });

    let mut iter = ctx.client.iter_participants(chat);
    let mut batch = Vec::with_capacity(5);

    while let Ok(Some(part)) = iter.next().await {
        if cancel.is_cancelled() || client_cancel.is_cancelled() {
            break;
        }
        if part.user.deleted() || part.user.is_bot() {
            continue;
        }
        let uid = part.user.id().bare_id_unchecked();
        let name = escape_html(part.user.first_name().unwrap_or("User"));
        batch.push(format!("<a href=\"tg://user?id={uid}\">{name}</a>"));

        if batch.len() >= 5 {
            let text = format!("{note}\n\n{}", batch.join(" • "));
            if let Err(e) = ctx
                .client
                .send_message(chat, InputMessage::new().html(text))
                .await
            {
                if let Some(secs) = parse_flood_wait_secs(&e.to_string()) {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = client_cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(secs.min(30))) => {}
                    }
                }
            }
            batch.clear();
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = client_cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
    }

    if !batch.is_empty() && !cancel.is_cancelled() && !client_cancel.is_cancelled() {
        let text = format!("{note}\n\n{}", batch.join(" • "));
        let _ = ctx
            .client
            .send_message(chat, InputMessage::new().html(text))
            .await;
    }

    ctx.mgr.clear_tagall(ctx.user_id, chat_id);
}

pub async fn cmd_canceltag(ctx: &CommandContext<'_>) {
    let chat_id = ctx.chat_id_signed();
    if ctx.mgr.cancel_tagall(ctx.user_id, chat_id) {
        ctx.reply_html("🛑 <b>TagAll dihentikan!</b>").await;
    } else {
        ctx.reply_html("ℹ️ Tidak ada proses TagAll yang sedang berjalan di grup ini.")
            .await;
    }
}

pub async fn cmd_spam(ctx: &CommandContext<'_>, delayed: bool) {
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };

    let (delay_ms, count, text) = if delayed {
        if ctx.cmd.args.len() < 3 {
            ctx.reply_html("Usage: <code>.dspam &lt;detik&gt; &lt;jumlah&gt; &lt;teks&gt;</code>")
                .await;
            return;
        }
        let secs: f64 = ctx.cmd.args[0].parse::<f64>().unwrap_or(1.0).clamp(0.5, 60.0);
        let cnt: usize = ctx.cmd.args[1].parse().unwrap_or(1).min(50);
        ((secs * 1000.0) as u64, cnt, ctx.cmd.args[2..].join(" "))
    } else {
        if ctx.cmd.args.len() < 2 {
            ctx.reply_html("Usage: <code>.spam &lt;jumlah&gt; &lt;teks&gt;</code>")
                .await;
            return;
        }
        let cnt: usize = ctx.cmd.args[0].parse().unwrap_or(1).min(30);
        (350u64, cnt, ctx.cmd.args[1..].join(" "))
    };

    let cancel = ctx.cancel_token();
    let _ = ctx.msg.delete().await;
    for _ in 0..count {
        if cancel.is_cancelled() {
            break;
        }
        if let Err(e) = ctx
            .client
            .send_message(chat, InputMessage::new().text(&text))
            .await
        {
            if let Some(secs) = parse_flood_wait_secs(&e.to_string()) {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(secs.min(30))) => {}
                }
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
        }
    }
}

/// `.tr <lang> <text or reply>` — Lightweight async Google Translate via shared reqwest pool.
pub async fn cmd_translate(ctx: &CommandContext<'_>) {
    let lang = ctx
        .cmd
        .args
        .first()
        .map(|s| s.as_str())
        .unwrap_or("id");
    let source_text = if ctx.cmd.args.len() > 1 {
        ctx.cmd.args[1..].join(" ")
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("Usage: <code>.tr id hello world</code> atau balas ke pesan.")
            .await;
        return;
    };

    let client = ctx.mgr.http();
    let res = client
        .get("https://translate.googleapis.com/translate_a/single")
        .query(&[
            ("client", "gtx"),
            ("sl", "auto"),
            ("tl", lang),
            ("dt", "t"),
            ("q", source_text.as_str()),
        ])
        .timeout(Duration::from_secs(10))
        .send()
        .await;

    let Ok(resp) = res else {
        ctx.reply_html("❌ Gagal menghubungi layanan Google Translate.")
            .await;
        return;
    };
    let Ok(val) = resp.json::<serde_json::Value>().await else {
        ctx.reply_html("❌ Respons terjemahan tidak valid.").await;
        return;
    };

    let translated: String = val
        .get(0)
        .and_then(|arr| arr.as_array())
        .map(|chunks| {
            chunks
                .iter()
                .filter_map(|c| c.get(0).and_then(|s| s.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();

    if translated.is_empty() {
        ctx.reply_html("⚠️ Tidak ada hasil terjemahan.").await;
    } else {
        ctx.reply_html(format!(
            "🌐 <b>Terjemahan ({}):</b>\n{}",
            escape_html(lang),
            escape_html(&translated)
        ))
        .await;
    }
}

pub async fn cmd_saran(ctx: &CommandContext<'_>) {
    if ctx.cmd.args_raw.is_empty() {
        ctx.reply_html("Usage: <code>.saran isi saran Anda</code>").await;
        return;
    }
    match ctx
        .mgr
        .db()
        .add_suggestion(&ctx.cmd.args_raw, Some(ctx.user_id), "Userbot", None)
        .await
    {
        Ok(ticket) => {
            ctx.reply_html(format!(
                "✅ Saran terkirim dengan nomor tiket <b>#{ticket}</b>."
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal kirim saran: <code>{e}</code>")).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v1_custom_emoji_tags_and_plain_fallback() {
        assert_eq!(
            parse_custom_emoji_tag(DEFAULT_EMOJI_PONG, "🏓"),
            ("🏓".to_string(), Some(5269563867305879894))
        );
        assert_eq!(
            parse_custom_emoji_tag("⚡", "🏓"),
            ("⚡".to_string(), None)
        );
    }

    #[test]
    fn builds_v1_premium_ping_entities_with_exact_utf16_offsets() {
        let (text, entities) = build_premium_ping_message(
            DEFAULT_EMOJI_PONG,
            DEFAULT_EMOJI_UPTIME,
            DEFAULT_EMOJI_MENTION,
            "12.345ms",
            "1h:2m:3s",
            1784606556,
            "Cilik Owner",
        );
        assert!(text.contains("🏓 Pong: 12.345ms\n"));
        assert!(text.contains("⏰ Uptime: 1h:2m:3s\n"));
        assert!(text.contains("👑 Owner: Cilik Owner"));

        // 3 custom emojis + 3 bold + 2 code + 1 mention = 9 entities
        assert_eq!(entities.len(), 9);
        assert!(matches!(
            entities[0],
            tl::enums::MessageEntity::CustomEmoji(tl::types::MessageEntityCustomEmoji {
                offset: 0,
                length: 2,
                document_id: 5269563867305879894,
            })
        ));
    }
}

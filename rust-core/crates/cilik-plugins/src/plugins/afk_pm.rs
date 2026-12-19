use crate::manager::ClientManager;
use crate::plugins::notes_filters::{apply_note_placeholders, extract_note_buttons};
use crate::plugins::{
    escape_html, html_has_custom_emoji, send_html_to_peer, tl_message_to_telegram_html,
    CommandContext,
};
use chrono::Utc;
use cilik_db::NoteEntry;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::Client;
use grammers_session::types::PeerKind;
use grammers_tl_types as tl;
use std::time::Duration;

const AFK_REPLY_COOLDOWN: Duration = Duration::from_secs(8);
pub const MAX_PM_WARNS: u32 = 5;

pub async fn cmd_afk(ctx: &CommandContext<'_>) {
    let reason = if ctx.cmd.args_raw.is_empty() {
        "Tidak ada alasan".to_string()
    } else {
        ctx.cmd.args_raw.clone()
    };
    match ctx.mgr.db().set_afk(ctx.user_id, &reason).await {
        Ok(_) => {
            ctx.mgr.hot_cache().set_afk(
                ctx.user_id,
                Some(cilik_db::AfkState {
                    since_ts: Utc::now().timestamp(),
                    reason: reason.clone(),
                }),
            );
            let safe_reason = escape_html(&reason);
            ctx.edit_or_reply_html(format!(
                "💤 <b>AFK Aktif!</b>\n<b>Alasan:</b> <code>{safe_reason}</code>"
            ))
            .await
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Gagal set AFK: <code>{}</code>",
                escape_html(&e.to_string())
            ))
            .await
        }
    }
}

pub async fn cmd_unafk(ctx: &CommandContext<'_>) {
    ctx.mgr.hot_cache().set_afk(ctx.user_id, None);
    let _ = ctx.mgr.db().clear_afk(ctx.user_id).await;
    ctx.edit_or_reply_html("👋 <b>AFK dinonaktifkan.</b> Selamat datang kembali!")
        .await;
}

pub async fn cmd_pmpermit(ctx: &CommandContext<'_>) {
    let arg = ctx
        .cmd
        .args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match arg.as_str() {
        "on" | "1" | "true" => {
            ctx.mgr.hot_cache().set_pmpermit_enabled(ctx.user_id, true);
            let _ = ctx.mgr.db().set_pmpermit_enabled(ctx.user_id, true).await;
            ctx.reply_html("🛡️ <b>PM Permit AKTIF!</b> Pesan pribadi tak dikenal akan diperingatkan.")
                .await;
        }
        "off" | "0" | "false" => {
            ctx.mgr.hot_cache().set_pmpermit_enabled(ctx.user_id, false);
            let _ = ctx.mgr.db().set_pmpermit_enabled(ctx.user_id, false).await;
            ctx.reply_html("🔓 <b>PM Permit NONAKTIF.</b>").await;
        }
        _ => {
            let cur = ctx.mgr.hot_cache().is_pmpermit_enabled(ctx.user_id);
            ctx.reply_html(format!(
                "🛡️ Status PM Permit: <b>{}</b>\n\
                 • Aktifkan/Matikan: <code>.pmpermit on</code> / <code>.pmpermit off</code>\n\
                 • Atur teks (dukung emoji premium): <code>.setpmpermit &lt;teks&gt;</code> atau balas pesan\n\
                 • Lihat pesan saat ini: <code>.getpmpermit</code>\n\
                 • Media &amp; tombol: Bot PM → <code>/setting</code> → <b>PmPermit</b>.",
                if cur { "AKTIF" } else { "NONAKTIF" }
            ))
            .await;
        }
    }
}

/// Set custom PM Permit message directly from userbot (`.setpmpermit <teks>`, reply, or `.setpmpermit reset`),
/// preserving Telegram Premium Custom Emojis, formatting, and `[Label](buttonurl:...)`.
pub async fn cmd_setpmpermit(ctx: &CommandContext<'_>) {
    if ctx
        .cmd
        .args
        .first()
        .map(|s| s.eq_ignore_ascii_case("reset") || s.eq_ignore_ascii_case("default"))
        .unwrap_or(false)
        && ctx.cmd.args.len() == 1
    {
        let _ = ctx.mgr.db().reset_pmpermit_entry(ctx.user_id).await;
        ctx.reply_html("🔄 Pesan PM Permit dikembalikan ke pengaturan default.")
            .await;
        return;
    }

    let raw_content = if !ctx.cmd.args.is_empty() {
        if let Some(byte_start) = ctx.args_byte_offset(0) {
            tl_message_to_telegram_html(
                ctx.msg.text(),
                ctx.msg.fmt_entities().map(Vec::as_slice).unwrap_or(&[]),
                byte_start,
            )
        } else {
            ctx.cmd.args_raw.trim().to_string()
        }
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        tl_message_to_telegram_html(rep.text(), rep.fmt_entities().map(Vec::as_slice).unwrap_or(&[]), 0)
    } else {
        ctx.reply_html(
            "Usage: <code>.setpmpermit &lt;teks&gt;</code> (atau balas ke pesan, atau <code>.setpmpermit reset</code>).\n\
             💡 Mendukung <b>emoji premium</b>, format teks, variabel <code>{name}</code>/<code>{mention}</code>/<code>{warn}</code>, dan tombol <code>[Label](buttonurl:...)</code>.",
        )
        .await;
        return;
    };

    if raw_content.trim().is_empty() {
        ctx.reply_html("⚠️ Isi pesan PM Permit tidak boleh kosong.")
            .await;
        return;
    }

    let (body, buttons) = extract_note_buttons(&raw_content);
    let entry = NoteEntry {
        content: if body.is_empty() && !buttons.is_empty() {
            "🛡️ <b>PM Security</b> — Mohon tunggu persetujuan pemilik akun.".to_string()
        } else {
            body
        },
        buttons,
        media_type: None,
        file_id: None,
    };

    match ctx.mgr.db().set_pmpermit_entry(ctx.user_id, &entry).await {
        Ok(_) => {
            let btn_info = if entry.has_buttons() {
                format!(" ({} tombol)", entry.buttons.len())
            } else {
                String::new()
            };
            ctx.reply_html(format!(
                "✅ Pesan PM Permit berhasil disimpan! (<i>{}</i>{btn_info})\n\n<b>Preview:</b>\n{}",
                entry.type_label(),
                entry.content
            ))
            .await;
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Gagal menyimpan PM Permit: <code>{}</code>",
                escape_html(&e.to_string())
            ))
            .await;
        }
    }
}

/// Show current custom PM Permit message rendered with Premium Custom Emojis.
pub async fn cmd_getpmpermit(ctx: &CommandContext<'_>) {
    match ctx.mgr.db().get_pmpermit_entry(ctx.user_id).await {
        Ok(Some(entry)) if !entry.content.trim().is_empty() => {
            let mut msg_html = format!("🛡️ <b>Pesan PM Permit saat ini:</b>\n\n{}", entry.content);
            if !entry.buttons.is_empty() {
                msg_html.push_str(&format!(
                    "\n\n<i>({} tombol tersimpan)</i>",
                    entry.buttons.len()
                ));
            }
            ctx.reply_html(msg_html).await;
        }
        _ => {
            ctx.reply_html(
                "ℹ️ Belum ada pesan PM Permit kustom (masih menggunakan pesan default).\n\
                 Gunakan <code>.setpmpermit &lt;teks&gt;</code> atau balas pesan untuk mengatur.",
            )
            .await;
        }
    }
}

pub async fn cmd_approve(ctx: &CommandContext<'_>, approve: bool) {
    if ctx.msg.peer_id().kind() != PeerKind::User {
        ctx.reply_html("⚠️ Gunakan perintah ini di chat pribadi (PM) pengguna target.")
            .await;
        return;
    }
    let peer_uid = ctx.msg.peer_id().bare_id_unchecked();
    if approve {
        ctx.mgr.hot_cache().set_pm_approved(ctx.user_id, peer_uid, true);
        let _ = ctx.mgr.db().approve_pm_user(ctx.user_id, peer_uid).await;
        ctx.mgr.reset_pm_warns(ctx.user_id, peer_uid);

        // Clean up ALL previous PM Permit warning messages in this PM chat!
        if let Some(peer_ref) = ctx.current_peer_ref().await {
            let mut ids_to_delete = ctx.mgr.take_pm_warn_msgs(ctx.user_id, peer_uid);
            // Also scan recent outgoing bot-inline / PM Security messages so cleanup still works even after a VPS restart!
            let bot_uid = ctx
                .mgr
                .get_cached_inline_bot(ctx.user_id)
                .map(|b| b.id.bare_id_unchecked());
            let mut iter = ctx.client.iter_messages(peer_ref).limit(25);
            while let Ok(Some(m)) = iter.next().await {
                if !m.outgoing() || m.id() == ctx.msg.id() {
                    continue;
                }
                let is_via_our_bot = m.via_bot_id().is_some_and(|vb| {
                    bot_uid.map(|bid| vb == bid).unwrap_or(true)
                });
                let looks_like_pm_warn =
                    m.text().contains("PM Security") || m.text().contains("Peringatan ");
                if (is_via_our_bot || looks_like_pm_warn) && !ids_to_delete.contains(&m.id()) {
                    ids_to_delete.push(m.id());
                }
            }
            if !ids_to_delete.is_empty() {
                let _ = ctx.client.delete_messages(peer_ref, &ids_to_delete).await;
            }
        }

        ctx.edit_or_reply_html(format!(
            "✅ User <code>{peer_uid}</code> disetujui untuk mengirim PM."
        ))
        .await;
    } else {
        ctx.mgr.hot_cache().set_pm_approved(ctx.user_id, peer_uid, false);
        let _ = ctx.mgr.db().disapprove_pm_user(ctx.user_id, peer_uid).await;
        ctx.edit_or_reply_html(format!(
            "🚫 Persetujuan PM user <code>{peer_uid}</code> dicabut."
        ))
        .await;
    }
}

/// Passive incoming message handler for AFK auto-reply & PM Permit guard.
pub async fn handle_incoming_afk_and_pm(
    mgr: &ClientManager,
    client: &Client,
    owner_uid: i64,
    msg: &Message,
) {
    let is_private = msg.peer_id().kind() == PeerKind::User;
    let peer_key = msg.peer_id().bare_id_unchecked();

    // 1. AFK Auto-Reply when mentioned or messaged in PM (zero MongoDB hits + 8s cooldown!)
    if msg.mentioned() || is_private {
        if let Some(afk) = mgr.hot_cache().get_afk(owner_uid) {
            if mgr.check_and_set_cooldown(owner_uid, peer_key, "afk", AFK_REPLY_COOLDOWN) {
                let elapsed = (Utc::now().timestamp() - afk.since_ts).max(0);
                let mins = elapsed / 60;
                let hrs = mins / 60;
                let dur_str = if hrs > 0 {
                    format!("{hrs} jam {} menit", mins % 60)
                } else {
                    format!("{mins} menit")
                };
                let safe_reason = escape_html(&afk.reason);
                let _ = msg
                    .reply(InputMessage::new().html(format!(
                        "💤 <b>Saya sedang AFK</b> (sejak <code>{dur_str}</code> lalu)\n<b>Alasan:</b> <code>{safe_reason}</code>"
                    )))
                    .await;
            }
        }
    }

    // 2. PM Permit Guard for unapproved private messages (counts EVERY message 1/5 → 5/5 + auto-block + cleanup on `.ok`!)
    if is_private && mgr.hot_cache().is_pmpermit_enabled(owner_uid) {
        let sender_uid = msg.peer_id().bare_id_unchecked();
        let own_bot_uid = mgr
            .config()
            .bot_token
            .split(':')
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        if sender_uid == owner_uid
            || sender_uid == 777000
            || (own_bot_uid > 0 && sender_uid == own_bot_uid)
            || mgr.is_known_bot(sender_uid)
            || mgr.config().is_admin(sender_uid)
            || mgr.hot_cache().is_pm_approved_cached(owner_uid, sender_uid)
        {
            return;
        }

        // Ignore ALL bots & Telegram support accounts in PM (check both `msg.sender()` and `msg.peer()`!)
        let known_user = match msg.sender() {
            Some(Peer::User(u)) => Some(u),
            _ => match msg.peer() {
                Some(Peer::User(u)) => Some(u),
                _ => None,
            },
        };
        if let Some(u) = known_user {
            if u.is_bot() || u.support() {
                mgr.mark_known_bot(sender_uid);
                return;
            }
        }

        let peer_ref_opt = msg.peer_ref().await.ok().flatten();
        let mut resolved_name_uname: Option<(String, String)> = None;

        // If `UpdateShortMessage` omitted the User entity, resolve it via `users.getUsers` so bots NEVER slip through!
        if known_user.is_none() {
            if let Some(peer_ref) = peer_ref_opt {
                if let Ok(users) = client
                    .invoke(&tl::functions::users::GetUsers {
                        id: vec![peer_ref.into()],
                    })
                    .await
                {
                    if let Some(tl::enums::User::User(u)) = users.into_iter().next() {
                        if u.bot || u.support {
                            mgr.mark_known_bot(sender_uid);
                            return;
                        }
                        let mut full = u.first_name.unwrap_or_default();
                        if let Some(last) = u.last_name {
                            if !last.is_empty() {
                                if !full.is_empty() {
                                    full.push(' ');
                                }
                                full.push_str(&last);
                            }
                        }
                        let uname = u.username.unwrap_or_else(|| "-".to_string());
                        resolved_name_uname = Some((
                            if full.is_empty() {
                                "User".to_string()
                            } else {
                                full.replace('|', " ")
                            },
                            uname.replace('|', ""),
                        ));
                    }
                }
            }
        }

        // Lazy fallback check to MongoDB once per unseen PM peer
        if mgr
            .db()
            .is_pm_approved(owner_uid, sender_uid)
            .await
            .unwrap_or(false)
        {
            mgr.hot_cache().set_pm_approved(owner_uid, sender_uid, true);
            return;
        }

        if let Some(peer_ref) = peer_ref_opt {
            mgr.cache_inline_peer(owner_uid, sender_uid, peer_ref);
        }

        let warns = mgr.increment_pm_warns(owner_uid, sender_uid);

        // Delete previous PM Permit warning before sending the updated count (clean chat, exact v1 behavior!)
        if let Some(peer_ref) = peer_ref_opt {
            let old_ids = mgr.take_pm_warn_msgs(owner_uid, sender_uid);
            if !old_ids.is_empty() {
                let _ = client.delete_messages(peer_ref, &old_ids).await;
            }
        }

        if warns >= MAX_PM_WARNS {
            let _ = msg
                .reply(InputMessage::new().html(format!(
                    "🚫 <b>Batas peringatan PM Security tercapai ({warns}/{MAX_PM_WARNS}).</b> Anda telah diblokir otomatis."
                )))
                .await;
            if let Some(peer_ref) = peer_ref_opt {
                let _ = client
                    .invoke(&tl::functions::contacts::Block {
                        my_stories_from: false,
                        id: peer_ref.into(),
                    })
                    .await;
            }
            mgr.reset_pm_warns(owner_uid, sender_uid);
            return;
        }

        let (peer_name, peer_uname) = if let Some(u) = known_user {
            (
                u.full_name().replace('|', " "),
                u.username().unwrap_or("-").replace('|', ""),
            )
        } else if let Some(pair) = resolved_name_uname {
            pair
        } else {
            ("User".to_string(), "-".to_string())
        };

        let pm_entry = mgr
            .db()
            .get_pmpermit_entry(owner_uid)
            .await
            .ok()
            .flatten();

        // If custom PM Permit uses Premium Custom Emojis without buttons/Bot-API media,
        // send directly via Userbot MTProto so animated Premium Custom Emojis render natively!
        let prefer_direct_custom_emoji = pm_entry.as_ref().is_some_and(|e| {
            !e.has_buttons() && !e.has_media() && html_has_custom_emoji(&e.content)
        });

        if !prefer_direct_custom_emoji {
            let inline_q = format!(
                "pmpermit {owner_uid}|{warns}|{MAX_PM_WARNS}|{sender_uid}|{peer_uname}|{peer_name}"
            );

            let sent_inline_id = if let Some(peer_ref) = peer_ref_opt {
                crate::plugins::send_inline_to_peer_returning_id(
                    mgr,
                    client,
                    owner_uid,
                    peer_ref,
                    &inline_q,
                    Some(msg.id()),
                )
                .await
            } else {
                None
            };

            if let Some(mid) = sent_inline_id {
                if mid > 0 {
                    mgr.record_pm_warn_msg(owner_uid, sender_uid, mid);
                }
                return;
            }
        }

        // Direct Userbot MTProto delivery (supports Premium Custom Emojis + placeholders + fallback if inline unavailable)
        let me_name = client
            .get_me()
            .await
            .map(|m| m.full_name())
            .unwrap_or_else(|_| "Owner".to_string());
        let custom_text = pm_entry
            .map(|e| e.content)
            .filter(|s| !s.trim().is_empty());

        let fallback_html = if let Some(tpl) = custom_text {
            let mut rendered =
                apply_note_placeholders(&tpl, &me_name, &peer_name, &peer_uname, sender_uid)
                    .replace("{warn}", &format!("{warns}/{MAX_PM_WARNS}"))
                    .replace("{warns}", &format!("{warns}/{MAX_PM_WARNS}"));
            if !tpl.contains("{warn}") && !tpl.contains("{warns}") {
                rendered.push_str(&format!("\n\n<i>Peringatan {warns}/{MAX_PM_WARNS}</i>"));
            }
            rendered
        } else {
            format!(
                "🛡️ <b>PM Security</b> (Peringatan <code>{warns}/{MAX_PM_WARNS}</code>)\n\n\
                 Halo {}, mohon tunggu persetujuan pemilik akun dan jangan spam.",
                escape_html(&peer_name)
            )
        };

        let sent_msg = if let Some(peer_ref) = peer_ref_opt {
            send_html_to_peer(client, peer_ref, &fallback_html, Some(msg.id())).await
        } else {
            match msg
                .reply(crate::plugins::input_message_from_html(&fallback_html))
                .await
            {
                Ok(m) => Some(m),
                Err(_) => msg.reply(InputMessage::new().text(&fallback_html)).await.ok(),
            }
        };
        if let Some(m) = sent_msg {
            mgr.record_pm_warn_msg(owner_uid, sender_uid, m.id());
        }
    }
}

// ==================== RIA PM WELCOME (`pmwlcm` / `setpmwlcm`) ====================

/// Toggle once-per-day PM welcome message (`!pmwlcm on/off`, Pro tier).
pub async fn cmd_pmwlcm(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }
    let arg = ctx
        .cmd
        .args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match arg.as_str() {
        "on" | "1" | "true" => {
            ctx.mgr.hot_cache().set_pm_welcome_enabled(ctx.user_id, true);
            let _ = ctx.mgr.db().set_pm_welcome_enabled(ctx.user_id, true).await;
            let _ = ctx.mgr.db().clear_pm_welcome_daily_for_user(ctx.user_id).await;
            ctx.reply_html("Success! PM Welcome <b>ON</b>").await;
        }
        "reset" => {
            let _ = ctx.mgr.db().clear_pm_welcome_daily_for_user(ctx.user_id).await;
            ctx.reply_html("Success! PM Welcome daily list <b>RESET</b>").await;
        }
        "off" | "0" | "false" => {
            ctx.mgr.hot_cache().set_pm_welcome_enabled(ctx.user_id, false);
            let _ = ctx.mgr.db().set_pm_welcome_enabled(ctx.user_id, false).await;
            ctx.reply_html("Success! PM Welcome <b>OFF</b>").await;
        }
        _ => {
            let pfx = if ctx.cmd.prefix.is_empty() {
                "!"
            } else {
                ctx.cmd.prefix.as_str()
            };
            ctx.reply_html(format!(
                "Usage: <code>{}pmwlcm</code> on/off",
                escape_html(pfx)
            ))
            .await;
        }
    }
}

/// Set PM welcome message (`!setpmwlcm <text>` or reply to text/media, Pro tier).
pub async fn cmd_setpmwlcm(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }
    if let Ok(Some(replied)) = ctx.msg.get_reply().await {
        if replied.media().is_none() && !replied.text().trim().is_empty() {
            let html = tl_message_to_telegram_html(
                replied.text(),
                replied.fmt_entities().map(Vec::as_slice).unwrap_or(&[]),
                0,
            );
            let _ = ctx
                .mgr
                .db()
                .set_pm_welcome_text(ctx.user_id, &html)
                .await;
            ctx.reply_html("WELCOME_MESSAGE has been successfully set!")
                .await;
            return;
        }
        // Media reply -> copy into Saved Messages ("me") and store message ID (exact Ria behavior!)
        if let (Some(src_peer), Ok(me)) = (ctx.current_peer_ref().await, ctx.client.get_me().await) {
            if let Ok(Some(me_ref)) = me.to_ref().await {
                let fwd = tl::functions::messages::ForwardMessages {
                    silent: true,
                    background: false,
                    with_my_score: false,
                    drop_author: true,
                    drop_media_captions: false,
                    noforwards: false,
                    allow_paid_floodskip: false,
                    from_ephemeral: false,
                    from_peer: src_peer.into(),
                    id: vec![replied.id()],
                    random_id: vec![rand::random::<i64>()],
                    to_peer: me_ref.into(),
                    top_msg_id: None,
                    reply_to: None,
                    schedule_date: None,
                    send_as: None,
                    quick_reply_shortcut: None,
                    effect: None,
                    video_timestamp: None,
                    allow_paid_stars: None,
                    suggested_post: None,
                    schedule_repeat_period: None,
                };
                if let Ok(updates) = ctx.client.invoke(&fwd).await {
                    if let Some(saved_id) = crate::plugins::extract_sent_msg_id_from_updates(&updates) {
                        if saved_id > 0 {
                            let _ = ctx
                                .mgr
                                .db()
                                .set_pm_welcome_saved_msg(ctx.user_id, saved_id)
                                .await;
                            ctx.reply_html("WELCOME_MESSAGE has been successfully set!")
                                .await;
                            return;
                        }
                    }
                }
            }
        }
        // Fallback: save caption/text if media copy failed
        if !replied.text().trim().is_empty() {
            let html = tl_message_to_telegram_html(
                replied.text(),
                replied.fmt_entities().map(Vec::as_slice).unwrap_or(&[]),
                0,
            );
            let _ = ctx
                .mgr
                .db()
                .set_pm_welcome_text(ctx.user_id, &html)
                .await;
            ctx.reply_html("WELCOME_MESSAGE has been successfully set!")
                .await;
            return;
        }
        ctx.reply_html("❌ Gagal menyimpan media pesan sambutan.").await;
        return;
    }

    if ctx.cmd.args_raw.trim().is_empty() {
        let pfx = if ctx.cmd.prefix.is_empty() {
            "!"
        } else {
            ctx.cmd.prefix.as_str()
        };
        ctx.reply_html(format!(
            "Usage: <code>{}setpmwlcm</code> {{text/reply}}",
            escape_html(pfx)
        ))
        .await;
        return;
    }

    let html = if let Some(byte_start) = ctx.args_byte_offset(0) {
        tl_message_to_telegram_html(
            ctx.msg.text(),
            ctx.msg.fmt_entities().map(Vec::as_slice).unwrap_or(&[]),
            byte_start,
        )
    } else {
        ctx.cmd.args_raw.trim().to_string()
    };
    let _ = ctx
        .mgr
        .db()
        .set_pm_welcome_text(ctx.user_id, &html)
        .await;
    ctx.reply_html("WELCOME_MESSAGE has been successfully set!")
        .await;
}

/// Resolve a PM sender's `PeerRef` + `(full_name, username)` while strictly blocking ALL bots & Telegram service accounts.
/// Handles `UpdateShortMessage` after fresh boot when grammers' `MemorySession` does not yet have the peer's `access_hash`
/// by falling back to the 25 most recent dialogs (`iter_dialogs`) before verifying `bot`/`support`.
/// Fail-closed: returns `None` if sender is a bot, support account, or cannot be verified as a human user.
pub(crate) async fn resolve_pm_peer_and_user(
    mgr: &ClientManager,
    client: &Client,
    msg: &Message,
    sender_uid: i64,
) -> Option<(grammers_session::types::PeerRef, String, Option<String>)> {
    let known_user = match msg.sender() {
        Some(Peer::User(u)) => Some(u),
        _ => match msg.peer() {
            Some(Peer::User(u)) => Some(u),
            _ => None,
        },
    };

    let mut peer_ref_opt = msg.peer_ref().await.ok().flatten();

    if let Some(u) = known_user {
        if u.is_bot() || u.support() {
            mgr.mark_known_bot(sender_uid);
            return None;
        }
        if peer_ref_opt.is_none() {
            peer_ref_opt = u.to_ref().await.ok().flatten();
        }
        if let Some(pr) = peer_ref_opt {
            return Some((pr, u.full_name(), u.username().map(String::from)));
        }
    }

    // `UpdateShortMessage` on a fresh MemorySession often lacks the peer's `access_hash` & User entity.
    // Scan the latest 40 dialogs (1 lightweight RPC) to resolve PeerRef AND verify human vs bot!
    if peer_ref_opt.is_none() {
        let mut dialogs = client.iter_dialogs().limit(40);
        while let Ok(Some(dialog)) = dialogs.next().await {
            if let Peer::User(u) = dialog.peer() {
                if u.id().bare_id_unchecked() == sender_uid {
                    if u.is_bot() || u.support() {
                        mgr.mark_known_bot(sender_uid);
                        return None;
                    }
                    if let Ok(Some(pr)) = u.to_ref().await {
                        return Some((pr, u.full_name(), u.username().map(String::from)));
                    }
                    break;
                }
            }
        }
        peer_ref_opt = msg.peer_ref().await.ok().flatten();
    }

    let peer_ref = peer_ref_opt?;

    // Verify via `users.getUsers` (fail-closed if RPC fails or sender is a bot/support account)
    let users = client
        .invoke(&tl::functions::users::GetUsers {
            id: vec![peer_ref.into()],
        })
        .await
        .ok()?;
    let Some(tl::enums::User::User(u)) = users.into_iter().next() else {
        return None;
    };
    if u.bot || u.support {
        mgr.mark_known_bot(sender_uid);
        return None;
    }
    let full = match (u.first_name.as_deref(), u.last_name.as_deref()) {
        (Some(f), Some(l)) if !l.is_empty() => format!("{f} {l}"),
        (Some(f), _) if !f.is_empty() => f.to_string(),
        _ => "User".to_string(),
    };
    Some((peer_ref, full, u.username))
}

/// Format Ria PM Welcome placeholders (`{name}`, `{username}`, `{mention}`, `{id}`)
/// and convert Markdown emphasis (`**bold**`, `__italic__`, `` `code` ``, etc.) into Telegram HTML.
pub fn format_pm_welcome_text(
    template: &str,
    first_name: &str,
    username: Option<&str>,
    user_id: i64,
) -> String {
    let safe_name = escape_html(if first_name.trim().is_empty() {
        "User"
    } else {
        first_name.trim()
    });
    let mention = format!("<a href=\"tg://user?id={user_id}\">{safe_name}</a>");
    let uname_disp = match username.filter(|u| !u.trim().is_empty()) {
        Some(u) => format!("@{}", escape_html(u.trim().trim_start_matches('@'))),
        None => "None".to_string(),
    };
    let normalized_emoji = crate::plugins::normalize_custom_emoji_tags(template);
    let normalized = crate::plugins::markdown_to_telegram_html(&normalized_emoji);
    normalized
        .replace("{name}", &safe_name)
        .replace("{username}", &uname_disp)
        .replace("{mention}", &mention)
        .replace("{id}", &user_id.to_string())
}

/// Passive incoming private-message listener for Ria's once-per-day PM Welcome (`pmwlcm`).
pub async fn handle_incoming_pm_welcome(
    mgr: &ClientManager,
    client: &Client,
    owner_uid: i64,
    msg: &Message,
) {
    if msg.peer_id().kind() != PeerKind::User || msg.via_bot_id().is_some() {
        return;
    }
    if !mgr.hot_cache().is_pm_welcome_enabled(owner_uid) {
        return;
    }
    let sender_uid = msg.peer_id().bare_id_unchecked();
    let own_bot_uid = mgr
        .config()
        .bot_token
        .split(':')
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    if sender_uid <= 0
        || sender_uid == owner_uid
        || sender_uid == 777_000
        || (own_bot_uid > 0 && sender_uid == own_bot_uid)
        || mgr.is_known_bot(sender_uid)
    {
        return;
    }
    if mgr
        .db()
        .has_received_pm_welcome_today(owner_uid, sender_uid)
        .await
        .unwrap_or(false)
    {
        return;
    }

    let Some((dest_ref, resolved_fname, resolved_uname)) =
        resolve_pm_peer_and_user(mgr, client, msg, sender_uid).await
    else {
        return;
    };

    let content = match mgr.db().get_pm_welcome_content(owner_uid).await {
        Ok(c) => c,
        Err(_) => return,
    };

    let mut sent_ok = false;
    match content {
        cilik_db::PmWelcomeContent::Text(tpl) => {
            let rendered = format_pm_welcome_text(
                &tpl,
                &resolved_fname,
                resolved_uname.as_deref(),
                sender_uid,
            );
            if send_html_to_peer(client, dest_ref, &rendered, Some(msg.id()))
                .await
                .is_some()
            {
                sent_ok = true;
            } else {
                tracing::warn!(owner_uid, sender_uid, "pmwlcm text reply failed");
            }
        }
        cilik_db::PmWelcomeContent::SavedMessageId(saved_id) => {
            if let Ok(me) = client.get_me().await {
                if let Ok(Some(me_ref)) = me.to_ref().await {
                    let fwd = tl::functions::messages::ForwardMessages {
                        silent: false,
                        background: false,
                        with_my_score: false,
                        drop_author: true,
                        drop_media_captions: false,
                        noforwards: false,
                        allow_paid_floodskip: false,
                        from_ephemeral: false,
                        from_peer: me_ref.into(),
                        id: vec![saved_id],
                        random_id: vec![rand::random::<i64>()],
                        to_peer: dest_ref.into(),
                        top_msg_id: None,
                        reply_to: None,
                        schedule_date: None,
                        send_as: None,
                        quick_reply_shortcut: None,
                        effect: None,
                        video_timestamp: None,
                        allow_paid_stars: None,
                        suggested_post: None,
                        schedule_repeat_period: None,
                    };
                    match client.invoke(&fwd).await {
                        Ok(_) => sent_ok = true,
                        Err(err) => {
                            tracing::warn!(
                                owner_uid,
                                sender_uid,
                                saved_id,
                                "pmwlcm media copy failed: {err}"
                            );
                        }
                    }
                }
            }
        }
    }

    // Only mark as sent today if the welcome message actually succeeded!
    if sent_ok {
        let _ = mgr
            .db()
            .mark_pm_welcome_sent_today(owner_uid, sender_uid)
            .await;
    }
}

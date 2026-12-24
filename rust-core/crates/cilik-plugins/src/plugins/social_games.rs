use crate::manager::ClientManager;
use crate::plugins::{escape_html, parse_flood_wait_secs, peer_id_to_bot_api_id, CommandContext};
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::Client;
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use grammers_tl_types as tl;
use rand::Rng;
use std::time::Duration;

// ==================== LOGGER & LOGDEL (logs.py) ====================

pub async fn cmd_logs(ctx: &CommandContext<'_>) {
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
        "on" | "off" => {
            ctx.mgr.hot_cache().set_logs_enabled(ctx.user_id, arg == "on");
            let _ = ctx.mgr.db().set_user_logs(ctx.user_id, &arg).await;
            let icon = if arg == "on" { "✅" } else { "❌" };
            ctx.reply_html(format!("{icon} <b>TagMention Logger:</b> <code>{arg}</code>"))
                .await;
        }
        _ => ctx.reply_html("Usage: <code>.logs on</code> atau <code>.logs off</code>").await,
    }
}

pub async fn cmd_logdel(ctx: &CommandContext<'_>) {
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
        "on" | "off" => {
            ctx.mgr.hot_cache().set_spy_enabled(ctx.user_id, arg == "on");
            let _ = ctx.mgr.db().set_spy_mode(ctx.user_id, &arg).await;
            let icon = if arg == "on" { "✅" } else { "❌" };
            ctx.reply_html(format!("{icon} <b>LogDeleted / TTL Spy:</b> <code>{arg}</code>"))
                .await;
        }
        _ => ctx.reply_html("Usage: <code>.logdel on</code> atau <code>.logdel off</code>").await,
    }
}

pub async fn cmd_setlogs(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }
    let chat_id = ctx
        .cmd
        .args
        .first()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| ctx.chat_id_signed());
    match ctx.mgr.db().set_chat_logs(ctx.user_id, chat_id).await {
        Ok(_) => {
            ctx.reply_html(format!(
                "✅ <b>Grup Logs berhasil diset:</b> <code>{chat_id}</code>"
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal set logs: <code>{e}</code>")).await,
    }
}

async fn resolve_log_destination(mgr: &ClientManager, client: &Client, owner_uid: i64) -> PeerRef {
    if let Ok(Some(target_chat_id)) = mgr.db().get_chat_logs(owner_uid).await {
        let mut dialogs = client.iter_dialogs();
        while let Ok(Some(d)) = dialogs.next().await {
            if peer_id_to_bot_api_id(d.peer().id()) == target_chat_id {
                if let Ok(Some(pref)) = d.peer().to_ref().await {
                    return pref;
                }
            }
        }
    }
    PeerRef {
        id: PeerId::self_user(),
        auth: PeerAuth::default(),
    }
}

/// Passive incoming logger: O(1) RAM check first — zero DB round-trips when disabled!
pub async fn handle_incoming_logger(
    mgr: &ClientManager,
    client: &Client,
    owner_uid: i64,
    msg: &Message,
) {
    let (logs_on, spy_on) = mgr.hot_cache().logs_and_spy_flags(owner_uid);
    if !logs_on && !spy_on {
        return;
    }

    let is_private = msg.peer_id().kind() == PeerKind::User;

    // 1. Group TagMention Logger (inline bot card with `🔗 Message Link` button, HTML fallback)
    if logs_on && !is_private && msg.mentioned() {
        let dest = resolve_log_destination(mgr, client, owner_uid).await;
        let sender_name = match msg.sender() {
            Some(Peer::User(u)) => u.full_name(),
            _ => "Seseorang".to_string(),
        };
        let chat_id = peer_id_to_bot_api_id(msg.peer_id());
        let msg_id = msg.id();
        let (chat_uname, chat_title) = match msg.peer() {
            Some(Peer::Channel(ch)) => (
                ch.username().unwrap_or("-").to_string(),
                ch.title().to_string(),
            ),
            Some(Peer::Group(g)) => (
                "-".to_string(),
                g.title().unwrap_or("Grup").to_string(),
            ),
            _ => ("-".to_string(), format!("Chat {chat_id}")),
        };
        let snippet: String = msg.text().replace('\n', " ").chars().take(100).collect();
        let inline_q = format!(
            "logsreceive {chat_id}|{msg_id}|{}|{}|{}|{}",
            chat_uname.replace('|', ""),
            chat_title.replace('|', " ").chars().take(35).collect::<String>(),
            sender_name.replace('|', " ").chars().take(35).collect::<String>(),
            snippet.replace('|', " ")
        );
        let sent_inline = crate::plugins::send_inline_to_peer(
            mgr,
            client,
            owner_uid,
            dest,
            &inline_q,
        )
        .await;
        if !sent_inline {
            let safe_sender = escape_html(&sender_name);
            let safe_title = escape_html(&chat_title);
            let safe_msg = escape_html(msg.text());
            let clean_cid = chat_id.to_string();
            let bare_cid = clean_cid.strip_prefix("-100").unwrap_or_else(|| clean_cid.trim_start_matches('-'));
            let msg_url = if chat_uname != "-" && !chat_uname.is_empty() {
                format!("https://t.me/{chat_uname}/{msg_id}")
            } else {
                format!("https://t.me/c/{bare_cid}/{msg_id}")
            };
            let body = format!(
                "🔔 <b>#TagMention</b>\n\
                 • <b>Pengirim:</b> {safe_sender}\n\
                 • <b>Chat:</b> <b>{safe_title}</b>\n\
                 • <b>Pesan:</b>\n<code>{safe_msg}</code>\n\n\
                 <a href=\"{msg_url}\">🔗 Message Link</a>"
            );
            let _ = client.send_message(dest, InputMessage::new().html(body)).await;
        }
    }

    // 2. Private Message Spy / Self-Destructing TTL Media saver
    if spy_on && is_private {
        let sender_uid = msg.peer_id().bare_id_unchecked();
        if sender_uid == 777000 || sender_uid == owner_uid {
            return;
        }
        if let Some(media) = msg.media() {
            let is_ttl = match &msg.raw {
                tl::enums::Message::Message(m) => match &m.media {
                    Some(tl::enums::MessageMedia::Photo(p)) => p.ttl_seconds.is_some(),
                    Some(tl::enums::MessageMedia::Document(d)) => d.ttl_seconds.is_some(),
                    _ => false,
                },
                _ => false,
            };
            if is_ttl {
                let dest = resolve_log_destination(mgr, client, owner_uid).await;
                if let Ok(tmp) = tempfile::Builder::new().suffix(".bin").tempfile() {
                    let mctx = mgr.copy_engine().media_client(owner_uid);
                    let dl_ok = cilik_copy::download_message_media_turbo(
                        mgr.copy_engine(),
                        client,
                        mctx.clone(),
                        None,
                        msg,
                        tmp.path(),
                    )
                    .await
                    .unwrap_or(false);
                    if dl_ok {
                        if let Ok(uploaded) = mgr
                            .copy_engine()
                            .upload_local_file_turbo(client, mctx, tmp.path())
                            .await
                        {
                            let cap = format!(
                                "🕵️ <b>Media Timer Diselamatkan!</b>\nDari User ID: <code>{sender_uid}</code>"
                            );
                            let _ = client
                                .send_message(dest, InputMessage::new().html(cap).file(uploaded))
                                .await;
                        }
                    }
                }
                let _ = media;
            }
        }
    }
}

// ==================== AUTO-POST CHANNELS (post.py) ====================

pub async fn cmd_addpost(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }
    let target_id = if let Some(arg) = ctx.cmd.args.first() {
        if let Ok(id) = arg.parse::<i64>() {
            id
        } else if let Ok(Some(peer)) = ctx.client.resolve_username(arg.trim_start_matches('@')).await {
            peer_id_to_bot_api_id(peer.id())
        } else {
            ctx.reply_html("❌ Channel/Grup tidak ditemukan.").await;
            return;
        }
    } else {
        ctx.chat_id_signed()
    };

    match ctx.mgr.db().add_post_chat(ctx.user_id, target_id).await {
        Ok(_) => {
            ctx.reply_html(format!(
                "✅ Channel/Grup <code>{target_id}</code> ditambahkan ke daftar <b>POST</b>."
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal: <code>{e}</code>")).await,
    }
}

pub async fn cmd_delpost(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }
    let target_id = if let Some(arg) = ctx.cmd.args.first() {
        if let Ok(id) = arg.parse::<i64>() {
            id
        } else if let Ok(Some(peer)) = ctx.client.resolve_username(arg.trim_start_matches('@')).await {
            peer_id_to_bot_api_id(peer.id())
        } else {
            ctx.reply_html("❌ Channel/Grup tidak ditemukan.").await;
            return;
        }
    } else {
        ctx.chat_id_signed()
    };

    let _ = ctx.mgr.db().remove_post_chat(ctx.user_id, target_id).await;
    ctx.reply_html(format!(
        "🗑️ Channel/Grup <code>{target_id}</code> dihapus dari daftar <b>POST</b>."
    ))
    .await;
}

pub async fn cmd_listpost(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }
    let list = ctx
        .mgr
        .db()
        .get_post_chats(ctx.user_id)
        .await
        .unwrap_or_default();
    if list.is_empty() {
        ctx.reply_html("ℹ️ Daftar Channel/Grup POST kosong.").await;
        return;
    }
    let body = list
        .iter()
        .enumerate()
        .map(|(i, id)| format!("{}. <code>{id}</code>", i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    ctx.reply_html(format!("<b>📢 Daftar Channel/Grup POST ({}):</b>\n\n{body}", list.len()))
        .await;
}

pub async fn cmd_post(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }
    let targets = ctx
        .mgr
        .db()
        .get_post_chats(ctx.user_id)
        .await
        .unwrap_or_default();
    if targets.is_empty() {
        ctx.reply_html("⚠️ Daftar POST kosong. Tambahkan dulu dengan <code>.addpost</code>.")
            .await;
        return;
    }

    let rep = ctx.msg.get_reply().await.ok().flatten();
    if rep.is_none() && ctx.cmd.args_raw.is_empty() {
        ctx.reply_html("Usage: <code>.post teks</code> atau balas ke pesan/media.")
            .await;
        return;
    }

    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html(format!("📤 <code>Mengirim ke {} channel/grup...</code>", targets.len())))
        .await
    else {
        return;
    };

    // Map saved chat IDs to PeerRefs via dialogs
    let mut target_refs = Vec::new();
    let mut dialogs = ctx.client.iter_dialogs();
    while let Ok(Some(d)) = dialogs.next().await {
        let cid = peer_id_to_bot_api_id(d.peer().id());
        if targets.contains(&cid) {
            if let Ok(Some(pref)) = d.peer().to_ref().await {
                target_refs.push(pref);
            }
        }
    }

    let cancel = ctx.cancel_token();
    let mut done = 0usize;
    let mut failed = 0usize;
    for pref in target_refs {
        if cancel.is_cancelled() {
            break;
        }
        let msg = if let Some(ref r) = rep {
            let mut im = InputMessage::new().text(r.text());
            if let Some(m) = r.media() {
                im = im.copy_media(&m);
            }
            im
        } else {
            InputMessage::new().text(&ctx.cmd.args_raw)
        };
        match ctx.client.send_message(pref, msg).await {
            Ok(_) => done += 1,
            Err(e) => {
                if let Some(secs) = parse_flood_wait_secs(&e.to_string()) {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(secs.min(30))) => {}
                    }
                }
                failed += 1;
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(400)) => {}
        }
    }

    let _ = status
        .edit(InputMessage::new().html(format!(
            "✅ <b>Post Selesai!</b>\n• <b>Berhasil:</b> <code>{done}</code>\n• <b>Gagal:</b> <code>{failed}</code>"
        )))
        .await;
}

// ==================== SECRET MESSAGE (.msg) ====================

pub async fn cmd_secret_msg(ctx: &CommandContext<'_>) {
    let _ = ctx.msg.delete().await;
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };

    let (target_uid, target_name, secret_text) = if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        if ctx.cmd.args_raw.is_empty() {
            let _ = ctx
                .client
                .send_message(chat, InputMessage::new().html("Usage: <code>.msg &lt;pesan rahasia&gt;</code> (balas ke user)"))
                .await;
            return;
        }
        let uid = rep.sender_id().map(|p| p.bare_id_unchecked()).unwrap_or(0);
        let name = match rep.sender() {
            Some(Peer::User(u)) => u.full_name(),
            _ => "User".to_string(),
        };
        (uid, name, ctx.cmd.args_raw.clone())
    } else if ctx.cmd.args.len() >= 2 {
        let target_arg = &ctx.cmd.args[0];
        let text = ctx.cmd.args[1..].join(" ");
        if let Ok(id) = target_arg.parse::<i64>() {
            (id, format!("User {id}"), text)
        } else if let Ok(Some(Peer::User(u))) =
            ctx.client.resolve_username(target_arg.trim_start_matches('@')).await
        {
            (u.id().bare_id_unchecked(), u.full_name(), text)
        } else {
            let _ = ctx
                .client
                .send_message(chat, InputMessage::new().html("❌ Target user tidak ditemukan."))
                .await;
            return;
        }
    } else {
        let _ = ctx
            .client
            .send_message(chat, InputMessage::new().html("Usage: <code>.msg @username pesan rahasia</code>"))
            .await;
        return;
    };

    let _ = ctx
        .mgr
        .db()
        .save_secret_message(ctx.user_id, &target_uid.to_string(), &secret_text)
        .await;

    // 1. Try inline bot card first (`via @username_bot`) so it works in ANY group even without the bot as member
    let inline_q = format!("secret {} {target_uid} {target_name}", ctx.user_id);
    if ctx.send_inline_bot_query(&inline_q).await {
        return;
    }

    // 2. Fallback: Bot API direct sendMessage if bot is present in chat, or deep-link
    let bot_token = &ctx.mgr.config().bot_token;
    let chat_id = ctx.chat_id_signed();
    let safe_target_name = escape_html(&target_name);
    let http = ctx.mgr.http();
    let sent_via_bot = http
        .post(format!("https://api.telegram.org/bot{bot_token}/sendMessage"))
        .json(&serde_json::json!({
            "chat_id": chat_id,
            "text": format!("🔏 <b>Pesan Rahasia untuk <a href=\"tg://user?id={target_uid}\">{safe_target_name}</a></b>"),
            "parse_mode": "HTML",
            "reply_markup": {
                "inline_keyboard": [[{
                    "text": "💬 Buka Pesan Rahasia",
                    "callback_data": format!("read {} {}", ctx.user_id, target_uid)
                }]]
            }
        }))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);

    if !sent_via_bot {
        let bot_uname = &ctx.mgr.config().username_bot;
        let _ = ctx
            .client
            .send_message(
                chat,
                InputMessage::new().html(format!(
                    "🔏 <b>Pesan Rahasia untuk <a href=\"tg://user?id={target_uid}\">{safe_target_name}</a></b>\n\
                     👉 <a href=\"https://t.me/{bot_uname}?start=secret_{}_{target_uid}\">Klik di sini untuk membaca via @{bot_uname}</a>",
                    ctx.user_id
                )),
            )
            .await;
    }
}

// ==================== FUN MEDIA (.asupan / .ayang / .ayang2) ====================

pub async fn cmd_channel_random_media(ctx: &CommandContext<'_>, channel_username: &str, fallback_msg: &str) {
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("🔎 <code>Mencari media...</code>"))
        .await
    else {
        return;
    };

    let Ok(Some(ch_peer)) = ctx.client.resolve_username(channel_username).await else {
        let _ = status.edit(InputMessage::new().html(fallback_msg)).await;
        return;
    };
    let Ok(Some(ch_ref)) = ch_peer.to_ref().await else {
        let _ = status.edit(InputMessage::new().html(fallback_msg)).await;
        return;
    };

    let mut media_msgs = Vec::new();
    let mut iter = ctx.client.iter_messages(ch_ref).limit(40);
    while let Ok(Some(m)) = iter.next().await {
        if m.media().is_some() {
            media_msgs.push(m);
        }
    }

    if media_msgs.is_empty() {
        let _ = status.edit(InputMessage::new().html(fallback_msg)).await;
        return;
    }

    let idx = {
        let mut rng = rand::rng();
        rng.random_range(0..media_msgs.len())
    };
    if let Some(media) = media_msgs[idx].media() {
        let _ = ctx
            .client
            .send_message(chat, InputMessage::new().copy_media(&media))
            .await;
        let _ = status.delete().await;
    } else {
        let _ = status.edit(InputMessage::new().html(fallback_msg)).await;
    }
}

// ==================== GAMES (.suit / .uno) ====================

pub async fn cmd_suit(ctx: &CommandContext<'_>) {
    if ctx.msg.peer_id().kind() == PeerKind::User {
        ctx.reply_html("❌ Game Suit hanya dapat dimulai di dalam grup!").await;
        return;
    }
    let target = if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.sender().cloned()
    } else if let Some(arg) = ctx.cmd.args.first() {
        ctx.client
            .resolve_username(arg.trim_start_matches('@'))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let Some(Peer::User(opp)) = target else {
        ctx.reply_html("❌ Balas ke pesan user atau sebutkan <code>@username</code> lawan!")
            .await;
        return;
    };
    let opp_id = opp.id().bare_id_unchecked();
    if opp_id == ctx.user_id || opp.is_bot() {
        ctx.reply_html("❌ Tidak bisa menantang diri sendiri atau bot!").await;
        return;
    }

    let chat_id = ctx.chat_id_signed();
    let p1 = ctx.user_id;
    let opp_name = opp.full_name();

    // 1. Try inline bot card first (`via @username_bot`)
    if ctx
        .send_inline_bot_query(&format!("suit_lobby {p1} {opp_id} {opp_name}"))
        .await
    {
        let _ = ctx.msg.delete().await;
        return;
    }

    // 2. Fallback: Bot API direct sendMessage if bot is present in chat
    let bot_token = &ctx.mgr.config().bot_token;
    let safe_opp_name = escape_html(&opp_name);
    let http = ctx.mgr.http();
    let ok = http
        .post(format!("https://api.telegram.org/bot{bot_token}/sendMessage"))
        .json(&serde_json::json!({
            "chat_id": chat_id,
            "text": format!(
                "✊✌️✋ <b>Tantangan Suit PvP!</b>\n\n\
                 <a href=\"tg://user?id={p1}\">Penantang</a> vs <a href=\"tg://user?id={opp_id}\">{safe_opp_name}</a>\n\
                 Pilih gerakanmu lewat tombol di bawah!"
            ),
            "parse_mode": "HTML",
            "reply_markup": {
                "inline_keyboard": [
                    [
                        {"text": "✊ Batu", "callback_data": format!("suit:{p1}:{opp_id}:batu")},
                        {"text": "✌️ Gunting", "callback_data": format!("suit:{p1}:{opp_id}:gunting")},
                        {"text": "✋ Kertas", "callback_data": format!("suit:{p1}:{opp_id}:kertas")}
                    ]
                ]
            }
        }))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);

    if ok {
        let _ = ctx.msg.delete().await;
    } else {
        ctx.reply_html(format!(
            "⚠️ Inline bot tidak diizinkan di grup ini. Tambahkan @{} ke grup agar tombol game <b>Suit</b> bisa tampil!",
            ctx.mgr.config().username_bot
        ))
        .await;
    }
}

pub async fn cmd_uno(ctx: &CommandContext<'_>) {
    if ctx.msg.peer_id().kind() == PeerKind::User {
        ctx.reply_html("❌ Game UNO hanya dapat dimulai di dalam grup!").await;
        return;
    }
    let chat_id = ctx.chat_id_signed();

    // 1. Try inline bot card first (`via @username_bot`)
    if ctx.send_inline_bot_query(&format!("lobby_{chat_id}")).await {
        let _ = ctx.msg.delete().await;
        return;
    }

    // 2. Fallback: Bot API direct sendMessage if bot is present in chat
    let bot_token = &ctx.mgr.config().bot_token;
    let http = ctx.mgr.http();
    let ok = http
        .post(format!("https://api.telegram.org/bot{bot_token}/sendMessage"))
        .json(&serde_json::json!({
            "chat_id": chat_id,
            "text": "🃏 <b>UNO Game Lobby (Riaa Userbot)</b>\n\nTekan <b>Gabung</b> untuk ikut bermain (min. 2 pemain), lalu tekan <b>Mulai</b>!",
            "parse_mode": "HTML",
            "reply_markup": {
                "inline_keyboard": [
                    [
                        {"text": "➕ Gabung UNO", "callback_data": format!("uno:join:{chat_id}")},
                        {"text": "▶️ Mulai Game", "callback_data": format!("uno:start:{chat_id}")}
                    ],
                    [
                        {"text": "🃏 Tarik Kartu / Main", "callback_data": format!("uno:play:{chat_id}")}
                    ]
                ]
            }
        }))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);

    if ok {
        let _ = ctx.msg.delete().await;
    } else {
        ctx.reply_html(format!(
            "⚠️ Inline bot tidak diizinkan di grup ini. Tambahkan @{} ke grup agar lobby <b>UNO</b> bisa tampil!",
            ctx.mgr.config().username_bot
        ))
        .await;
    }
}

// ==================== INTERACTIVE SETTINGS & PDF INLINE SHORTCUTS ====================

pub async fn cmd_setting(ctx: &CommandContext<'_>) {
    if ctx.send_inline_bot_query("setting_ubotmu").await {
        let _ = ctx.msg.delete().await;
        return;
    }
    let pm = ctx.mgr.hot_cache().is_pmpermit_enabled(ctx.user_id);
    let (logs, spy) = ctx.mgr.hot_cache().logs_and_spy_flags(ctx.user_id);
    ctx.reply_html(format!(
        "⚙️ <b>Pengaturan Userbot</b>\n\n\
         • <b>PM Permit:</b> <code>{}</code> (<code>.pmpermit on/off</code>)\n\
         • <b>TagMention Logs:</b> <code>{}</code> (<code>.logs on/off</code>)\n\
         • <b>LogDel / TTL Spy:</b> <code>{}</code> (<code>.logdel on/off</code>)",
        if pm { "ON" } else { "OFF" },
        if logs { "ON" } else { "OFF" },
        if spy { "ON" } else { "OFF" },
    ))
    .await;
}

pub async fn cmd_pdf_inline_shortcut(ctx: &CommandContext<'_>, mode: &str) {
    if ctx.send_inline_bot_query(mode).await {
        let _ = ctx.msg.delete().await;
        return;
    }
    let bot_uname = &ctx.mgr.config().username_bot;
    let label = if mode == "pdftoimg" {
        "🖼️ Konversi PDF ke Gambar"
    } else {
        "📄 Gabungkan Foto ke PDF"
    };
    ctx.reply_html(format!(
        "<b>{label}</b>\n👉 <a href=\"https://t.me/{bot_uname}?start={mode}\">Buka di @{bot_uname}</a>"
    ))
    .await;
}

// ==================== CILIKAI VOICE ASSISTANT (.cilikai on|off) ====================

pub async fn cmd_cilikai(ctx: &CommandContext<'_>) {
    let arg = ctx
        .cmd
        .args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let chat_id = ctx.chat_id_signed();

    match arg.as_str() {
        "on" => {
            let Ok(status) = ctx
                .msg
                .reply(InputMessage::new().html("🤖 <code>Menghubungkan CilikAI ke Obrolan Suara...</code>"))
                .await
            else {
                return;
            };
            let Some(call) = ctx
                .mgr
                .vc_client()
                .resolve_group_call(ctx.client, chat)
                .await
                .ok()
                .flatten()
            else {
                let _ = status
                    .edit(InputMessage::new().html("❌ Tidak ada Obrolan Suara aktif di grup ini. Mulai dulu dengan <code>.startvc</code>."))
                    .await;
                return;
            };
            let audio_path = ctx.mgr.config().resources_dir.join("cilikvc.mp3");
            let self_peer = PeerRef {
                id: PeerId::self_user(),
                auth: PeerAuth::default(),
            };
            if let Err(e) = ctx
                .mgr
                .vc_client()
                .join_voice_chat(
                    ctx.client,
                    ctx.user_id,
                    chat_id,
                    call,
                    self_peer.into(),
                    &audio_path,
                )
                .await
            {
                let _ = status
                    .edit(InputMessage::new().html(format!("❌ Gagal masuk OS: <code>{e}</code>")))
                    .await;
                return;
            }
            match ctx.mgr.vc_client().start_cilikai(ctx.user_id, chat_id).await {
                Ok(_) => {
                    let _ = status
                        .edit(InputMessage::new().html(
                            "🤖 <b>CilikAI Aktif di Obrolan Suara!</b>\nPanggil <code>\"cilik ...\"</code> untuk berinteraksi secara suara.\nMatikan dengan <code>.cilikai off</code>.",
                        ))
                        .await;
                }
                Err(e) => {
                    let _ = status
                        .edit(InputMessage::new().html(format!("❌ Gagal menyalakan CilikAI sidecar: <code>{e}</code>")))
                        .await;
                }
            }
        }
        "off" => {
            let _ = ctx.mgr.vc_client().stop_cilikai(ctx.user_id, chat_id).await;
            let call = ctx
                .mgr
                .vc_client()
                .resolve_group_call(ctx.client, chat)
                .await
                .ok()
                .flatten();
            let _ = ctx
                .mgr
                .vc_client()
                .leave_voice_chat(ctx.client, ctx.user_id, chat_id, call)
                .await;
            ctx.reply_html("❌ <b>CilikAI dimatikan</b> dan keluar dari Obrolan Suara.")
                .await;
        }
        "ask" => {
            let query = ctx.cmd.args[1..].join(" ");
            if query.trim().is_empty() {
                ctx.reply_html("Usage: <code>.cilikai ask siapa presiden pertama Indonesia?</code>")
                    .await;
                return;
            }
            let Ok(status) = ctx
                .msg
                .reply(InputMessage::new().html("🗣️ <code>CilikAI sedang berpikir &amp; berbicara di OS...</code>"))
                .await
            else {
                return;
            };
            match ctx.mgr.vc_client().ask_cilikai(ctx.user_id, chat_id, &query).await {
                Ok(ans) => {
                    let _ = status
                        .edit(InputMessage::new().html(format!("🤖 <b>CilikAI (Suara OS):</b>\n{ans}")))
                        .await;
                }
                Err(e) => {
                    let _ = status
                        .edit(InputMessage::new().html(format!("❌ Gagal memutar suara CilikAI: <code>{e}</code>")))
                        .await;
                }
            }
        }
        _ => ctx
            .reply_html("Usage: <code>.cilikai on</code>, <code>.cilikai off</code>, atau <code>.cilikai ask &lt;pertanyaan&gt;</code>")
            .await,
    }
}

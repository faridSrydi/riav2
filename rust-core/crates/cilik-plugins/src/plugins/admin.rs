use crate::plugins::{escape_html, parse_flood_wait_secs, CommandContext};
use grammers_client::message::InputMessage;
use grammers_client::peer::Peer;
use grammers_session::types::{PeerKind, PeerRef};
use grammers_tl_types as tl;
use std::time::Duration;

const MAX_PURGE_SPAN: i32 = 1_000;

async fn resolve_target_user(ctx: &CommandContext<'_>) -> Option<PeerRef> {
    if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        if let Ok(Some(s)) = rep.sender_ref().await {
            return Some(s);
        }
    }
    if let Some(arg) = ctx.cmd.args.first() {
        let clean = arg.trim_start_matches('@');
        if let Ok(Some(peer)) = ctx.client.resolve_username(clean).await {
            return peer.to_ref().await.ok().flatten();
        }
    }
    None
}

pub async fn cmd_del(ctx: &CommandContext<'_>) {
    if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        let _ = rep.delete().await;
    }
    let _ = ctx.msg.delete().await;
}

pub async fn cmd_purge(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke pesan awal untuk mulai purge!</b>")
            .await;
        return;
    };
    let Some(peer) = ctx.current_peer_ref().await else {
        return;
    };

    let start_id = rep.id();
    let end_id = ctx.msg.id();
    if start_id > end_id {
        ctx.reply_html("⚠️ Pesan target harus lebih lama dari perintah <code>.purge</code>.")
            .await;
        return;
    }
    if end_id - start_id > MAX_PURGE_SPAN {
        ctx.reply_html(format!(
            "⚠️ Rentang terlalu jauh ({} pesan). Batas aman <code>.purge</code> adalah <b>{MAX_PURGE_SPAN}</b> pesan per perintah agar akun tidak terkena FloodWait.",
            end_id - start_id + 1
        ))
        .await;
        return;
    }

    let cancel = ctx.cancel_token();
    let ids: Vec<i32> = (start_id..=end_id).collect();
    let mut deleted = 0usize;

    for chunk in ids.chunks(100) {
        if cancel.is_cancelled() {
            break;
        }
        match ctx.client.delete_messages(peer, chunk).await {
            Ok(_) => deleted += chunk.len(),
            Err(e) => {
                if let Some(secs) = parse_flood_wait_secs(&e.to_string()) {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(secs.min(30))) => {}
                    }
                    if ctx.client.delete_messages(peer, chunk).await.is_ok() {
                        deleted += chunk.len();
                    }
                }
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
    let _ = ctx
        .client
        .send_message(
            peer,
            InputMessage::new().html(format!("🧹 <b>Purge selesai!</b> ({deleted} pesan diproses)")),
        )
        .await;
}

pub async fn cmd_pin(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke pesan yang ingin di-pin!</b>")
            .await;
        return;
    };
    match rep.pin().await {
        Ok(_) => ctx.reply_html("📌 Pesan berhasil di-pin!").await,
        Err(e) => ctx.reply_html(format!("❌ Gagal pin: <code>{e}</code>")).await,
    }
}

pub async fn cmd_unpin(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke pesan yang ingin di-unpin!</b>")
            .await;
        return;
    };
    match rep.unpin().await {
        Ok(_) => ctx.reply_html("📍 Pesan berhasil di-unpin!").await,
        Err(e) => ctx.reply_html(format!("❌ Gagal unpin: <code>{e}</code>")).await,
    }
}

pub async fn cmd_kick(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username!</b>")
            .await;
        return;
    };
    match ctx.client.kick_participant(chat, target).await {
        Ok(_) => ctx.reply_html("👢 User berhasil di-kick dari grup.").await,
        Err(e) => ctx.reply_html(format!("❌ Gagal kick: <code>{e}</code>")).await,
    }
}

pub async fn cmd_ban(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username!</b>")
            .await;
        return;
    };
    match ctx
        .client
        .set_banned_rights(chat, target)
        .view_messages(false)
        .await
    {
        Ok(_) => ctx.reply_html("🔨 User berhasil di-ban!").await,
        Err(e) => ctx.reply_html(format!("❌ Gagal ban: <code>{e}</code>")).await,
    }
}

pub async fn cmd_unban(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username!</b>")
            .await;
        return;
    };
    match ctx
        .client
        .set_banned_rights(chat, target)
        .view_messages(true)
        .send_messages(true)
        .send_media(true)
        .await
    {
        Ok(_) => ctx.reply_html("✅ User berhasil di-unban!").await,
        Err(e) => ctx.reply_html(format!("❌ Gagal unban: <code>{e}</code>")).await,
    }
}

pub async fn cmd_mute(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username!</b>")
            .await;
        return;
    };
    match ctx
        .client
        .set_banned_rights(chat, target)
        .send_messages(false)
        .await
    {
        Ok(_) => ctx.reply_html("🔇 User berhasil di-mute!").await,
        Err(e) => ctx.reply_html(format!("❌ Gagal mute: <code>{e}</code>")).await,
    }
}

pub async fn cmd_unmute(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username!</b>")
            .await;
        return;
    };
    match ctx
        .client
        .set_banned_rights(chat, target)
        .send_messages(true)
        .await
    {
        Ok(_) => ctx.reply_html("🔊 User berhasil di-unmute!").await,
        Err(e) => ctx.reply_html(format!("❌ Gagal unmute: <code>{e}</code>")).await,
    }
}

/// `.zombies` — Find & kick deleted accounts from the current group (rate-limited & FloodWait safe).
pub async fn cmd_zombies(ctx: &CommandContext<'_>) {
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    if chat.id.kind() == PeerKind::User {
        ctx.reply_html("⚠️ Perintah <code>.zombies</code> hanya dapat digunakan di grup.")
            .await;
        return;
    }
    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("🧟 <code>Memindai akun terhapus (zombies)...</code>"))
        .await
    else {
        return;
    };

    let cancel = ctx.cancel_token();
    let mut iter = ctx.client.iter_participants(chat);
    let mut kicked = 0usize;
    let mut failed = 0usize;

    while let Ok(Some(part)) = iter.next().await {
        if cancel.is_cancelled() {
            break;
        }
        if part.user.deleted() {
            if let Ok(Some(uref)) = part.user.to_ref().await {
                match ctx.client.kick_participant(chat, uref).await {
                    Ok(_) => kicked += 1,
                    Err(e) => {
                        if let Some(secs) = parse_flood_wait_secs(&e.to_string()) {
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_secs(secs.min(30))) => {}
                            }
                            if ctx.client.kick_participant(chat, uref).await.is_ok() {
                                kicked += 1;
                                continue;
                            }
                        }
                        failed += 1;
                    }
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                }
            }
        }
    }

    let _ = status
        .edit(InputMessage::new().html(format!(
            "🧹 <b>Pemindaian Zombies Selesai!</b>\n• <b>Dihapus:</b> <code>{kicked}</code>\n• <b>Gagal:</b> <code>{failed}</code>"
        )))
        .await;
}

pub async fn cmd_join(ctx: &CommandContext<'_>) {
    let Some(arg) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.join @username</code> atau <code>.join https://t.me/+hash</code>")
            .await;
        return;
    };

    if arg.contains("t.me/+") || arg.contains("joinchat/") {
        let hash = arg
            .split("t.me/+")
            .nth(1)
            .or_else(|| arg.split("joinchat/").nth(1))
            .unwrap_or("")
            .trim_matches('/')
            .to_string();
        match ctx
            .client
            .invoke(&tl::functions::messages::ImportChatInvite { hash })
            .await
        {
            Ok(_) => ctx.reply_html("✅ Berhasil bergabung melalui link undangan!").await,
            Err(e) => ctx.reply_html(format!("❌ Gagal join: <code>{}</code>", escape_html(&e.to_string()))).await,
        }
        return;
    }

    let clean = arg.trim_start_matches('@').trim_start_matches("https://t.me/");
    match ctx.client.resolve_username(clean).await {
        Ok(Some(peer)) => {
            if let Ok(Some(pref)) = peer.to_ref().await {
                match ctx.client.join_chat(pref).await {
                    Ok(_) => ctx.reply_html(format!("✅ Berhasil bergabung ke <code>@{clean}</code>!")).await,
                    Err(e) => ctx.reply_html(format!("❌ Gagal join: <code>{}</code>", escape_html(&e.to_string()))).await,
                }
            }
        }
        _ => ctx.reply_html("❌ Username grup/channel tidak ditemukan.").await,
    }
}

pub async fn cmd_leave(ctx: &CommandContext<'_>) {
    let Some(peer) = ctx.current_peer_ref().await else {
        return;
    };
    ctx.reply_html("👋 Meninggalkan grup...").await;
    match ctx.msg.peer() {
        Some(Peer::Channel(_)) => {
            let _ = ctx
                .client
                .invoke(&tl::functions::channels::LeaveChannel {
                    channel: peer.into(),
                })
                .await;
        }
        Some(Peer::Group(_)) => {
            let _ = ctx
                .client
                .invoke(&tl::functions::messages::DeleteChatUser {
                    revoke_history: false,
                    chat_id: peer.id.bare_id_unchecked(),
                    user_id: tl::enums::InputUser::UserSelf,
                })
                .await;
        }
        _ => {}
    }
}

use crate::plugins::{parse_flood_wait_secs, peer_id_to_bot_api_id, CommandContext};
use grammers_client::media::Media;
use grammers_client::message::InputMessage;
use grammers_client::Client;
use grammers_session::types::PeerKind;
use rand::Rng;
use std::collections::HashSet;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// `.gcast <text or reply>` — Broadcast to all groups excluding global & per-user blacklists.
/// Supports text AND replied media (`copy_media`), single-flight per user, `.cancelgcast`, and jitter.
pub async fn cmd_gcast(ctx: &CommandContext<'_>) {
    let Some(lease) = ctx.mgr.guard().try_acquire_gcast(ctx.user_id) else {
        ctx.reply_html("⏳ <b>Gcast sebelumnya masih berjalan!</b> Ketik <code>.cancelgcast</code> untuk menghentikan atau tunggu hingga selesai.")
            .await;
        return;
    };

    let (text, media) = if !ctx.cmd.args_raw.is_empty() {
        (ctx.cmd.args_raw.clone(), None)
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        (rep.text().to_string(), rep.media())
    } else {
        ctx.reply_html("<b>Berikan teks atau balas ke pesan/media untuk Gcast!</b>")
            .await;
        return;
    };

    if text.trim().is_empty() && media.is_none() {
        ctx.reply_html("⚠️ Pesan kosong (tidak ada teks maupun media untuk di-Gcast).")
            .await;
        return;
    }

    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("⏳ <code>Memulai Global Broadcast (Gcast)...</code>\nKetik <code>.cancelgcast</code> untuk membatalkan."))
        .await
    else {
        return;
    };

    let user_bl: HashSet<i64> = ctx
        .mgr
        .db()
        .get_gcast_blacklist(ctx.user_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();

    // Cancel if EITHER `.cancelgcast` is called OR the client is hot-removed/expired
    let combined_cancel = CancellationToken::new();
    let lease_cancel = lease.cancel_token();
    let client_cancel = ctx.cancel_token();
    let c_watcher = combined_cancel.clone();
    let watcher_handle = tokio::spawn(async move {
        tokio::select! {
            _ = lease_cancel.cancelled() => c_watcher.cancel(),
            _ = client_cancel.cancelled() => c_watcher.cancel(),
            _ = c_watcher.cancelled() => {}
        }
    });

    let (done, failed) = run_gcast_for_client(
        ctx.client,
        &text,
        media.as_ref(),
        &ctx.mgr.config().blacklist_chat,
        &user_bl,
        &combined_cancel,
    )
    .await;
    combined_cancel.cancel();
    watcher_handle.abort();

    let label = if lease.cancel_token().is_cancelled() {
        "🛑 <b>Gcast Dibatalkan!</b>"
    } else {
        "✅ <b>Gcast Selesai!</b>"
    };
    let _ = status
        .edit(InputMessage::new().html(format!(
            "{label}\n\n• <b>Berhasil:</b> <code>{done} grup</code>\n• <b>Gagal/Skip:</b> <code>{failed} grup</code>"
        )))
        .await;
}

pub async fn cmd_cancelgcast(ctx: &CommandContext<'_>) {
    if ctx.mgr.guard().cancel_gcast(ctx.user_id) {
        ctx.reply_html("🛑 <b>Gcast sedang dihentikan...</b>").await;
    } else {
        ctx.reply_html("ℹ️ Tidak ada proses Gcast yang sedang berjalan.")
            .await;
    }
}

pub async fn run_gcast_for_client(
    client: &Client,
    text: &str,
    media: Option<&Media>,
    global_bl: &HashSet<i64>,
    user_bl: &HashSet<i64>,
    cancel: &CancellationToken,
) -> (usize, usize) {
    let mut done = 0usize;
    let mut failed = 0usize;
    let mut dialogs = client.iter_dialogs();

    while let Ok(Some(dialog)) = dialogs.next().await {
        if cancel.is_cancelled() {
            break;
        }
        let peer = dialog.peer();
        let pid = peer.id();
        // Only target Groups & Supergroups (skip private users and broadcast-only channels)
        let is_group = match pid.kind() {
            PeerKind::Chat => true,
            PeerKind::Channel => matches!(
                peer,
                grammers_client::peer::Peer::Channel(ch) if ch.raw.megagroup
            ),
            _ => false,
        };
        if !is_group {
            continue;
        }

        let chat_id = peer_id_to_bot_api_id(pid);
        if global_bl.contains(&chat_id) || user_bl.contains(&chat_id) {
            continue;
        }

        let Ok(Some(pref)) = peer.to_ref().await else {
            continue;
        };

        let has_md = text.contains("**")
            || text.contains("__")
            || text.contains("~~")
            || text.contains("||")
            || text.contains('`');
        let mut msg = if has_md {
            let formatted = crate::plugins::markdown_to_telegram_html(text);
            InputMessage::new().html(&formatted)
        } else {
            InputMessage::new().text(text)
        };
        if let Some(m) = media {
            msg = msg.copy_media(m);
        }

        match client.send_message(pref, msg).await {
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
        let jitter_ms: u64 = {
            let mut rng = rand::rng();
            rng.random_range(400..=900)
        };
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(jitter_ms)) => {}
        }
    }

    (done, failed)
}

pub async fn cmd_addbl(ctx: &CommandContext<'_>) {
    let chat_id = ctx.chat_id_signed();
    match ctx.mgr.db().add_gcast_blacklist(ctx.user_id, chat_id).await {
        Ok(_) => {
            ctx.reply_html(format!(
                "✅ Grup <code>{chat_id}</code> ditambahkan ke blacklist Gcast."
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal: <code>{e}</code>")).await,
    }
}

pub async fn cmd_delbl(ctx: &CommandContext<'_>) {
    let chat_id = ctx.chat_id_signed();
    match ctx
        .mgr
        .db()
        .remove_gcast_blacklist(ctx.user_id, chat_id)
        .await
    {
        Ok(_) => {
            ctx.reply_html(format!(
                "✅ Grup <code>{chat_id}</code> dihapus dari blacklist Gcast."
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal: <code>{e}</code>")).await,
    }
}

pub async fn cmd_listbl(ctx: &CommandContext<'_>) {
    let list = ctx
        .mgr
        .db()
        .get_gcast_blacklist(ctx.user_id)
        .await
        .unwrap_or_default();
    if list.is_empty() {
        ctx.reply_html("ℹ️ Daftar blacklist Gcast kosong.").await;
        return;
    }
    let lines = list
        .iter()
        .map(|id| format!("• <code>{id}</code>"))
        .collect::<Vec<_>>()
        .join("\n");
    ctx.reply_html(format!("<b>📋 Blacklist Gcast ({}):</b>\n{lines}", list.len()))
        .await;
}

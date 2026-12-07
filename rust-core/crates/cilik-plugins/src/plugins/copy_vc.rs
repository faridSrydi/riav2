use crate::plugins::CommandContext;
use cilik_copy::{
    execute_copy_media_group, execute_copy_message, execute_copy_story, fetch_message_from_link,
    TelegramLink,
};
use grammers_client::message::InputMessage;
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use tracing::warn;

fn self_peer_ref() -> PeerRef {
    PeerRef {
        id: PeerId::self_user(),
        auth: PeerAuth::default(),
    }
}

/// `.copy <link>`, `.copyme <link>`, `.mcopy <link>` (Smallpro)
pub async fn cmd_copy(ctx: &CommandContext<'_>, to_saved: bool, media_group: bool) {
    if media_group && !ctx.require_pro().await {
        return;
    }

    let Some(link_str) = ctx.cmd.args.first() else {
        ctx.reply_html("<b>Berikan Link Telegram!</b>\nContoh: <code>.copy https://t.me/c/12345/67</code>")
            .await;
        return;
    };

    let link = match TelegramLink::parse(link_str) {
        Ok(l) => l,
        Err(e) => {
            ctx.reply_html(format!("❌ {e}")).await;
            return;
        }
    };

    if let TelegramLink::Story { .. } = link {
        cmd_scopy(ctx).await;
        return;
    }

    let task_id = format!("{}-{}", ctx.user_id, ctx.msg.id());
    let Ok(status_msg) = ctx
        .msg
        .reply(InputMessage::new().html(format!(
            "⏳ <code>Copying...</code>\nTask ID: <code>{task_id}</code> (ketik <code>.cancelcopy {task_id}</code> untuk batal)"
        )))
        .await
    else {
        return;
    };

    let dest_peer = if to_saved {
        self_peer_ref()
    } else {
        match ctx.current_peer_ref().await {
            Some(p) => p,
            None => {
                let _ = status_msg
                    .edit(InputMessage::new().html("❌ Tidak dapat menentukan chat tujuan."))
                    .await;
                return;
            }
        }
    };

    let (source_peer, source_msg) = match fetch_message_from_link(ctx.client, &link).await {
        Ok(res) => res,
        Err(e) => {
            let _ = status_msg
                .edit(InputMessage::new().html(format!("❌ <b>Error:</b> <code>{e}</code>")))
                .await;
            return;
        }
    };

    let replied_msg = ctx.msg.get_reply().await.ok().flatten();
    let custom_thumb = replied_msg.as_ref().filter(|m| m.photo().is_some());
    let reply_to_id = if to_saved {
        None
    } else {
        replied_msg.as_ref().map(|m| m.id())
    };

    let res = if media_group {
        execute_copy_media_group(
            ctx.mgr.copy_engine(),
            ctx.client,
            source_peer,
            &source_msg,
            dest_peer,
            reply_to_id,
            Some(&status_msg),
            &task_id,
        )
        .await
    } else {
        execute_copy_message(
            ctx.mgr.copy_engine(),
            ctx.client,
            source_peer,
            &source_msg,
            dest_peer,
            reply_to_id,
            Some(&status_msg),
            custom_thumb,
            &task_id,
        )
        .await
    };

    match res {
        Ok(_) => {
            if to_saved {
                let _ = status_msg
                    .edit(InputMessage::new().html(format!(
                        "✅ <b>Saved content successfully!</b>\nCek <a href=\"tg://openmessage?user_id={}\">Saved Messages</a>.",
                        ctx.user_id
                    )))
                    .await;
            } else {
                let _ = status_msg.delete().await;
            }
        }
        Err(e) => {
            warn!(task_id, error = %e, "Copy command failed");
            let _ = status_msg
                .edit(InputMessage::new().html(format!("❌ <b>Gagal copy:</b> <code>{e}</code>")))
                .await;
        }
    }
}

/// `.scopy <story_link>` (Smallpro)
pub async fn cmd_scopy(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }

    let Some(link_str) = ctx.cmd.args.first() else {
        ctx.reply_html("<b>Berikan link story!</b>\nContoh: <code>.scopy https://t.me/username/s/12</code>")
            .await;
        return;
    };

    let parsed_link = match TelegramLink::parse(link_str) {
        Ok(l) => l,
        Err(e) => {
            ctx.reply_html(format!("❌ {e}")).await;
            return;
        }
    };
    let TelegramLink::Story { username, story_id } = parsed_link else {
        ctx.reply_html("❌ Format link bukan link Story (`https://t.me/username/s/123`).")
            .await;
        return;
    };

    let Some(dest_peer) = ctx.current_peer_ref().await else {
        return;
    };
    let task_id = format!("story-{}-{}", ctx.user_id, ctx.msg.id());
    let Ok(status_msg) = ctx
        .msg
        .reply(InputMessage::new().html("⏳ <code>Copying Story...</code>"))
        .await
    else {
        return;
    };

    match execute_copy_story(
        ctx.mgr.copy_engine(),
        ctx.client,
        &username,
        story_id,
        dest_peer,
        Some(ctx.msg.id()),
        Some(&status_msg),
        &task_id,
    )
    .await
    {
        Ok(_) => {
            let _ = status_msg.delete().await;
        }
        Err(e) => {
            let _ = status_msg
                .edit(InputMessage::new().html(format!("❌ <b>Gagal copy story:</b> <code>{e}</code>")))
                .await;
        }
    }
}

/// `.send [target]` / `.sendme` — copy replied media (including self-destruct timer media!)
pub async fn cmd_send(ctx: &CommandContext<'_>, to_saved: bool) {
    let Some(replied) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke pesan/media yang ingin disalin!</b>")
            .await;
        return;
    };
    let Some(source_peer) = ctx.current_peer_ref().await else {
        return;
    };

    let dest_peer = if to_saved {
        let _ = ctx.msg.delete().await;
        self_peer_ref()
    } else if let Some(target_arg) = ctx.cmd.args.first() {
        let clean = target_arg.trim_start_matches('@');
        match ctx.client.resolve_username(clean).await {
            Ok(Some(peer)) => match peer.to_ref().await.ok().flatten() {
                Some(pr) => pr,
                None => source_peer,
            },
            _ => source_peer,
        }
    } else {
        source_peer
    };

    let task_id = format!("send-{}-{}", ctx.user_id, ctx.msg.id());
    match execute_copy_message(
        ctx.mgr.copy_engine(),
        ctx.client,
        source_peer,
        &replied,
        dest_peer,
        None,
        None,
        None,
        &task_id,
    )
    .await
    {
        Ok(_) => {
            if !to_saved && ctx.cmd.args.first().is_some() {
                ctx.reply_html(format!("✅ Terkirim ke <code>{}</code>.", ctx.cmd.args[0]))
                    .await;
            }
        }
        Err(e) => {
            if !to_saved {
                ctx.reply_html(format!("❌ Gagal send media: <code>{e}</code>"))
                    .await;
            }
        }
    }
}

pub async fn cmd_cancelcopy(ctx: &CommandContext<'_>) {
    let Some(task_id) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.cancelcopy &lt;task_id&gt;</code>")
            .await;
        return;
    };
    if ctx.mgr.copy_engine().cancel_task(task_id) {
        ctx.reply_html(format!("✅ Transfer <code>{task_id}</code> berhasil dibatalkan."))
            .await;
    } else {
        ctx.reply_html(format!("⚠️ Task <code>{task_id}</code> tidak ditemukan atau sudah selesai."))
            .await;
    }
}

// ==================== VOICE CHAT (HYBRID RUST SIGNALING + PYTHON NTGCALLS) ====================

pub async fn cmd_startvc(ctx: &CommandContext<'_>) {
    let Some(peer) = ctx.current_peer_ref().await else {
        return;
    };
    let title = if ctx.cmd.args_raw.is_empty() {
        None
    } else {
        Some(ctx.cmd.args_raw.clone())
    };
    match ctx
        .mgr
        .vc_client()
        .start_group_call(ctx.client, peer.into(), title)
        .await
    {
        Ok(_) => ctx.reply_html("<b>🎙️ Voicechat started!</b>").await,
        Err(e) => ctx.reply_html(format!("❌ <code>{e}</code>")).await,
    }
}

pub async fn cmd_stopvc(ctx: &CommandContext<'_>) {
    let Some(peer) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(Some(call)) = ctx.mgr.vc_client().resolve_group_call(ctx.client, peer).await else {
        ctx.reply_html("⚠️ Tidak ada obrolan suara aktif di grup ini.").await;
        return;
    };
    match ctx.mgr.vc_client().stop_group_call(ctx.client, call).await {
        Ok(_) => ctx.reply_html("<b>🔇 Ended group call...</b>").await,
        Err(e) => ctx.reply_html(format!("❌ <code>{e}</code>")).await,
    }
}

pub async fn cmd_vctitle(ctx: &CommandContext<'_>) {
    if ctx.cmd.args_raw.is_empty() {
        ctx.reply_html("<b>Usage:</b> <code>.vctitle halo semua</code>").await;
        return;
    }
    let Some(peer) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(Some(call)) = ctx.mgr.vc_client().resolve_group_call(ctx.client, peer).await else {
        ctx.reply_html("⚠️ Tidak ada obrolan suara aktif.").await;
        return;
    };
    match ctx
        .mgr
        .vc_client()
        .edit_group_call_title(ctx.client, call, ctx.cmd.args_raw.clone())
        .await
    {
        Ok(_) => {
            ctx.reply_html(format!(
                "<b>✅ Mengubah voice title:</b> <code>{}</code>",
                ctx.cmd.args_raw
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ <code>{e}</code>")).await,
    }
}

pub async fn cmd_joinvc(ctx: &CommandContext<'_>, audio_filename: &str) {
    let target_peer = if let Some(target_arg) = ctx.cmd.args.first() {
        let clean = target_arg.trim_start_matches('@');
        match ctx.client.resolve_username(clean).await {
            Ok(Some(p)) => match p.to_ref().await.ok().flatten() {
                Some(pr) => pr,
                None => {
                    ctx.reply_html("❌ Gagal resolve grup target.").await;
                    return;
                }
            },
            _ => {
                ctx.reply_html("❌ Grup/Channel tidak ditemukan.").await;
                return;
            }
        }
    } else {
        match ctx.current_peer_ref().await {
            Some(p) => p,
            None => return,
        }
    };

    let call = match ctx
        .mgr
        .vc_client()
        .resolve_group_call(ctx.client, target_peer)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            ctx.reply_html("⚠️ Belum ada Voice Chat aktif di grup ini. Ketik <code>.startvc</code> dulu.")
                .await;
            return;
        }
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal cek Voice Chat: <code>{e}</code>"))
                .await;
            return;
        }
    };

    let media_path = ctx.mgr.config().resources_dir.join(audio_filename);
    let chat_id = crate::plugins::peer_id_to_bot_api_id(target_peer.id);

    match ctx
        .mgr
        .vc_client()
        .join_voice_chat(
            ctx.client,
            ctx.user_id,
            chat_id,
            call,
            self_peer_ref().into(),
            &media_path,
        )
        .await
    {
        Ok(_) => ctx.reply_html("<b>🎙️ Joined to voicechat!</b>").await,
        Err(e) => {
            ctx.reply_html(format!("❌ <b>Gagal join VC:</b> <code>{e}</code>"))
                .await
        }
    }
}

pub async fn cmd_leavevc(ctx: &CommandContext<'_>) {
    let Some(peer) = ctx.current_peer_ref().await else {
        return;
    };
    let chat_id = crate::plugins::peer_id_to_bot_api_id(peer.id);
    let call = ctx
        .mgr
        .vc_client()
        .resolve_group_call(ctx.client, peer)
        .await
        .ok()
        .flatten();
    let _ = ctx
        .mgr
        .vc_client()
        .leave_voice_chat(ctx.client, ctx.user_id, chat_id, call)
        .await;
    ctx.reply_html("<b>👋 Left voicechat!</b>").await;
}

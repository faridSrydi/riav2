use crate::plugins::CommandContext;
use cilik_copy::{
    execute_copy_media_group, execute_copy_message, execute_copy_range, execute_copy_story,
    fetch_message_from_link, TelegramLink,
};
use grammers_client::message::{InputMessage, Message};
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use tracing::warn;

fn self_peer_ref() -> PeerRef {
    PeerRef {
        id: PeerId::self_user(),
        auth: PeerAuth::default(),
    }
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn extract_link_from_text(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|tok| {
        let trimmed = tok.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ','));
        if trimmed.contains("t.me/") || trimmed.contains("telegram.me/") {
            Some(trimmed.to_string())
        } else {
            None
        }
    })
}

async fn send_status(ctx: &CommandContext<'_>, peer: PeerRef, html: &str) -> Option<Message> {
    if let Ok(m) = ctx
        .client
        .send_message(peer, InputMessage::new().html(html).reply_to(Some(ctx.msg.id())))
        .await
    {
        return Some(m);
    }
    if let Ok(m) = ctx
        .client
        .send_message(peer, InputMessage::new().html(html))
        .await
    {
        return Some(m);
    }
    ctx.msg.reply(InputMessage::new().html(html)).await.ok()
}

async fn edit_status(ctx: &CommandContext<'_>, peer: PeerRef, status_msg: &Message, html: &str) {
    if ctx
        .client
        .edit_message(peer, status_msg.id(), InputMessage::new().html(html))
        .await
        .is_ok()
    {
        return;
    }
    let _ = status_msg.edit(InputMessage::new().html(html)).await;
}

async fn delete_status(ctx: &CommandContext<'_>, peer: PeerRef, status_msg: &Message) {
    if ctx
        .client
        .delete_messages(peer, &[status_msg.id()])
        .await
        .is_ok()
    {
        return;
    }
    let _ = status_msg.delete().await;
}

/// `.copy <link>`, `.copyme <link>`, `.mcopy <link> [jumlah] [me]` (Pro)
/// Also works by replying directly to a restricted media/message or a message containing a Telegram link!
pub async fn cmd_copy(ctx: &CommandContext<'_>, to_saved: bool, media_group: bool) {
    if media_group && !ctx.require_pro().await {
        return;
    }

    let Some(reply_peer) = ctx.current_peer_ref().await else {
        ctx.reply_html("❌ Tidak dapat menentukan chat saat ini.").await;
        return;
    };

    let p = escape_html(&ctx.cmd.prefix);
    let replied_msg = ctx.msg.get_reply().await.ok().flatten();

    // Check optional destination override ("me" / "saved") and optional batch count for .mcopy
    let mut save_to_me = to_saved;
    let mut batch_count: Option<usize> = None;
    let mut link_arg: Option<String> = None;

    for (idx, raw_arg) in ctx.cmd.args.iter().enumerate() {
        let lower = raw_arg.to_ascii_lowercase();
        if idx == 0 && (raw_arg.contains("t.me/") || raw_arg.contains("telegram.me/")) {
            link_arg = Some(raw_arg.clone());
        } else if lower == "me" || lower == "saved" {
            save_to_me = true;
        } else if media_group && batch_count.is_none() {
            if let Ok(n) = raw_arg.parse::<usize>() {
                if n >= 2 {
                    batch_count = Some(n.clamp(2, 20));
                }
            } else if idx == 0 {
                link_arg = Some(raw_arg.clone());
            }
        } else if idx == 0 {
            link_arg = Some(raw_arg.clone());
        }
    }

    // If no link arg provided, check if replying to a message with a link or directly to a message/media
    let mut direct_replied_source = false;
    if link_arg.is_none() {
        if let Some(ref rep) = replied_msg {
            if let Some(found_link) = extract_link_from_text(rep.text()) {
                link_arg = Some(found_link);
            } else {
                direct_replied_source = true;
            }
        }
    }

    if link_arg.is_none() && !direct_replied_source {
        if media_group {
            ctx.reply_html(format!(
                "<b>Berikan Link Telegram atau reply pesan!</b>\n\
                 • Album penuh: <code>{p}mcopy https://t.me/c/12345/67</code>\n\
                 • Batch (2–20 pesan): <code>{p}mcopy https://t.me/c/12345/67 5</code>\n\
                 • Simpan ke Saved Messages: tambah <code>me</code> di akhir"
            ))
            .await;
        } else {
            let cmd_name = if to_saved { "copyme" } else { "copy" };
            ctx.reply_html(format!(
                "<b>Berikan Link Telegram atau reply pesan!</b>\n\
                 Contoh: <code>{p}{cmd_name} https://t.me/c/12345/67</code>"
            ))
            .await;
        }
        return;
    }

    let parsed_link = if let Some(ref link_str) = link_arg {
        match TelegramLink::parse(link_str) {
            Ok(l) => Some(l),
            Err(e) => {
                ctx.reply_html(format!("❌ {}", escape_html(&e.to_string())))
                    .await;
                return;
            }
        }
    } else {
        None
    };

    if let Some(TelegramLink::Story { .. }) = parsed_link {
        cmd_scopy(ctx).await;
        return;
    }

    let task_id = format!("{}-{}", ctx.user_id, ctx.msg.id());
    let mode_label = if let Some(n) = batch_count {
        format!("Batch Copy ({n} pesan)...")
    } else if media_group {
        "Copying Album...".to_string()
    } else {
        "Copying...".to_string()
    };

    let Some(status_msg) = send_status(
        ctx,
        reply_peer,
        &format!(
            "⏳ <code>{mode_label}</code>\nTask ID: <code>{task_id}</code> (ketik <code>{p}cancelcopy {task_id}</code> untuk batal)"
        ),
    )
    .await
    else {
        return;
    };

    let dest_peer = if save_to_me {
        self_peer_ref()
    } else {
        reply_peer
    };

    let (source_peer, source_msg) = if let Some(ref link) = parsed_link {
        match fetch_message_from_link(ctx.client, link).await {
            Ok(res) => res,
            Err(e) => {
                edit_status(
                    ctx,
                    reply_peer,
                    &status_msg,
                    &format!("❌ <b>Error:</b> <code>{}</code>", escape_html(&e.to_string())),
                )
                .await;
                return;
            }
        }
    } else if let Some(rep) = replied_msg.clone() {
        (reply_peer, rep)
    } else {
        edit_status(
            ctx,
            reply_peer,
            &status_msg,
            "❌ Pesan sumber tidak ditemukan.",
        )
        .await;
        return;
    };

    // Custom thumbnail only applies when copying via link while replying to a photo
    let custom_thumb = if parsed_link.is_some() {
        replied_msg.as_ref().filter(|m| m.photo().is_some())
    } else {
        None
    };
    let reply_to_id = if save_to_me {
        None
    } else {
        replied_msg.as_ref().map(|m| m.id())
    };

    // Batch range copy mode (`.mcopy <link> <2..=20>`)
    if media_group {
        if let Some(count) = batch_count {
            match execute_copy_range(
                ctx.mgr.copy_engine(),
                ctx.client,
                source_peer,
                source_msg.id(),
                count,
                dest_peer,
                reply_to_id,
                Some(reply_peer),
                Some(&status_msg),
                &task_id,
            )
            .await
            {
                Ok((ok_count, fail_count)) => {
                    let fail_note = if fail_count > 0 {
                        format!(" | Gagal: <code>{fail_count}</code>")
                    } else {
                        String::new()
                    };
                    if save_to_me {
                        edit_status(
                            ctx,
                            reply_peer,
                            &status_msg,
                            &format!(
                                "✅ <b>Batch copy selesai!</b>\nBerhasil: <code>{ok_count}</code>{fail_note}\nCek <a href=\"tg://openmessage?user_id={}\">Saved Messages</a>.",
                                ctx.user_id
                            ),
                        )
                        .await;
                    } else {
                        edit_status(
                            ctx,
                            reply_peer,
                            &status_msg,
                            &format!(
                                "✅ <b>Batch copy selesai!</b> Berhasil: <code>{ok_count}</code>{fail_note}"
                            ),
                        )
                        .await;
                    }
                }
                Err(e) => {
                    warn!(task_id, error = %e, "Batch copy command failed");
                    edit_status(
                        ctx,
                        reply_peer,
                        &status_msg,
                        &format!(
                            "❌ <b>Gagal batch copy:</b> <code>{}</code>",
                            escape_html(&e.to_string())
                        ),
                    )
                    .await;
                }
            }
            return;
        }
    }

    let mut res = if media_group {
        execute_copy_media_group(
            ctx.mgr.copy_engine(),
            ctx.client,
            source_peer,
            &source_msg,
            dest_peer,
            reply_to_id,
            Some(reply_peer),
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
            Some(reply_peer),
            Some(&status_msg),
            custom_thumb,
            &task_id,
        )
        .await
    };

    // Automatic 1-time retry if Telegram expired the media `file_reference` during transfer
    if let Err(ref e) = res {
        if e.to_string().contains("FILE_REFERENCE_EXPIRED") {
            if let Some(ref link) = parsed_link {
                edit_status(
                    ctx,
                    reply_peer,
                    &status_msg,
                    "🔄 <code>Referensi media kedaluwarsa, memperbarui &amp; mencoba ulang...</code>",
                )
                .await;
                if let Ok((fresh_peer, fresh_msg)) = fetch_message_from_link(ctx.client, link).await {
                    let retry_task_id = format!("{task_id}-retry");
                    res = if media_group {
                        execute_copy_media_group(
                            ctx.mgr.copy_engine(),
                            ctx.client,
                            fresh_peer,
                            &fresh_msg,
                            dest_peer,
                            reply_to_id,
                            Some(reply_peer),
                            Some(&status_msg),
                            &retry_task_id,
                        )
                        .await
                    } else {
                        execute_copy_message(
                            ctx.mgr.copy_engine(),
                            ctx.client,
                            fresh_peer,
                            &fresh_msg,
                            dest_peer,
                            reply_to_id,
                            Some(reply_peer),
                            Some(&status_msg),
                            custom_thumb,
                            &retry_task_id,
                        )
                        .await
                    };
                }
            }
        }
    }

    match res {
        Ok(_) => {
            if save_to_me {
                edit_status(
                    ctx,
                    reply_peer,
                    &status_msg,
                    &format!(
                        "✅ <b>Saved content successfully!</b>\nCek <a href=\"tg://openmessage?user_id={}\">Saved Messages</a>.",
                        ctx.user_id
                    ),
                )
                .await;
            } else {
                delete_status(ctx, reply_peer, &status_msg).await;
            }
        }
        Err(e) => {
            warn!(task_id, error = %e, "Copy command failed");
            edit_status(
                ctx,
                reply_peer,
                &status_msg,
                &format!(
                    "❌ <b>Gagal copy:</b> <code>{}</code>",
                    escape_html(&e.to_string())
                ),
            )
            .await;
        }
    }
}

/// `.scopy <story_link> [me]` (Pro)
pub async fn cmd_scopy(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await {
        return;
    }

    let p = escape_html(&ctx.cmd.prefix);
    let Some(link_str) = ctx.cmd.args.first() else {
        ctx.reply_html(format!(
            "<b>Berikan link story!</b>\nContoh: <code>{p}scopy https://t.me/username/s/12</code>"
        ))
        .await;
        return;
    };

    let parsed_link = match TelegramLink::parse(link_str) {
        Ok(l) => l,
        Err(e) => {
            ctx.reply_html(format!("❌ {}", escape_html(&e.to_string())))
                .await;
            return;
        }
    };
    let TelegramLink::Story { username, story_id } = parsed_link else {
        ctx.reply_html("❌ Format link bukan link Story (<code>https://t.me/username/s/123</code>).")
            .await;
        return;
    };

    let Some(reply_peer) = ctx.current_peer_ref().await else {
        ctx.reply_html("❌ Tidak dapat menentukan chat saat ini.").await;
        return;
    };

    let save_to_me = ctx
        .cmd
        .args
        .get(1)
        .map(|a| a.eq_ignore_ascii_case("me") || a.eq_ignore_ascii_case("saved"))
        .unwrap_or(false);
    let dest_peer = if save_to_me {
        self_peer_ref()
    } else {
        reply_peer
    };
    let reply_to_id = if save_to_me { None } else { Some(ctx.msg.id()) };

    let task_id = format!("story-{}-{}", ctx.user_id, ctx.msg.id());
    let Some(status_msg) = send_status(ctx, reply_peer, "⏳ <code>Copying Story...</code>").await
    else {
        return;
    };

    match execute_copy_story(
        ctx.mgr.copy_engine(),
        ctx.client,
        &username,
        story_id,
        dest_peer,
        reply_to_id,
        Some(reply_peer),
        Some(&status_msg),
        &task_id,
    )
    .await
    {
        Ok(_) => {
            if save_to_me {
                edit_status(
                    ctx,
                    reply_peer,
                    &status_msg,
                    &format!(
                        "✅ <b>Story tersimpan!</b>\nCek <a href=\"tg://openmessage?user_id={}\">Saved Messages</a>.",
                        ctx.user_id
                    ),
                )
                .await;
            } else {
                delete_status(ctx, reply_peer, &status_msg).await;
            }
        }
        Err(e) => {
            edit_status(
                ctx,
                reply_peer,
                &status_msg,
                &format!(
                    "❌ <b>Gagal copy story:</b> <code>{}</code>",
                    escape_html(&e.to_string())
                ),
            )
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
        ctx.reply_html("❌ Tidak dapat menentukan chat saat ini.").await;
        return;
    };

    let dest_peer = if to_saved {
        if ctx
            .client
            .delete_messages(source_peer, &[ctx.msg.id()])
            .await
            .is_err()
        {
            let _ = ctx.msg.delete().await;
        }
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
        if to_saved { None } else { Some(source_peer) },
        None,
        None,
        &task_id,
    )
    .await
    {
        Ok(_) => {
            if !to_saved && ctx.cmd.args.first().is_some() {
                ctx.reply_html(format!(
                    "✅ Terkirim ke <code>{}</code>.",
                    escape_html(&ctx.cmd.args[0])
                ))
                .await;
            }
        }
        Err(e) => {
            let err_html = format!(
                "❌ Gagal send media: <code>{}</code>",
                escape_html(&e.to_string())
            );
            if to_saved {
                let _ = ctx
                    .client
                    .send_message(self_peer_ref(), InputMessage::new().html(err_html))
                    .await;
            } else {
                ctx.reply_html(err_html).await;
            }
        }
    }
}

pub async fn cmd_cancelcopy(ctx: &CommandContext<'_>) {
    let p = escape_html(&ctx.cmd.prefix);
    let Some(task_id) = ctx.cmd.args.first() else {
        ctx.reply_html(format!(
            "Usage: <code>{p}cancelcopy &lt;task_id&gt;</code>"
        ))
        .await;
        return;
    };
    let safe_id = escape_html(task_id);
    if ctx.mgr.copy_engine().cancel_task(task_id) {
        ctx.reply_html(format!(
            "✅ Transfer <code>{safe_id}</code> berhasil dibatalkan."
        ))
        .await;
    } else {
        ctx.reply_html(format!(
            "⚠️ Task <code>{safe_id}</code> tidak ditemukan atau sudah selesai."
        ))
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
        Err(e) => {
            ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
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
        Err(e) => {
            ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
    }
}

pub async fn cmd_vctitle(ctx: &CommandContext<'_>) {
    let p = escape_html(&ctx.cmd.prefix);
    if ctx.cmd.args_raw.is_empty() {
        ctx.reply_html(format!("<b>Usage:</b> <code>{p}vctitle halo semua</code>"))
            .await;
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
                escape_html(&ctx.cmd.args_raw)
            ))
            .await
        }
        Err(e) => {
            ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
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
            let p = escape_html(&ctx.cmd.prefix);
            ctx.reply_html(format!(
                "⚠️ Belum ada Voice Chat aktif di grup ini. Ketik <code>{p}startvc</code> dulu."
            ))
            .await;
            return;
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Gagal cek Voice Chat: <code>{}</code>",
                escape_html(&e.to_string())
            ))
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
            ctx.reply_html(format!(
                "❌ <b>Gagal join VC:</b> <code>{}</code>",
                escape_html(&e.to_string())
            ))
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

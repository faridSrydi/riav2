use crate::manager::ClientManager;
use crate::plugins::{escape_html, CommandContext};
use grammers_client::message::{InputMessage, Message};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MAX_CUSTOM_ANIM_FRAMES: usize = 30;

async fn play_frames(msg: &Message, cancel: &CancellationToken, frames: &[&str], interval_ms: u64) {
    if !msg.outgoing() {
        if let Some(last) = frames.last() {
            let _ = msg.reply(InputMessage::new().html(*last)).await;
        }
        return;
    }
    for frame in frames {
        if cancel.is_cancelled() {
            break;
        }
        let _ = msg.edit(InputMessage::new().html(*frame)).await;
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(interval_ms)) => {}
        }
    }
}

pub async fn cmd_quick_edit(ctx: &CommandContext<'_>, text: &str) {
    ctx.edit_or_reply_html(text).await;
}

pub async fn cmd_builtin_anim(ctx: &CommandContext<'_>, name: &str) {
    let cancel = ctx.cancel_token();
    match name {
        "hai" | "hay" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "<b>Hai, Assalamualaikum</b>",
                    "Kalian nungguin aku gak??",
                    "Ih ga mau 🤢",
                    "Gasukaa 😫",
                    "GELAYY 🤮",
                ],
                1000,
            )
            .await;
        }
        "lipkol" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "Eh...",
                    "Suara kamu ga jelas",
                    "Kayanya kalau call pribadi lebih jelas",
                    "Gamau nyoba?",
                ],
                1500,
            )
            .await;
        }
        "love" | "lope" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "❤️🧡💚💙💜",
                    "🧡💚💙💜❤️",
                    "💚💙💜❤️🧡",
                    "💙💜❤️🧡💚",
                    "💜❤️🧡💚💙",
                    "❤️🧡💚💙💜",
                ],
                800,
            )
            .await;
        }
        "sayang" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "I LOVEE YOUUU 💕",
                    "💝💘💓💗",
                    "💞💕💗💘",
                    "SAYANG KAMU 💝💖💘",
                    "SAYANG KAMU SELAMANYA 💕",
                ],
                750,
            )
            .await;
        }
        "cinta" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "Mencari cinta...",
                    "Connecting ke Server Cinta...",
                    "Mengirim Cintaku.. 25%\n█████▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒",
                    "Mengirim Cintaku.. 65%\n█████████████▒▒▒▒▒▒▒",
                    "Mengirim Cintaku.. 100%\n████████CINTAKU██████",
                    "Cintaku sekarang sepenuhnya terkirim padamu, I Love You 💞",
                ],
                1200,
            )
            .await;
        }
        "dino" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "DINOOOOSAURUSSSSS!",
                    "<code>🏃            🦖.</code>",
                    "<code>🏃   LARII    🦖.</code>",
                    "<code>🏃      🦖.</code>",
                    "<code>🏃  🦖.</code>",
                    "<code>🧎🦖</code>",
                    "Ending yang sangat <b>Membanggongkan</b>",
                ],
                700,
            )
            .await;
        }
        "heli" => {
            ctx.edit_or_reply_html(
                "<pre>▬▬▬.◙.▬▬▬\n\
                 ═▂▄▄▓▄▄▂\n\
                 ◢◤ █▀▀████▄▄▄▄◢◤\n\
                 █▄ █ █▄ ███▀▀▀▀▀▀▀╬\n\
                 ◥█████◤\n\
                 ══╩══╩══\n\
                 ╬═╬ Hallo Semuanya :)\n\
                 ╬═╬☻/\n\
                 ╬═╬/▌\n\
                 ╬═╬/ \\</pre>",
            )
            .await;
        }
        "babi" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "🐽 Ngok ngok...",
                    "_  _  _  _🐖💨",
                    "_  _🐖💨 _  _",
                    "🪨 _🐖💨",
                    "💥🔥",
                    "R.I.P",
                ],
                800,
            )
            .await;
        }
        "santet" => {
            play_frames(
                ctx.msg,
                &cancel,
                &[
                    "<code>Mengaktifkan Perintah Santet Online...</code>",
                    "<code>Mencari target...</code>",
                    "25% ████",
                    "50% ████████",
                    "85% █████████████",
                    "100% ████████████████",
                    "<b>Target Berhasil Tersantet Online 🥴</b>",
                ],
                800,
            )
            .await;
        }
        _ => {}
    }
}

// ==================== CUSTOM ANIMATIONS (.addanim / .delanim / .listanim / *name) ====================

pub async fn cmd_addanim(ctx: &CommandContext<'_>) {
    let Some(name) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.addanim &lt;nama&gt;</code> (balas ke pesan berisi baris animasi)")
            .await;
        return;
    };

    let mut steps: Vec<String> = if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    } else {
        ctx.msg
            .text()
            .lines()
            .skip(1)
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    };

    if steps.is_empty() {
        ctx.reply_html("⚠️ Berikan minimal 1 baris animasi (balas ke pesan atau tulis di baris baru).")
            .await;
        return;
    }
    if steps.len() > MAX_CUSTOM_ANIM_FRAMES {
        steps.truncate(MAX_CUSTOM_ANIM_FRAMES);
    }

    let key = name.to_ascii_lowercase();
    match ctx.mgr.db().add_animation(ctx.user_id, &key, &steps).await {
        Ok(_) => {
            ctx.mgr.hot_cache().add_anim_name(ctx.user_id, &key);
            let safe_name = escape_html(&key);
            ctx.reply_html(format!(
                "✅ Animasi <code>{safe_name}</code> disimpan ({} frame, maks {MAX_CUSTOM_ANIM_FRAMES}). Jalankan dengan <code>*{safe_name}</code>!",
                steps.len()
            ))
            .await;
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal simpan animasi: <code>{}</code>", escape_html(&e.to_string()))).await,
    }
}

pub async fn cmd_delanim(ctx: &CommandContext<'_>) {
    let Some(name) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.delanim &lt;nama&gt;</code>").await;
        return;
    };
    let key = name.to_ascii_lowercase();
    ctx.mgr.hot_cache().remove_anim_name(ctx.user_id, &key);
    let safe = escape_html(&key);
    match ctx.mgr.db().delete_animation(ctx.user_id, &key).await {
        Ok(true) => ctx.reply_html(format!("🗑️ Animasi <code>{safe}</code> dihapus.")).await,
        Ok(false) => ctx.reply_html(format!("⚠️ Animasi <code>{safe}</code> tidak ditemukan.")).await,
        Err(e) => ctx.reply_html(format!("❌ Gagal: <code>{}</code>", escape_html(&e.to_string()))).await,
    }
}

pub async fn cmd_listanim(ctx: &CommandContext<'_>) {
    let list = ctx
        .mgr
        .db()
        .get_all_animations(ctx.user_id)
        .await
        .unwrap_or_default();
    if list.is_empty() {
        ctx.reply_html("ℹ️ Belum ada custom animasi tersimpan.").await;
        return;
    }
    let body = list
        .iter()
        .map(|n| format!("• <code>*{}</code>", escape_html(n)))
        .collect::<Vec<_>>()
        .join("\n");
    ctx.reply_html(format!("<b>🎬 Daftar Custom Animasi ({}):</b>\n{body}", list.len()))
        .await;
}

/// Outgoing `*<name>` custom animation trigger (O(1) RAM hot-cache gate — zero DB hits on normal `*bold*` text!).
pub async fn handle_custom_anim_trigger(mgr: &ClientManager, owner_uid: i64, msg: &Message) -> bool {
    let text = msg.text().trim();
    if !text.starts_with('*') || text.len() < 2 {
        return false;
    }
    let anim_name = text[1..].split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if anim_name.is_empty() || !mgr.hot_cache().has_anim_name(owner_uid, &anim_name) {
        return false;
    }
    let Ok(Some(steps)) = mgr.db().get_animation(owner_uid, &anim_name).await else {
        return false;
    };

    let cancel = mgr.client_cancel_token(owner_uid).unwrap_or_default();
    for step in steps.into_iter().take(MAX_CUSTOM_ANIM_FRAMES) {
        if cancel.is_cancelled() {
            break;
        }
        if let Some(inner) = step.strip_prefix("sleep(").and_then(|s| s.strip_suffix(')')) {
            let secs = inner.trim().parse::<u64>().unwrap_or(1).min(15);
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
            }
        } else {
            let _ = msg.edit(InputMessage::new().text(&step)).await;
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(650)) => {}
            }
        }
    }
    true
}

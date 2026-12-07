use crate::manager::ClientManager;
use crate::plugins::{peer_id_to_bot_api_id, CommandContext};
use grammers_client::message::Message;
use grammers_client::peer::Peer;
use grammers_client::Client;
use rand::Rng;

const POPULAR_EMOJIS: &[&str] = &[
    "👍", "❤️", "🔥", "🥰", "👏", "🎉", "😂", "😭", "🤯", "🗿", "⚡", "🌟", "🤩", "😈",
];

fn normalize_target(raw: &str) -> String {
    raw.trim().trim_start_matches('@').to_ascii_lowercase()
}

pub async fn cmd_autoreact(ctx: &CommandContext<'_>) {
    if ctx.cmd.args.len() < 2 {
        ctx.reply_html(
            "<b>Format salah!</b>\n\
             Gunakan: <code>.autoreact &lt;target&gt; &lt;emoji/random&gt;</code>\n\
             Contoh: <code>.autoreact @username 👍,❤️</code> atau <code>.autoreact -100123456 random</code>",
        )
        .await;
        return;
    }

    let raw_target = &ctx.cmd.args[0];
    let target = normalize_target(raw_target);
    let emojis = ctx.cmd.args[1..].join(" ");

    match ctx.mgr.db().add_autoreact(ctx.user_id, &target, &emojis).await {
        Ok(_) => {
            ctx.mgr
                .hot_cache()
                .set_autoreact(ctx.user_id, target, emojis.clone());
            ctx.reply_html(format!(
                "✅ <b>Auto-React Aktif!</b>\n\
                 🎯 <b>Target:</b> <code>{raw_target}</code>\n\
                 ⚡ <b>Emoji:</b> <code>{emojis}</code>"
            ))
            .await;
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal simpan autoreact: <code>{e}</code>")).await,
    }
}

pub async fn cmd_delreact(ctx: &CommandContext<'_>) {
    let Some(raw_target) = ctx.cmd.args.first() else {
        ctx.reply_html("<b>Format salah!</b>\nGunakan: <code>.delreact &lt;target&gt;</code>")
            .await;
        return;
    };
    let target = normalize_target(raw_target);
    ctx.mgr.hot_cache().remove_autoreact(ctx.user_id, &target);
    match ctx.mgr.db().remove_autoreact(ctx.user_id, &target).await {
        Ok(true) => {
            ctx.reply_html(format!(
                "✅ <b>Auto-React dinonaktifkan untuk:</b> <code>{raw_target}</code>"
            ))
            .await
        }
        Ok(false) => {
            ctx.reply_html(format!(
                "❌ Target <code>{raw_target}</code> tidak ditemukan dalam daftar."
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal hapus autoreact: <code>{e}</code>")).await,
    }
}

pub async fn cmd_listreact(ctx: &CommandContext<'_>) {
    let targets = ctx
        .mgr
        .db()
        .get_all_autoreacts(ctx.user_id)
        .await
        .unwrap_or_default();
    if targets.is_empty() {
        ctx.reply_html("📝 <b>Daftar Auto-React kosong.</b>").await;
        return;
    }

    let mut text = String::from("📝 <b>Daftar Auto-React Aktif:</b>\n\n");
    for (target, emojis) in targets {
        if target.parse::<i64>().is_ok() {
            text.push_str(&format!("• <code>{target}</code> ➜ <code>{emojis}</code>\n"));
        } else {
            text.push_str(&format!("• @{target} ➜ <code>{emojis}</code>\n"));
        }
    }
    ctx.reply_html(text).await;
}

fn pick_emoji(cfg: &str) -> String {
    let mut rng = rand::rng();
    if cfg.eq_ignore_ascii_case("random") {
        let idx = rng.random_range(0..POPULAR_EMOJIS.len());
        return POPULAR_EMOJIS[idx].to_string();
    }
    if cfg.contains(',') {
        let choices: Vec<&str> = cfg
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if !choices.is_empty() {
            let idx = rng.random_range(0..choices.len());
            return choices[idx].to_string();
        }
    }
    cfg.trim().to_string()
}

/// Passive incoming message handler that automatically reacts to configured targets (O(1) RAM!).
pub async fn handle_incoming_autoreact(
    mgr: &ClientManager,
    client: &Client,
    owner_uid: i64,
    msg: &Message,
) {
    let sender_uid_str = msg.sender_id().map(|p| p.bare_id_unchecked().to_string());
    let sender_uname = match msg.sender() {
        Some(Peer::User(u)) => u.username().map(|s| s.to_ascii_lowercase()),
        _ => None,
    };
    let chat_id_str = peer_id_to_bot_api_id(msg.peer_id()).to_string();

    let Some(emojis_cfg) = mgr.hot_cache().match_autoreact(
        owner_uid,
        sender_uid_str.as_deref(),
        sender_uname.as_deref(),
        &chat_id_str,
    ) else {
        return;
    };

    let chosen = pick_emoji(&emojis_cfg);
    if let Ok(Some(peer_ref)) = msg.peer_ref().await {
        let _ = client.send_reactions(peer_ref, msg.id(), chosen).await;
    }
}

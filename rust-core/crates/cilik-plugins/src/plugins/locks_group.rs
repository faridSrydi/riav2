use crate::plugins::{escape_html, CommandContext};
use grammers_client::message::InputMessage;
use grammers_client::peer::{Peer, Role};
use grammers_session::types::{PeerKind, PeerRef};
use grammers_tl_types as tl;
use std::time::Instant;

fn default_unlocked_rights() -> tl::types::ChatBannedRights {
    tl::types::ChatBannedRights {
        view_messages: false,
        send_messages: false,
        send_media: false,
        send_stickers: false,
        send_gifs: false,
        send_games: false,
        send_inline: false,
        embed_links: false,
        send_polls: false,
        change_info: true,
        invite_users: false,
        pin_messages: true,
        manage_topics: true,
        send_photos: false,
        send_videos: false,
        send_roundvideos: false,
        send_audios: false,
        send_voices: false,
        send_docs: false,
        send_plain: false,
        edit_rank: false,
        send_reactions: false,
        manage_linked_peers: false,
        until_date: 0,
    }
}

fn all_locked_rights() -> tl::types::ChatBannedRights {
    tl::types::ChatBannedRights {
        view_messages: false,
        send_messages: true,
        send_media: true,
        send_stickers: true,
        send_gifs: true,
        send_games: true,
        send_inline: true,
        embed_links: true,
        send_polls: true,
        change_info: true,
        invite_users: true,
        pin_messages: true,
        manage_topics: true,
        send_photos: true,
        send_videos: true,
        send_roundvideos: true,
        send_audios: true,
        send_voices: true,
        send_docs: true,
        send_plain: true,
        edit_rank: true,
        send_reactions: true,
        manage_linked_peers: true,
        until_date: 0,
    }
}

fn current_default_rights(peer: Option<&Peer>) -> tl::types::ChatBannedRights {
    match peer {
        Some(Peer::Channel(ch)) => ch
            .raw
            .default_banned_rights
            .as_ref()
            .map(|r| match r {
                tl::enums::ChatBannedRights::Rights(inner) => inner.clone(),
            })
            .unwrap_or_else(default_unlocked_rights),
        Some(Peer::Group(g)) => match &g.raw {
            tl::enums::Chat::Chat(c) => c
                .default_banned_rights
                .as_ref()
                .map(|r| match r {
                    tl::enums::ChatBannedRights::Rights(inner) => inner.clone(),
                })
                .unwrap_or_else(default_unlocked_rights),
            _ => default_unlocked_rights(),
        },
        _ => default_unlocked_rights(),
    }
}

/// Fetch fresh `default_banned_rights` directly from Telegram so `.lock`/`.unlock` never resets other locks!
async fn fetch_fresh_default_rights(ctx: &CommandContext<'_>, peer_ref: PeerRef) -> tl::types::ChatBannedRights {
    match peer_ref.id.kind() {
        PeerKind::Channel => {
            if let Ok(tl::enums::messages::Chats::Chats(chats)) = ctx
                .client
                .invoke(&tl::functions::channels::GetChannels {
                    id: vec![peer_ref.into()],
                })
                .await
            {
                if let Some(tl::enums::Chat::Channel(ch)) = chats.chats.first() {
                    if let Some(tl::enums::ChatBannedRights::Rights(r)) = &ch.default_banned_rights {
                        return r.clone();
                    }
                }
            }
        }
        PeerKind::Chat => {
            if let Ok(tl::enums::messages::Chats::Chats(chats)) = ctx
                .client
                .invoke(&tl::functions::messages::GetChats {
                    id: vec![peer_ref.id.bare_id_unchecked()],
                })
                .await
            {
                if let Some(tl::enums::Chat::Chat(c)) = chats.chats.first() {
                    if let Some(tl::enums::ChatBannedRights::Rights(r)) = &c.default_banned_rights {
                        return r.clone();
                    }
                }
            }
        }
        _ => {}
    }
    current_default_rights(ctx.msg.peer())
}

/// `.lock <param>` / `.unlock <param>` — Manage group default chat permissions.
pub async fn cmd_lock(ctx: &CommandContext<'_>, lock: bool) {
    let Some(param) = ctx.cmd.args.first().map(|s| s.to_ascii_lowercase()) else {
        ctx.reply_html(
            "Usage: <code>.lock &lt;param&gt;</code> atau <code>.unlock &lt;param&gt;</code>\n\
             Parameter: <code>msg</code>, <code>media</code>, <code>stickers</code>, <code>gifs</code>, \
             <code>games</code>, <code>inline</code>, <code>url</code>, <code>polls</code>, \
             <code>info</code>, <code>invite</code>, <code>pin</code>, <code>all</code>",
        )
        .await;
        return;
    };

    let Some(peer_ref) = ctx.current_peer_ref().await else {
        return;
    };
    if peer_ref.id.kind() == PeerKind::User {
        ctx.reply_html("⚠️ Perintah ini hanya untuk grup.").await;
        return;
    }

    let mut rights = if param == "all" {
        if lock {
            all_locked_rights()
        } else {
            default_unlocked_rights()
        }
    } else {
        let mut cur = fetch_fresh_default_rights(ctx, peer_ref).await;
        match param.as_str() {
            "msg" | "messages" => {
                cur.send_messages = lock;
                cur.send_plain = lock;
            }
            "media" => {
                cur.send_media = lock;
                cur.send_photos = lock;
                cur.send_videos = lock;
                cur.send_audios = lock;
                cur.send_docs = lock;
                cur.send_voices = lock;
                cur.send_roundvideos = lock;
            }
            "stickers" => cur.send_stickers = lock,
            "gifs" => cur.send_gifs = lock,
            "games" => cur.send_games = lock,
            "inline" => cur.send_inline = lock,
            "url" | "webprev" => cur.embed_links = lock,
            "polls" => cur.send_polls = lock,
            "info" => cur.change_info = lock,
            "invite" => cur.invite_users = lock,
            "pin" => cur.pin_messages = lock,
            _ => {
                ctx.reply_html("⚠️ Parameter tidak valid. Ketik <code>.lock</code> untuk melihat daftar parameter.")
                    .await;
                return;
            }
        }
        cur
    };
    rights.until_date = 0;

    match ctx
        .client
        .invoke(&tl::functions::messages::EditChatDefaultBannedRights {
            peer: peer_ref.into(),
            banned_rights: tl::enums::ChatBannedRights::Rights(rights),
        })
        .await
    {
        Ok(_) => {
            let verb = if lock { "🔐 Dikunci" } else { "🔓 Dibuka" };
            ctx.reply_html(format!("{verb}: <code>{param}</code>")).await;
        }
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal mengubah izin grup: <code>{e}</code>"))
                .await;
        }
    }
}

/// `.locks` — Inspect current group permission locks.
pub async fn cmd_locks(ctx: &CommandContext<'_>) {
    if ctx.msg.peer_id().kind() == PeerKind::User {
        ctx.reply_html("⚠️ Perintah ini hanya untuk grup.").await;
        return;
    }
    let r = current_default_rights(ctx.msg.peer());
    let flag = |locked: bool| if locked { "🔒 Locked" } else { "✅ Allowed" };
    let msg = format!(
        "<b>🔐 Status Izin Grup</b>\n\n\
         • Messages: {}\n\
         • Media: {}\n\
         • Stickers: {}\n\
         • GIFs: {}\n\
         • Inline: {}\n\
         • Web Preview: {}\n\
         • Polls: {}\n\
         • Invite Users: {}\n\
         • Pin Messages: {}\n\
         • Change Info: {}",
        flag(r.send_messages),
        flag(r.send_media),
        flag(r.send_stickers),
        flag(r.send_gifs),
        flag(r.send_inline),
        flag(r.embed_links),
        flag(r.send_polls),
        flag(r.invite_users),
        flag(r.pin_messages),
        flag(r.change_info),
    );
    ctx.reply_html(msg).await;
}

/// `.staff` / `.admins` — List group creator and administrators.
pub async fn cmd_staff(ctx: &CommandContext<'_>) {
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    if chat.id.kind() == PeerKind::User {
        ctx.reply_html("⚠️ Perintah ini hanya untuk grup.").await;
        return;
    }

    let mut iter = ctx
        .client
        .iter_participants(chat)
        .filter(tl::enums::ChannelParticipantsFilter::ChannelParticipantsAdmins);

    let mut owners = Vec::new();
    let mut admins = Vec::new();

    while let Ok(Some(part)) = iter.next().await {
        let uid = part.user.id().bare_id_unchecked();
        let name = escape_html(&part.user.full_name());
        let mention = format!("<a href=\"tg://user?id={uid}\">{name}</a>");
        match part.role {
            Role::Creator(c) => {
                if let Some(rank) = c.rank() {
                    owners.push(format!("• {mention} — <i>{}</i>", escape_html(rank)));
                } else {
                    owners.push(format!("• {mention}"));
                }
            }
            Role::Admin(a) => {
                if let Some(rank) = a.rank() {
                    admins.push(format!("• {mention} — <i>{}</i>", escape_html(rank)));
                } else {
                    admins.push(format!("• {mention}"));
                }
            }
            _ => {}
        }
    }

    let mut out = String::from("<b>👑 STAFF GRUP</b>\n\n");
    if !owners.is_empty() {
        out.push_str("<b>👑 Owner:</b>\n");
        out.push_str(&owners.join("\n"));
        out.push_str("\n\n");
    }
    if !admins.is_empty() {
        out.push_str(&format!("<b>👮 Admin ({}):</b>\n", admins.len()));
        out.push_str(&admins.join("\n"));
    } else if owners.is_empty() {
        out.push_str("<i>Tidak ditemukan daftar admin.</i>");
    }
    ctx.reply_html(out).await;
}

/// `.invite @user1 @user2` — Invite user(s) into the current group/supergroup.
pub async fn cmd_invite(ctx: &CommandContext<'_>) {
    if ctx.cmd.args.is_empty() {
        ctx.reply_html("Usage: <code>.invite @username1 @username2</code>")
            .await;
        return;
    }
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };

    let mut users_to_invite = Vec::new();
    for raw in &ctx.cmd.args {
        let clean = raw.trim_start_matches('@');
        if let Ok(Some(peer)) = ctx.client.resolve_username(clean).await {
            if let Ok(Some(pref)) = peer.to_ref().await {
                users_to_invite.push(pref);
            }
        }
    }

    if users_to_invite.is_empty() {
        ctx.reply_html("❌ Tidak ada user yang berhasil ditemukan.").await;
        return;
    }

    let count = users_to_invite.len();
    let res = match chat.id.kind() {
        PeerKind::Channel => {
            let input_users: Vec<tl::enums::InputUser> =
                users_to_invite.into_iter().map(Into::into).collect();
            ctx.client
                .invoke(&tl::functions::channels::InviteToChannel {
                    channel: chat.into(),
                    users: input_users,
                })
                .await
                .map(|_| ())
        }
        PeerKind::Chat => {
            let mut last_res = Ok(());
            for u in users_to_invite {
                if let Err(e) = ctx
                    .client
                    .invoke(&tl::functions::messages::AddChatUser {
                        chat_id: chat.id.bare_id_unchecked(),
                        user_id: u.into(),
                        fwd_limit: 50,
                    })
                    .await
                {
                    last_res = Err(e);
                }
            }
            last_res
        }
        PeerKind::User => {
            ctx.reply_html("⚠️ Perintah ini hanya untuk grup.").await;
            return;
        }
    };

    match res {
        Ok(_) => {
            ctx.reply_html(format!(
                "✅ Berhasil mengundang <b>{count}</b> pengguna ke grup ini."
            ))
            .await
        }
        Err(e) => ctx.reply_html(format!("❌ Gagal mengundang pengguna: <code>{e}</code>")).await,
    }
}

/// `.stats` — Count dialogs by type (Private, Bots, Groups, Supergroups, Channels).
pub async fn cmd_stats(ctx: &CommandContext<'_>) {
    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("📊 <code>Menghitung statistik akun...</code>"))
        .await
    else {
        return;
    };

    let started = Instant::now();
    let mut users = 0usize;
    let mut bots = 0usize;
    let mut groups = 0usize;
    let mut supergroups = 0usize;
    let mut channels = 0usize;

    let mut dialogs = ctx.client.iter_dialogs();
    while let Ok(Some(d)) = dialogs.next().await {
        match d.peer() {
            Peer::User(u) => {
                if u.is_bot() {
                    bots += 1;
                } else {
                    users += 1;
                }
            }
            Peer::Group(_) => groups += 1,
            Peer::Channel(ch) => {
                if ch.raw.megagroup {
                    supergroups += 1;
                } else {
                    channels += 1;
                }
            }
            _ => groups += 1,
        }
    }

    let elapsed = started.elapsed().as_secs_f32();
    let _ = status
        .edit(InputMessage::new().html(format!(
            "📊 <b>Statistik Akun</b>\n\n\
             • <b>Private Chats:</b> <code>{users}</code>\n\
             • <b>Bots:</b> <code>{bots}</code>\n\
             • <b>Groups:</b> <code>{groups}</code>\n\
             • <b>Supergroups:</b> <code>{supergroups}</code>\n\
             • <b>Channels:</b> <code>{channels}</code>\n\
             • <b>Total Dialogs:</b> <code>{}</code>\n\
             ⏱ <i>Waktu: {elapsed:.2}s</i>",
            users + bots + groups + supergroups + channels
        )))
        .await;
}

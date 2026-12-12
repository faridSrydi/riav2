use crate::plugins::{escape_html, parse_flood_wait_secs, CommandContext};
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::Client;
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use grammers_tl_types as tl;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const MAX_PURGE_SPAN: i32 = 1_000;

struct ResolvedUser {
    id: i64,
    name: String,
    peer_ref: Option<PeerRef>,
}

enum AdminBanChat {
    Channel(PeerRef),
    BasicGroup(i64),
}

fn format_tl_user_name(u: &tl::types::User) -> String {
    let first = u.first_name.as_deref().unwrap_or("").trim();
    let last = u.last_name.as_deref().unwrap_or("").trim();
    let full = if last.is_empty() {
        first.to_string()
    } else if first.is_empty() {
        last.to_string()
    } else {
        format!("{first} {last}")
    };
    if full.is_empty() {
        u.username
            .as_deref()
            .map(|s| format!("@{s}"))
            .unwrap_or_else(|| u.id.to_string())
    } else {
        full
    }
}

async fn send_admin_status(ctx: &CommandContext<'_>, html: &str) -> Option<(Option<PeerRef>, Message)> {
    let peer = ctx.current_peer_ref().await;
    if let Some(pr) = peer {
        if let Ok(m) = ctx
            .client
            .send_message(pr, InputMessage::new().html(html).reply_to(Some(ctx.msg.id())))
            .await
        {
            return Some((Some(pr), m));
        }
        if let Ok(m) = ctx.client.send_message(pr, InputMessage::new().html(html)).await {
            return Some((Some(pr), m));
        }
    }
    ctx.msg
        .reply(InputMessage::new().html(html))
        .await
        .ok()
        .map(|m| (peer, m))
}

async fn edit_admin_status(
    client: &Client,
    status_peer: Option<PeerRef>,
    status_msg: &Message,
    html: &str,
) {
    if let Some(pr) = status_peer {
        if client
            .edit_message(pr, status_msg.id(), InputMessage::new().html(html))
            .await
            .is_ok()
        {
            return;
        }
    }
    let _ = status_msg.edit(InputMessage::new().html(html)).await;
}

/// Try locating a user by numeric ID across the current group's participants and recent dialogs.
async fn lookup_user_by_id(
    ctx: &CommandContext<'_>,
    target_uid: i64,
) -> Option<(String, PeerRef)> {
    let pid = PeerId::user(target_uid)?;

    // 1. Scan current group/channel participants if inside a group
    if let Some(chat_ref) = ctx.current_peer_ref().await {
        if chat_ref.id.kind() != PeerKind::User {
            let mut iter = ctx.client.iter_participants(chat_ref);
            let mut scanned = 0usize;
            while scanned < 200 {
                let Ok(Some(part)) = iter.next().await else {
                    break;
                };
                scanned += 1;
                if part.user.id() == pid {
                    let name = part.user.full_name();
                    if let Ok(Some(uref)) = part.user.to_ref().await {
                        return Some((
                            if name.trim().is_empty() {
                                target_uid.to_string()
                            } else {
                                name
                            },
                            uref,
                        ));
                    }
                }
            }
        }
    }

    // 2. Scan recent dialogs raw users list (Main + Archived)
    for folder_id in [None, Some(1)] {
        let req = tl::functions::messages::GetDialogs {
            exclude_pinned: false,
            folder_id,
            offset_date: 0,
            offset_id: 0,
            offset_peer: tl::enums::InputPeer::Empty,
            limit: 100,
            hash: 0,
        };
        let Ok(resp) = ctx.client.invoke(&req).await else {
            continue;
        };
        let users = match resp {
            tl::enums::messages::Dialogs::Dialogs(d) => d.users,
            tl::enums::messages::Dialogs::Slice(d) => d.users,
            tl::enums::messages::Dialogs::NotModified(_) => continue,
        };
        for u in users {
            if let tl::enums::User::User(raw) = u {
                if raw.id == target_uid {
                    let name = format_tl_user_name(&raw);
                    let pref = PeerRef {
                        id: pid,
                        auth: PeerAuth::from_hash(raw.access_hash.unwrap_or(0)),
                    };
                    return Some((name, pref));
                }
            }
        }
    }

    None
}

async fn resolve_target_user_info(ctx: &CommandContext<'_>) -> Option<ResolvedUser> {
    // 1. Replied message sender
    if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        let sender_uid = rep.sender_id().and_then(|p| {
            if p == PeerId::self_user() {
                Some(ctx.user_id)
            } else {
                p.bare_id()
            }
        });
        let cached_name = rep
            .sender()
            .and_then(|p| p.name())
            .unwrap_or("")
            .trim()
            .to_string();
        let cached_ref = rep.sender_ref().await.ok().flatten();

        if let Some(uid) = sender_uid {
            if cached_ref.is_some() {
                return Some(ResolvedUser {
                    id: uid,
                    name: if cached_name.is_empty() {
                        uid.to_string()
                    } else {
                        cached_name
                    },
                    peer_ref: cached_ref,
                });
            }
            if let Some((found_name, found_ref)) = lookup_user_by_id(ctx, uid).await {
                return Some(ResolvedUser {
                    id: uid,
                    name: if cached_name.is_empty() {
                        found_name
                    } else {
                        cached_name
                    },
                    peer_ref: Some(found_ref),
                });
            }
            return Some(ResolvedUser {
                id: uid,
                name: if cached_name.is_empty() {
                    uid.to_string()
                } else {
                    cached_name
                },
                peer_ref: PeerId::user(uid).map(|id| PeerRef {
                    id,
                    auth: PeerAuth::default(),
                }),
            });
        }
    }

    // 2. First command argument: numeric user_id OR @username / t.me/username
    let arg = ctx.cmd.args.first()?.trim();
    if arg.is_empty() {
        return None;
    }

    if let Ok(uid) = arg.parse::<i64>() {
        if uid <= 0 {
            return None;
        }
        if uid == ctx.user_id {
            let me_name = ctx
                .client
                .get_me()
                .await
                .ok()
                .map(|m| m.full_name())
                .unwrap_or_else(|| uid.to_string());
            return Some(ResolvedUser {
                id: uid,
                name: me_name,
                peer_ref: PeerId::user(uid).map(|id| PeerRef {
                    id,
                    auth: PeerAuth::default(),
                }),
            });
        }
        if let Some((name, pref)) = lookup_user_by_id(ctx, uid).await {
            return Some(ResolvedUser {
                id: uid,
                name,
                peer_ref: Some(pref),
            });
        }
        return Some(ResolvedUser {
            id: uid,
            name: uid.to_string(),
            peer_ref: PeerId::user(uid).map(|id| PeerRef {
                id,
                auth: PeerAuth::default(),
            }),
        });
    }

    let clean = arg
        .trim_start_matches("https://t.me/")
        .trim_start_matches("http://t.me/")
        .trim_start_matches("t.me/")
        .trim_start_matches('@')
        .trim_end_matches('/');
    if clean.is_empty() {
        return None;
    }

    let peer = ctx.client.resolve_username(clean).await.ok().flatten()?;
    if peer.id().kind() != PeerKind::User {
        return None;
    }
    let uid = peer.id().bare_id()?;
    let name = peer
        .name()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("@{clean}"));
    let peer_ref = peer.to_ref().await.ok().flatten();
    Some(ResolvedUser {
        id: uid,
        name,
        peer_ref,
    })
}

async fn resolve_target_user(ctx: &CommandContext<'_>) -> Option<PeerRef> {
    resolve_target_user_info(ctx).await.and_then(|u| u.peer_ref)
}

/// Collect all Groups, Supergroups, and Channels where the userbot is Creator or Admin with `ban_users`.
/// Pre-filtering via dialog flags avoids spamming `CHAT_ADMIN_REQUIRED` across non-admin chats!
async fn collect_admin_ban_targets(client: &Client) -> Vec<AdminBanChat> {
    let mut out = Vec::new();
    let mut seen_channels = HashSet::new();
    let mut seen_groups = HashSet::new();

    for (folder_id, max_pages) in [(None, 5usize), (Some(1), 3usize)] {
        let mut offset_date = 0i32;
        let mut offset_id = 0i32;
        let mut offset_peer = tl::enums::InputPeer::Empty;
        let mut exclude_pinned = false;

        for _ in 0..max_pages {
            let req = tl::functions::messages::GetDialogs {
                exclude_pinned,
                folder_id,
                offset_date,
                offset_id,
                offset_peer,
                limit: 100,
                hash: 0,
            };
            let Ok(resp) = client.invoke(&req).await else {
                break;
            };
            let (dialogs, messages, users, chats, is_last) = match resp {
                tl::enums::messages::Dialogs::Dialogs(d) => {
                    (d.dialogs, d.messages, d.users, d.chats, true)
                }
                tl::enums::messages::Dialogs::Slice(d) => {
                    let last = d.dialogs.len() < 100;
                    (d.dialogs, d.messages, d.users, d.chats, last)
                }
                tl::enums::messages::Dialogs::NotModified(_) => break,
            };

            for chat in &chats {
                match chat {
                    tl::enums::Chat::Channel(c) if !c.left => {
                        let can_ban = c.creator
                            || matches!(
                                &c.admin_rights,
                                Some(tl::enums::ChatAdminRights::Rights(r)) if r.ban_users
                            );
                        if can_ban && seen_channels.insert(c.id) {
                            if let (Some(pid), Some(hash)) = (PeerId::channel(c.id), c.access_hash)
                            {
                                out.push(AdminBanChat::Channel(PeerRef {
                                    id: pid,
                                    auth: PeerAuth::from_hash(hash),
                                }));
                            }
                        }
                    }
                    tl::enums::Chat::Chat(ch) if !ch.left && !ch.deactivated => {
                        let can_ban = ch.creator
                            || matches!(
                                &ch.admin_rights,
                                Some(tl::enums::ChatAdminRights::Rights(r)) if r.ban_users
                            );
                        if can_ban && seen_groups.insert(ch.id) {
                            out.push(AdminBanChat::BasicGroup(ch.id));
                        }
                    }
                    _ => {}
                }
            }

            if is_last || dialogs.is_empty() {
                break;
            }

            let last_peer = match dialogs.last() {
                Some(tl::enums::Dialog::Dialog(d)) => Some(&d.peer),
                Some(tl::enums::Dialog::Folder(d)) => Some(&d.peer),
                _ => None,
            };
            let Some(lp) = last_peer else {
                break;
            };
            let next_input_peer = match lp {
                tl::enums::Peer::User(pu) => users
                    .iter()
                    .find_map(|u| match u {
                        tl::enums::User::User(raw) if raw.id == pu.user_id => {
                            Some(tl::enums::InputPeer::User(tl::types::InputPeerUser {
                                user_id: raw.id,
                                access_hash: raw.access_hash.unwrap_or(0),
                            }))
                        }
                        _ => None,
                    })
                    .unwrap_or(tl::enums::InputPeer::Empty),
                tl::enums::Peer::Chat(pc) => {
                    tl::enums::InputPeer::Chat(tl::types::InputPeerChat {
                        chat_id: pc.chat_id,
                    })
                }
                tl::enums::Peer::Channel(pch) => chats
                    .iter()
                    .find_map(|c| match c {
                        tl::enums::Chat::Channel(raw) if raw.id == pch.channel_id => Some(
                            tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                                channel_id: raw.id,
                                access_hash: raw.access_hash.unwrap_or(0),
                            }),
                        ),
                        tl::enums::Chat::ChannelForbidden(raw) if raw.id == pch.channel_id => {
                            Some(tl::enums::InputPeer::Channel(
                                tl::types::InputPeerChannel {
                                    channel_id: raw.id,
                                    access_hash: raw.access_hash,
                                },
                            ))
                        }
                        _ => None,
                    })
                    .unwrap_or(tl::enums::InputPeer::Empty),
            };
            if matches!(next_input_peer, tl::enums::InputPeer::Empty) {
                break;
            }
            let (next_id, next_date) = messages
                .iter()
                .rev()
                .find_map(|m| match m {
                    tl::enums::Message::Message(raw) => Some((raw.id, raw.date)),
                    tl::enums::Message::Service(raw) => Some((raw.id, raw.date)),
                    _ => None,
                })
                .unwrap_or((0, 0));
            exclude_pinned = true;
            offset_id = next_id;
            offset_date = next_date;
            offset_peer = next_input_peer;
        }
    }

    out
}

/// Best-effort batch name lookup for `.listgban` from recent dialogs (zero per-user FloodWait).
async fn collect_known_user_names(client: &Client, target_ids: &[i64]) -> HashMap<i64, String> {
    let wanted: HashSet<i64> = target_ids.iter().copied().collect();
    let mut names = HashMap::new();
    if wanted.is_empty() {
        return names;
    }
    for folder_id in [None, Some(1)] {
        let req = tl::functions::messages::GetDialogs {
            exclude_pinned: false,
            folder_id,
            offset_date: 0,
            offset_id: 0,
            offset_peer: tl::enums::InputPeer::Empty,
            limit: 100,
            hash: 0,
        };
        let Ok(resp) = client.invoke(&req).await else {
            continue;
        };
        let users = match resp {
            tl::enums::messages::Dialogs::Dialogs(d) => d.users,
            tl::enums::messages::Dialogs::Slice(d) => d.users,
            tl::enums::messages::Dialogs::NotModified(_) => continue,
        };
        for u in users {
            if let tl::enums::User::User(raw) = u {
                if wanted.contains(&raw.id) {
                    names.insert(raw.id, format_tl_user_name(&raw));
                }
            }
        }
    }
    names
}

// ==================== GLOBAL BAN (`.gban`, `.ungban`, `.listgban`) ====================

pub async fn cmd_gban(ctx: &CommandContext<'_>) {
    let Some(target) = resolve_target_user_info(ctx).await else {
        ctx.reply_html("<b>Berikan userid/username atau reply!</b>")
            .await;
        return;
    };

    if target.id == ctx.user_id {
        ctx.reply_html("❌ Tidak bisa gban diri sendiri!").await;
        return;
    }
    if ctx.mgr.config().is_admin(target.id) || ctx.mgr.db().is_registered_seller(target.id).await {
        ctx.reply_html("❌ Tidak bisa gban pengguna ini!").await;
        return;
    }

    let Some(target_ref) = target.peer_ref else {
        ctx.reply_html("❌ Pengguna tidak ditemukan.").await;
        return;
    };

    let target_mention = format!(
        "<a href=\"tg://user?id={}\">{}</a>",
        target.id,
        escape_html(&target.name)
    );
    let Some((status_peer, status_msg)) = send_admin_status(
        ctx,
        &format!("<b>Banning {target_mention} Globally!</b>"),
    )
    .await
    else {
        return;
    };

    let _ = ctx.mgr.db().add_gban_user(ctx.user_id, target.id).await;

    let cancel = ctx.cancel_token();
    let admin_chats = collect_admin_ban_targets(ctx.client).await;
    let mut iso = 0usize;

    for admin_chat in admin_chats {
        if cancel.is_cancelled() {
            break;
        }
        match admin_chat {
            AdminBanChat::Channel(chat_ref) => {
                match ctx
                    .client
                    .set_banned_rights(chat_ref, target_ref)
                    .view_messages(false)
                    .await
                {
                    Ok(_) => iso += 1,
                    Err(e) => {
                        if let Some(secs) = parse_flood_wait_secs(&e.to_string()) {
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_secs(secs.min(30))) => {}
                            }
                            if ctx
                                .client
                                .set_banned_rights(chat_ref, target_ref)
                                .view_messages(false)
                                .await
                                .is_ok()
                            {
                                iso += 1;
                            }
                        }
                    }
                }
            }
            AdminBanChat::BasicGroup(chat_id) => {
                let req = tl::functions::messages::DeleteChatUser {
                    revoke_history: false,
                    chat_id,
                    user_id: target_ref.into(),
                };
                if ctx.client.invoke(&req).await.is_ok() {
                    iso += 1;
                }
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }

    let origin_title = if ctx.is_saved_messages() {
        "Saved Messages".to_string()
    } else {
        ctx.msg
            .peer()
            .and_then(|p| p.name())
            .filter(|s| !s.trim().is_empty())
            .map(escape_html)
            .unwrap_or_else(|| "Private Chat".to_string())
    };
    let origin_id = ctx.chat_id_signed();

    let admin_uid = ctx
        .msg
        .sender_id()
        .and_then(|p| {
            if p == PeerId::self_user() {
                Some(ctx.user_id)
            } else {
                p.bare_id()
            }
        })
        .unwrap_or(ctx.user_id);
    let admin_name = match ctx.msg.sender().and_then(|p| p.name()).filter(|s| !s.trim().is_empty()) {
        Some(n) => n.to_string(),
        None => ctx
            .client
            .get_me()
            .await
            .ok()
            .map(|m| m.full_name())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Admin".to_string()),
    };
    let admin_mention = format!(
        "<a href=\"tg://user?id={admin_uid}\">{}</a>",
        escape_html(&admin_name)
    );

    let ban_text = format!(
        "<i><b>New Global Ban</b></i>\n\
         <b>Origin:</b> {origin_title} [<code>{origin_id}</code>]\n\
         <b>Admin:</b> {admin_mention}\n\
         <b>Banned User:</b> {target_mention}\n\
         <b>Banned User ID:</b> <code>{}</code>\n\
         <b>Chats:</b> <code>{iso}</code>",
        target.id
    );
    edit_admin_status(ctx.client, status_peer, &status_msg, &ban_text).await;
}

pub async fn cmd_ungban(ctx: &CommandContext<'_>) {
    let Some(target) = resolve_target_user_info(ctx).await else {
        ctx.reply_html("<b>Berikan userid/username atau reply!</b>")
            .await;
        return;
    };

    let is_gbanned = ctx
        .mgr
        .db()
        .get_gban_users(ctx.user_id)
        .await
        .unwrap_or_default();
    if !is_gbanned.contains(&target.id) {
        ctx.reply_html("Pengguna ini tidak ada di list gban!").await;
        return;
    }

    let target_mention = format!(
        "<a href=\"tg://user?id={}\">{}</a>",
        target.id,
        escape_html(&target.name)
    );
    let Some((status_peer, status_msg)) = send_admin_status(
        ctx,
        &format!("<b>UnBanning {target_mention} Globally!</b>"),
    )
    .await
    else {
        return;
    };

    let _ = ctx.mgr.db().remove_gban_user(ctx.user_id, target.id).await;

    let mut iso = 0usize;
    if let Some(target_ref) = target.peer_ref {
        let cancel = ctx.cancel_token();
        let admin_chats = collect_admin_ban_targets(ctx.client).await;

        for admin_chat in admin_chats {
            if cancel.is_cancelled() {
                break;
            }
            if let AdminBanChat::Channel(chat_ref) = admin_chat {
                match ctx
                    .client
                    .set_banned_rights(chat_ref, target_ref)
                    .view_messages(true)
                    .send_messages(true)
                    .send_media(true)
                    .await
                {
                    Ok(_) => iso += 1,
                    Err(e) => {
                        if let Some(secs) = parse_flood_wait_secs(&e.to_string()) {
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_secs(secs.min(30))) => {}
                            }
                            if ctx
                                .client
                                .set_banned_rights(chat_ref, target_ref)
                                .view_messages(true)
                                .send_messages(true)
                                .send_media(true)
                                .await
                                .is_ok()
                            {
                                iso += 1;
                            }
                        }
                    }
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        }
    }

    let done_html = format!(
        "<b>Lifted {target_mention} Global Ban.</b> (<code>{iso}</code> chats)"
    );
    edit_admin_status(ctx.client, status_peer, &status_msg, &done_html).await;
}

pub async fn cmd_listgban(ctx: &CommandContext<'_>) {
    let list = ctx
        .mgr
        .db()
        .get_gban_users(ctx.user_id)
        .await
        .unwrap_or_default();
    if list.is_empty() {
        ctx.reply_html("Tidak ada <b>List Gban</b> yang tersimpan!")
            .await;
        return;
    }

    let known_names = collect_known_user_names(ctx.client, &list).await;
    let mut text = String::from("<b>Gbanned List :</b>\n\n");
    for (idx, gbl) in list.iter().enumerate() {
        let title = known_names
            .get(gbl)
            .map(|s| escape_html(s))
            .unwrap_or_else(|| "Unknown".to_string());
        text.push_str(&format!(
            "<b>{}. Name:</b> {title}\n<b>Id:</b> <code>{gbl}</code>\n\n",
            idx + 1
        ));
    }
    ctx.reply_html(text.trim_end()).await;
}

// ==================== STANDARD GROUP MODERATION ====================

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
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal pin: <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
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
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal unpin: <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
    }
}

pub async fn cmd_kick(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username/userid!</b>")
            .await;
        return;
    };
    match ctx.client.kick_participant(chat, target).await {
        Ok(_) => ctx.reply_html("👢 User berhasil di-kick dari grup.").await,
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal kick: <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
    }
}

pub async fn cmd_ban(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username/userid!</b>")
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
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal ban: <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
    }
}

pub async fn cmd_unban(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username/userid!</b>")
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
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal unban: <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
    }
}

pub async fn cmd_mute(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username/userid!</b>")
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
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal mute: <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
    }
}

pub async fn cmd_unmute(ctx: &CommandContext<'_>) {
    let (Some(chat), Some(target)) = (ctx.current_peer_ref().await, resolve_target_user(ctx).await)
    else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan @username/userid!</b>")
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
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal unmute: <code>{}</code>", escape_html(&e.to_string())))
                .await
        }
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
    let Some((status_peer, status)) =
        send_admin_status(ctx, "🧟 <code>Memindai akun terhapus (zombies)...</code>").await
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

    edit_admin_status(
        ctx.client,
        status_peer,
        &status,
        &format!(
            "🧹 <b>Pemindaian Zombies Selesai!</b>\n• <b>Dihapus:</b> <code>{kicked}</code>\n• <b>Gagal:</b> <code>{failed}</code>"
        ),
    )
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
            Err(e) => {
                ctx.reply_html(format!("❌ Gagal join: <code>{}</code>", escape_html(&e.to_string())))
                    .await
            }
        }
        return;
    }

    let clean = arg.trim_start_matches('@').trim_start_matches("https://t.me/");
    match ctx.client.resolve_username(clean).await {
        Ok(Some(peer)) => {
            if let Ok(Some(pref)) = peer.to_ref().await {
                match ctx.client.join_chat(pref).await {
                    Ok(_) => ctx.reply_html(format!("✅ Berhasil bergabung ke <code>@{clean}</code>!")).await,
                    Err(e) => {
                        ctx.reply_html(format!("❌ Gagal join: <code>{}</code>", escape_html(&e.to_string())))
                            .await
                    }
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
            if let Some(chat_id) = peer.id.bare_id() {
                let _ = ctx
                    .client
                    .invoke(&tl::functions::messages::DeleteChatUser {
                        revoke_history: false,
                        chat_id,
                        user_id: tl::enums::InputUser::UserSelf,
                    })
                    .await;
            }
        }
        _ => {}
    }
}

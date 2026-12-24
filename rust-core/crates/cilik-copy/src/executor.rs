use crate::media_pool::MediaClientContext;
use crate::parser::TelegramLink;
use crate::pipeline::{CopyEngine, LocationRefreshFn, TransferProgress};
use anyhow::{anyhow, Context, Result};
use grammers_client::message::{InputMessage, Message};
use grammers_client::Client;
use grammers_mtsender::{InvocationError, RpcError};
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use grammers_tl_types as tl;
use rand::Rng;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Extracted downloadable media descriptor from a raw Telegram `MessageMedia`.
#[derive(Debug, Clone)]
pub enum ExtractedMedia {
    Photo {
        location: tl::enums::InputFileLocation,
        dc_id: i32,
        size: u64,
        spoiler: bool,
    },
    Document {
        location: tl::enums::InputFileLocation,
        dc_id: i32,
        size: u64,
        mime_type: String,
        file_name: String,
        attributes: Vec<tl::enums::DocumentAttribute>,
        is_video: bool,
        is_voice: bool,
        spoiler: bool,
        thumb_loc: Option<(tl::enums::InputFileLocation, i32)>,
    },
}

struct ParentTaskGuard<'a> {
    engine: &'a CopyEngine,
    task_id: String,
}

impl Drop for ParentTaskGuard<'_> {
    fn drop(&mut self) {
        self.engine.unregister_task(&self.task_id);
    }
}

/// Check if a raw Telegram message is restricted (`noforwards`) or self-destructing (`ttl_period` / `ttl_seconds`).
fn is_message_restricted(raw: &tl::enums::Message) -> bool {
    let tl::enums::Message::Message(m) = raw else {
        return false;
    };
    if m.noforwards || m.ttl_period.is_some() {
        return true;
    }
    match m.media.as_ref() {
        Some(tl::enums::MessageMedia::Photo(mp)) => mp.ttl_seconds.is_some(),
        Some(tl::enums::MessageMedia::Document(md)) => md.ttl_seconds.is_some(),
        _ => false,
    }
}

/// Resilient MTProto RPC wrapper that automatically sleeps & resumes on `FLOOD_WAIT` / `SLOWMODE_WAIT`
/// (up to 300s, respecting `.cancelcopy`) and retries transient Telegram 5xx / I/O hiccups.
async fn invoke_rpc_resilient<R: tl::RemoteCall>(
    client: &Client,
    cancel: Option<&CancellationToken>,
    req: &R,
) -> std::result::Result<R::Return, InvocationError> {
    let dummy = CancellationToken::new();
    let tok = cancel.unwrap_or(&dummy);
    let mut transient_attempts = 0usize;
    let mut flood_attempts = 0usize;

    loop {
        if tok.is_cancelled() {
            return Err(InvocationError::Dropped("cancelled by user"));
        }

        let res = tokio::select! {
            _ = tok.cancelled() => return Err(InvocationError::Dropped("cancelled by user")),
            r = client.invoke(req) => r,
        };

        match res {
            Ok(val) => return Ok(val),
            Err(InvocationError::Rpc(rpc_err)) => {
                if matches!(
                    rpc_err.name.as_str(),
                    "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "SLOWMODE_WAIT"
                ) && flood_attempts < 8
                {
                    flood_attempts += 1;
                    let wait_secs = (rpc_err.value.unwrap_or(5) as u64 + 1).min(300);
                    warn!(
                        rpc_name = %rpc_err.name,
                        wait_secs,
                        "FloodWait on control RPC — sleeping and retrying"
                    );
                    tokio::select! {
                        _ = tok.cancelled() => return Err(InvocationError::Dropped("cancelled during FloodWait")),
                        _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                    }
                    continue;
                }
                if rpc_err.code >= 500 && transient_attempts < 4 {
                    transient_attempts += 1;
                    let backoff = Duration::from_millis(600 * (1u64 << (transient_attempts - 1)));
                    warn!(
                        code = rpc_err.code,
                        name = %rpc_err.name,
                        transient_attempts,
                        "Transient 5xx Telegram RPC error — retrying"
                    );
                    tokio::select! {
                        _ = tok.cancelled() => return Err(InvocationError::Dropped("cancelled")),
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    continue;
                }
                return Err(InvocationError::Rpc(rpc_err));
            }
            Err(err @ (InvocationError::Io(_) | InvocationError::Transport(_)))
                if transient_attempts < 4 =>
            {
                transient_attempts += 1;
                let backoff = Duration::from_millis(600 * (1u64 << (transient_attempts - 1)));
                warn!(error = %err, transient_attempts, "Transient I/O error on control RPC — retrying");
                tokio::select! {
                    _ = tok.cancelled() => return Err(InvocationError::Dropped("cancelled")),
                    _ = tokio::time::sleep(backoff) => {}
                }
            }
            Err(other) => return Err(other),
        }
    }
}

async fn get_messages_by_id_resilient(
    client: &Client,
    cancel: Option<&CancellationToken>,
    peer: PeerRef,
    ids: &[i32],
) -> Result<Vec<Option<Message>>> {
    let dummy = CancellationToken::new();
    let tok = cancel.unwrap_or(&dummy);
    let mut attempt = 0usize;
    let mut flood_waits = 0usize;

    loop {
        if tok.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }
        let res = tokio::select! {
            _ = tok.cancelled() => return Err(anyhow!("Dibatalkan.")),
            r = client.get_messages_by_id(peer, ids) => r,
        };
        match res {
            Ok(msgs) => return Ok(msgs),
            Err(InvocationError::Rpc(RpcError {
                ref name, value, ..
            })) if matches!(
                name.as_str(),
                "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "SLOWMODE_WAIT"
            ) && flood_waits < 8 =>
            {
                flood_waits += 1;
                let wait_secs = (value.unwrap_or(5) as u64 + 1).min(300);
                warn!(wait_secs, "FloodWait on get_messages_by_id — sleeping");
                tokio::select! {
                    _ = tok.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                    _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                }
            }
            Err(e) => {
                attempt += 1;
                if attempt >= 4 {
                    return Err(anyhow!("Gagal mengambil pesan dari sumber: {e}"));
                }
                tokio::select! {
                    _ = tok.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    _ = tokio::time::sleep(Duration::from_millis(600 * attempt as u64)) => {}
                }
            }
        }
    }
}

async fn send_text_resilient(
    client: &Client,
    cancel: Option<&CancellationToken>,
    dest_peer: PeerRef,
    text: String,
    entities: Vec<tl::enums::MessageEntity>,
    reply_to_id: Option<i32>,
) -> Result<()> {
    let dummy = CancellationToken::new();
    let tok = cancel.unwrap_or(&dummy);
    let mut attempt = 0usize;
    let mut flood_waits = 0usize;

    loop {
        if tok.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }
        let mut im = InputMessage::new().text(text.clone());
        if !entities.is_empty() {
            im = im.fmt_entities(entities.clone());
        }
        if let Some(rid) = reply_to_id {
            im = im.reply_to(Some(rid));
        }

        let res = tokio::select! {
            _ = tok.cancelled() => return Err(anyhow!("Dibatalkan.")),
            r = client.send_message(dest_peer, im) => r,
        };
        match res {
            Ok(_) => return Ok(()),
            Err(InvocationError::Rpc(RpcError {
                ref name, value, ..
            })) if matches!(
                name.as_str(),
                "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "SLOWMODE_WAIT"
            ) && flood_waits < 8 =>
            {
                flood_waits += 1;
                let wait_secs = (value.unwrap_or(5) as u64 + 1).min(300);
                warn!(wait_secs, "FloodWait on send_message — sleeping");
                tokio::select! {
                    _ = tok.cancelled() => return Err(anyhow!("Dibatalkan saat FloodWait.")),
                    _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                }
            }
            Err(e) => {
                attempt += 1;
                if attempt >= 4 {
                    return Err(anyhow!("Gagal mengirim salinan pesan teks: {e}"));
                }
                tokio::select! {
                    _ = tok.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    _ = tokio::time::sleep(Duration::from_millis(600 * attempt as u64)) => {}
                }
            }
        }
    }
}

/// Reliable status message editor that prefers `client.edit_message(peer, msg_id, ...)`
/// so edits always succeed in PMs, Saved Messages, Groups, and Channels.
async fn edit_status_html(
    client: &Client,
    status_peer: Option<PeerRef>,
    status_msg: Option<&Message>,
    html: String,
) {
    if let (Some(peer), Some(m)) = (status_peer, status_msg) {
        if client
            .edit_message(peer, m.id(), InputMessage::new().html(html.clone()))
            .await
            .is_ok()
        {
            return;
        }
    }
    if let Some(m) = status_msg {
        let _ = m.edit(InputMessage::new().html(html)).await;
    }
}

/// Inspect a raw Telegram `Message` and extract its downloadable media metadata.
pub fn extract_media_from_raw(raw: &tl::enums::Message) -> Option<ExtractedMedia> {
    let tl::enums::Message::Message(msg) = raw else {
        return None;
    };
    let media = msg.media.as_ref()?;
    extract_from_message_media(media)
}

pub fn extract_from_message_media(media: &tl::enums::MessageMedia) -> Option<ExtractedMedia> {
    match media {
        tl::enums::MessageMedia::Photo(mp) => {
            let tl::enums::Photo::Photo(photo) = mp.photo.as_ref()? else {
                return None;
            };
            let mut best_type = String::new();
            let mut best_size: u64 = 0;
            for sz in &photo.sizes {
                match sz {
                    tl::enums::PhotoSize::Size(s) => {
                        if s.size as u64 >= best_size || best_type.is_empty() {
                            best_size = s.size as u64;
                            best_type = s.r#type.clone();
                        }
                    }
                    tl::enums::PhotoSize::Progressive(p) => {
                        let max_sz = p.sizes.last().copied().unwrap_or(0) as u64;
                        if max_sz >= best_size || best_type.is_empty() {
                            best_size = max_sz;
                            best_type = p.r#type.clone();
                        }
                    }
                    _ => {}
                }
            }
            if best_type.is_empty() {
                return None;
            }
            Some(ExtractedMedia::Photo {
                location: tl::enums::InputFileLocation::InputPhotoFileLocation(
                    tl::types::InputPhotoFileLocation {
                        id: photo.id,
                        access_hash: photo.access_hash,
                        file_reference: photo.file_reference.clone(),
                        thumb_size: best_type,
                    },
                ),
                dc_id: photo.dc_id,
                size: best_size,
                spoiler: mp.spoiler,
            })
        }
        tl::enums::MessageMedia::Document(md) => {
            let tl::enums::Document::Document(doc) = md.document.as_ref()? else {
                return None;
            };
            let mut file_name = String::new();
            let mut is_video = false;
            let mut is_voice = false;
            for attr in &doc.attributes {
                match attr {
                    tl::enums::DocumentAttribute::Filename(f) => file_name = f.file_name.clone(),
                    tl::enums::DocumentAttribute::Video(_) => is_video = true,
                    tl::enums::DocumentAttribute::Audio(a) if a.voice => is_voice = true,
                    _ => {}
                }
            }
            if file_name.is_empty() {
                let ext = doc
                    .mime_type
                    .split('/')
                    .nth(1)
                    .unwrap_or("bin")
                    .split(';')
                    .next()
                    .unwrap_or("bin");
                file_name = format!("cilik_{}.{ext}", doc.id);
            }

            // Pick sharpest downloadable thumbnail (Size or Progressive <= 256 KiB)
            let thumb_loc = doc.thumbs.as_ref().and_then(|thumbs| {
                let mut best_thumb: Option<(String, u64)> = None;
                for sz in thumbs {
                    let cand = match sz {
                        tl::enums::PhotoSize::Size(s) => {
                            Some((s.r#type.clone(), s.size.max(0) as u64))
                        }
                        tl::enums::PhotoSize::Progressive(p) => {
                            let m = p.sizes.last().copied().unwrap_or(0).max(0) as u64;
                            Some((p.r#type.clone(), m))
                        }
                        _ => None,
                    };
                    if let Some((t_type, t_sz)) = cand {
                        if t_sz <= 256 * 1024
                            && best_thumb.as_ref().map(|(_, b)| t_sz >= *b).unwrap_or(true)
                        {
                            best_thumb = Some((t_type, t_sz));
                        }
                    }
                }
                best_thumb.map(|(t_type, _)| {
                    (
                        tl::enums::InputFileLocation::InputDocumentFileLocation(
                            tl::types::InputDocumentFileLocation {
                                id: doc.id,
                                access_hash: doc.access_hash,
                                file_reference: doc.file_reference.clone(),
                                thumb_size: t_type,
                            },
                        ),
                        doc.dc_id,
                    )
                })
            });

            Some(ExtractedMedia::Document {
                location: tl::enums::InputFileLocation::InputDocumentFileLocation(
                    tl::types::InputDocumentFileLocation {
                        id: doc.id,
                        access_hash: doc.access_hash,
                        file_reference: doc.file_reference.clone(),
                        thumb_size: String::new(),
                    },
                ),
                dc_id: doc.dc_id,
                size: doc.size.max(0) as u64,
                mime_type: doc.mime_type.clone(),
                file_name,
                attributes: doc.attributes.clone(),
                is_video,
                is_voice,
                spoiler: md.spoiler,
                thumb_loc,
            })
        }
        _ => None,
    }
}

fn make_message_location_refresher(
    client: &Client,
    peer: PeerRef,
    msg_id: i32,
    is_thumb: bool,
) -> LocationRefreshFn {
    let c = client.clone();
    Arc::new(move || {
        let c = c.clone();
        Box::pin(async move {
            let msgs = get_messages_by_id_resilient(&c, None, peer, &[msg_id]).await?;
            let msg = msgs
                .into_iter()
                .flatten()
                .next()
                .ok_or_else(|| {
                    anyhow!("Pesan #{msg_id} tidak ditemukan saat refresh referensi.")
                })?;
            let extracted = extract_media_from_raw(&msg.raw)
                .ok_or_else(|| anyhow!("Media tidak ditemukan pada pesan #{msg_id}."))?;
            match (extracted, is_thumb) {
                (ExtractedMedia::Photo { location, .. }, false) => Ok(location),
                (ExtractedMedia::Document { location, .. }, false) => Ok(location),
                (
                    ExtractedMedia::Document {
                        thumb_loc: Some((tloc, _)),
                        ..
                    },
                    true,
                ) => Ok(tloc),
                _ => Err(anyhow!("Thumbnail tidak ditemukan saat refresh referensi.")),
            }
        })
    })
}

fn make_story_location_refresher(
    client: &Client,
    peer: PeerRef,
    story_id: i32,
) -> LocationRefreshFn {
    let c = client.clone();
    Arc::new(move || {
        let c = c.clone();
        Box::pin(async move {
            let req = tl::functions::stories::GetStoriesById {
                peer: peer.into(),
                id: vec![story_id],
            };
            let tl::enums::stories::Stories::Stories(resp) = invoke_rpc_resilient(&c, None, &req)
                .await
                .map_err(|e| anyhow!("Gagal refresh story #{story_id}: {e}"))?;
            let story = resp
                .stories
                .into_iter()
                .find_map(|s| match s {
                    tl::enums::StoryItem::Item(item) => Some(item),
                    _ => None,
                })
                .ok_or_else(|| anyhow!("Story #{story_id} sudah tidak tersedia."))?;
            match extract_from_message_media(&story.media) {
                Some(ExtractedMedia::Photo { location, .. }) => Ok(location),
                Some(ExtractedMedia::Document { location, .. }) => Ok(location),
                None => Err(anyhow!("Media story #{story_id} kosong.")),
            }
        })
    })
}

fn extract_channel_peer_ref(
    chats: &[tl::enums::Chat],
    target_channel_id: i64,
    target_peer_id: PeerId,
    linked_candidates: &mut Vec<(i64, i64)>,
    seen_candidates: &mut HashSet<i64>,
) -> Option<PeerRef> {
    for chat in chats {
        match chat {
            tl::enums::Chat::Channel(c) => {
                if c.id == target_channel_id {
                    if let Some(hash) = c.access_hash {
                        return Some(PeerRef {
                            id: target_peer_id,
                            auth: PeerAuth::from_hash(hash),
                        });
                    }
                }
                if (c.has_link || c.linked_monoforum_id == Some(target_channel_id))
                    && seen_candidates.insert(c.id)
                {
                    if let Some(hash) = c.access_hash {
                        linked_candidates.push((c.id, hash));
                    }
                }
            }
            tl::enums::Chat::ChannelForbidden(cf) if cf.id == target_channel_id => {
                return Some(PeerRef {
                    id: target_peer_id,
                    auth: PeerAuth::from_hash(cf.access_hash),
                });
            }
            _ => {}
        }
    }
    None
}

/// Resolve a `PeerRef` for a private channel/supergroup ID (`t.me/c/<channel_id>/...`).
pub async fn resolve_private_channel_peer(client: &Client, channel_id: i64) -> Result<PeerRef> {
    let target = PeerId::channel(channel_id)
        .ok_or_else(|| anyhow!("Channel ID tidak valid: {channel_id}"))?;

    let mut linked_candidates: Vec<(i64, i64)> = Vec::new();
    let mut seen_candidates: HashSet<i64> = HashSet::new();

    // 1. Fast O(1) attempt via `channels.GetChannels`
    if let Ok(res) = invoke_rpc_resilient(
        client,
        None,
        &tl::functions::channels::GetChannels {
            id: vec![tl::enums::InputChannel::Channel(tl::types::InputChannel {
                channel_id,
                access_hash: 0,
            })],
        },
    )
    .await
    {
        if let Some(pref) = extract_channel_peer_ref(
            &res.chats(),
            channel_id,
            target,
            &mut linked_candidates,
            &mut seen_candidates,
        ) {
            return Ok(pref);
        }
    }

    // 2. Safe paginated raw `messages.GetDialogs` scan (Main + Archived folder_id=1, up to 2,500 dialogs)
    for folder_id in [None, Some(1)] {
        let mut offset_date = 0i32;
        let mut offset_id = 0i32;
        let mut offset_peer = tl::enums::InputPeer::Empty;
        let mut exclude_pinned = false;

        for _page in 0..25 {
            let req = tl::functions::messages::GetDialogs {
                exclude_pinned,
                folder_id,
                offset_date,
                offset_id,
                offset_peer,
                limit: 100,
                hash: 0,
            };
            let Ok(resp) = invoke_rpc_resilient(client, None, &req).await else {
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

            if let Some(pref) = extract_channel_peer_ref(
                &chats,
                channel_id,
                target,
                &mut linked_candidates,
                &mut seen_candidates,
            ) {
                return Ok(pref);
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

    // 3. Fallback for Channel Comment Threads (`?thread=...`): inspect linked discussion supergroups
    for (cand_id, cand_hash) in linked_candidates.into_iter().take(120) {
        let Ok(tl::enums::messages::ChatFull::Full(full)) = invoke_rpc_resilient(
            client,
            None,
            &tl::functions::channels::GetFullChannel {
                channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                    channel_id: cand_id,
                    access_hash: cand_hash,
                }),
            },
        )
        .await
        else {
            continue;
        };
        let mut dummy_vec = Vec::new();
        let mut dummy_set = HashSet::new();
        if let Some(pref) = extract_channel_peer_ref(
            &full.chats,
            channel_id,
            target,
            &mut dummy_vec,
            &mut dummy_set,
        ) {
            debug!(
                channel_id,
                parent_channel_id = cand_id,
                "Resolved linked discussion group via parent broadcast channel"
            );
            return Ok(pref);
        }
    }

    Err(anyhow!(
        "Channel/Grup privat `-100{channel_id}` tidak ditemukan di daftar chat, arsip, maupun grup komentar channel akun ini. Pastikan akun Telegram userbot ini sudah bergabung ke channel/grup tersebut."
    ))
}

/// Resolve a `TelegramLink` into `(PeerRef, Message)` with O(1) private-channel `PeerRef` caching
/// when `media_ctx` is provided (eliminates repeated `messages.GetDialogs` scans across consecutive copies).
pub async fn fetch_message_from_link_cached(
    client: &Client,
    media_ctx: Option<&MediaClientContext>,
    link: &TelegramLink,
) -> Result<(PeerRef, Message)> {
    if let (
        Some(mc),
        TelegramLink::PrivateMessage {
            channel_id,
            message_id,
            ..
        },
    ) = (media_ctx, link)
    {
        if let Some(cached_pref) = mc.cached_channel_peer(*channel_id) {
            match get_messages_by_id_resilient(client, None, cached_pref, &[*message_id]).await {
                Ok(msgs) => {
                    let msg = msgs.into_iter().flatten().next().ok_or_else(|| {
                        anyhow!("Pesan #{message_id} tidak ditemukan di `-100{channel_id}`.")
                    })?;
                    return Ok((cached_pref, msg));
                }
                Err(_) => {
                    mc.invalidate_channel_peer(*channel_id);
                }
            }
        }
        let pref = resolve_private_channel_peer(client, *channel_id).await?;
        mc.cache_channel_peer(*channel_id, pref);
        let msgs = get_messages_by_id_resilient(client, None, pref, &[*message_id]).await?;
        let msg = msgs.into_iter().flatten().next().ok_or_else(|| {
            anyhow!("Pesan #{message_id} tidak ditemukan di `-100{channel_id}`.")
        })?;
        return Ok((pref, msg));
    }
    fetch_message_from_link(client, link).await
}

/// Resolve a `TelegramLink` into `(PeerRef, Message)`.
pub async fn fetch_message_from_link(
    client: &Client,
    link: &TelegramLink,
) -> Result<(PeerRef, Message)> {
    match link {
        TelegramLink::PublicMessage {
            username,
            message_id,
            ..
        } => {
            let peer = client
                .resolve_username(username)
                .await?
                .ok_or_else(|| anyhow!("Username `@{username}` tidak ditemukan."))?;
            let pref = peer
                .to_ref()
                .await
                .map_err(|e| anyhow!("{e}"))?
                .ok_or_else(|| anyhow!("Tidak dapat mengambil PeerRef untuk `@{username}`."))?;
            let msgs = get_messages_by_id_resilient(client, None, pref, &[*message_id]).await?;
            let msg = msgs
                .into_iter()
                .flatten()
                .next()
                .ok_or_else(|| anyhow!("Pesan #{message_id} tidak ditemukan di `@{username}`."))?;
            Ok((pref, msg))
        }
        TelegramLink::PrivateMessage {
            channel_id,
            message_id,
            ..
        } => {
            let pref = resolve_private_channel_peer(client, *channel_id).await?;
            let msgs = get_messages_by_id_resilient(client, None, pref, &[*message_id]).await?;
            let msg = msgs.into_iter().flatten().next().ok_or_else(|| {
                anyhow!("Pesan #{message_id} tidak ditemukan di `-100{channel_id}`.")
            })?;
            Ok((pref, msg))
        }
        TelegramLink::Story { .. } => {
            Err(anyhow!("Gunakan `execute_copy_story` untuk link Story."))
        }
    }
}

/// End-to-end single-message copy (`.copy`, `.copyme`, `.send`, `.sendme`):
/// 1) Fast-path `messages.ForwardMessages(drop_author=true)` when unrestricted & no custom thumb
/// 2) Fallback to dedicated Multi-Socket Zero-Disk Pipelined Streaming for restricted channels,
///    self-destruct/timer media, or custom video thumbnails!
#[allow(clippy::too_many_arguments)]
pub async fn execute_copy_message(
    engine: &CopyEngine,
    client: &Client,
    media_ctx: Option<MediaClientContext>,
    source_peer: PeerRef,
    source_msg: &Message,
    dest_peer: PeerRef,
    reply_to_id: Option<i32>,
    status_peer: Option<PeerRef>,
    status_msg: Option<&Message>,
    custom_thumb_msg: Option<&Message>,
    task_id: &str,
) -> Result<()> {
    let is_restricted = is_message_restricted(&source_msg.raw);

    // 1. Fast Path: unrestricted message without custom thumbnail -> instant server-side copy!
    if !is_restricted && custom_thumb_msg.is_none() {
        let random_id: i64 = rand::rng().random();
        let fwd_req = tl::functions::messages::ForwardMessages {
            silent: false,
            background: false,
            with_my_score: false,
            drop_author: true,
            drop_media_captions: false,
            noforwards: false,
            allow_paid_floodskip: false,
            from_ephemeral: false,
            from_peer: source_peer.into(),
            id: vec![source_msg.id()],
            random_id: vec![random_id],
            to_peer: dest_peer.into(),
            top_msg_id: None,
            reply_to: reply_to_id.map(build_input_reply_to),
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            video_timestamp: None,
            allow_paid_stars: None,
            suggested_post: None,
        };
        match invoke_rpc_resilient(client, None, &fwd_req).await {
            Ok(_) => {
                debug!(task_id, "Fast-path copy (drop_author) succeeded");
                return Ok(());
            }
            Err(e) => {
                debug!(
                    task_id,
                    error = %e,
                    "Fast-path rejected, falling back to multi-socket pipelined stream"
                );
            }
        }
    }

    // 2. Restricted / Custom-Thumb Path
    let caption = source_msg.text().to_string();
    let entities = source_msg.fmt_entities().cloned().unwrap_or_default();

    let Some(extracted) = extract_media_from_raw(&source_msg.raw) else {
        if caption.is_empty() {
            return Err(anyhow!(
                "Pesan #{} tidak berisi teks atau media yang dapat disalin.",
                source_msg.id()
            ));
        }
        send_text_resilient(client, None, dest_peer, caption, entities, reply_to_id).await?;
        return Ok(());
    };

    let main_refresher =
        make_message_location_refresher(client, source_peer, source_msg.id(), false);
    let thumb_refresher =
        make_message_location_refresher(client, source_peer, source_msg.id(), true);

    let input_media = build_reuploaded_media(
        engine,
        client,
        media_ctx,
        extracted,
        Some(main_refresher),
        Some(thumb_refresher),
        custom_thumb_msg,
        "Streaming Copy (Download + Upload)...",
        status_peer,
        status_msg,
        task_id,
    )
    .await?;

    send_uploaded_media_always_succeed(
        client,
        None,
        dest_peer,
        reply_to_id,
        input_media,
        caption,
        if entities.is_empty() {
            None
        } else {
            Some(entities)
        },
    )
    .await
    .context("messages.SendMedia gagal setelah pipelined upload")?;
    info!(task_id, "Turbo pipelined restricted copy completed");
    Ok(())
}

/// End-to-end Media Group / Album copy (`.mcopy <link>` — matching Python v1 `@CILIK.UBOT("mcopy")`):
/// - If `anchor_msg` belongs to a media group (`grouped_id`), automatically discovers and copies
///   **1 full album** (all photos/videos/files sharing that `grouped_id`) as a single media group!
/// - If `anchor_msg` is not part of an album, seamlessly copies that single message.
/// - Fast-path `ForwardMessages(drop_author=true)` when unrestricted (<0.5s for 10-item album!).
/// - Multi-socket dedicated pipelined streaming + `UploadMedia` + `SendMultiMedia` for restricted
///   albums (with sequential `SendMedia` fallback so zero uploaded media is ever lost).
#[allow(clippy::too_many_arguments)]
pub async fn execute_copy_media_group(
    engine: &CopyEngine,
    client: &Client,
    media_ctx: Option<MediaClientContext>,
    source_peer: PeerRef,
    anchor_msg: &Message,
    dest_peer: PeerRef,
    reply_to_id: Option<i32>,
    status_peer: Option<PeerRef>,
    status_msg: Option<&Message>,
    custom_thumb_msg: Option<&Message>,
    task_id: &str,
) -> Result<()> {
    let Some(gid) = anchor_msg.grouped_id() else {
        return execute_copy_message(
            engine,
            client,
            media_ctx,
            source_peer,
            anchor_msg,
            dest_peer,
            reply_to_id,
            status_peer,
            status_msg,
            custom_thumb_msg,
            task_id,
        )
        .await;
    };

    // Scan +-19 message IDs around `anchor_msg` in a single RPC call so all up-to-10 items of the
    // album are guaranteed to be found even if messages interleaved in a busy group chat.
    let center = anchor_msg.id();
    let ids: Vec<i32> = ((center - 19).max(1)..=(center + 19)).collect();
    let fetched = get_messages_by_id_resilient(client, None, source_peer, &ids).await?;
    let mut group_msgs: Vec<Message> = fetched
        .into_iter()
        .flatten()
        .filter(|m| m.grouped_id() == Some(gid))
        .collect();
    group_msgs.sort_by_key(|m| m.id());
    group_msgs.dedup_by_key(|m| m.id());

    if group_msgs.len() <= 1 {
        return execute_copy_message(
            engine,
            client,
            media_ctx,
            source_peer,
            anchor_msg,
            dest_peer,
            reply_to_id,
            status_peer,
            status_msg,
            custom_thumb_msg,
            task_id,
        )
        .await;
    }

    // 1. Fast Path for unrestricted albums (when no custom thumbnail override is requested)
    let any_restricted = group_msgs.iter().any(|m| is_message_restricted(&m.raw));
    if !any_restricted && custom_thumb_msg.is_none() {
        let all_ids: Vec<i32> = group_msgs.iter().map(|m| m.id()).collect();
        let all_rands: Vec<i64> = {
            let mut rng = rand::rng();
            (0..all_ids.len()).map(|_| rng.random()).collect()
        };
        let fwd_req = tl::functions::messages::ForwardMessages {
            silent: false,
            background: false,
            with_my_score: false,
            drop_author: true,
            drop_media_captions: false,
            noforwards: false,
            allow_paid_floodskip: false,
            from_ephemeral: false,
            from_peer: source_peer.into(),
            id: all_ids,
            random_id: all_rands,
            to_peer: dest_peer.into(),
            top_msg_id: None,
            reply_to: reply_to_id.map(build_input_reply_to),
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            video_timestamp: None,
            allow_paid_stars: None,
            suggested_post: None,
        };
        match invoke_rpc_resilient(client, None, &fwd_req).await {
            Ok(_) => {
                debug!(
                    task_id,
                    items = group_msgs.len(),
                    "Fast-path album copy (drop_author) succeeded"
                );
                return Ok(());
            }
            Err(e) => {
                debug!(
                    task_id,
                    error = %e,
                    "Fast-path album rejected, falling back to multi-socket pipelined stream"
                );
            }
        }
    }

    // 2. Multi-Socket Pipelined Restricted Album Copy
    let parent_cancel = engine.register_task(task_id.to_string());
    let _guard = ParentTaskGuard {
        engine,
        task_id: task_id.to_string(),
    };

    let fetched_at = Instant::now();
    let total_items = group_msgs.len();
    let mut multi_media = Vec::with_capacity(total_items);
    let mut fallback_items: Vec<(
        tl::enums::InputMedia,
        String,
        Option<Vec<tl::enums::MessageEntity>>,
    )> = Vec::with_capacity(total_items);

    for (idx, item) in group_msgs.into_iter().enumerate() {
        if parent_cancel.is_cancelled() {
            return Err(anyhow!("Copy album dibatalkan oleh pengguna."));
        }

        // Pre-refresh `item` if earlier large videos in the album took > 10 minutes
        let current_item = if idx > 0 && fetched_at.elapsed() >= Duration::from_secs(600) {
            get_messages_by_id_resilient(client, Some(&parent_cancel), source_peer, &[item.id()])
                .await
                .ok()
                .and_then(|v| v.into_iter().flatten().next())
                .unwrap_or(item)
        } else {
            item
        };

        let Some(extracted) = extract_media_from_raw(&current_item.raw) else {
            continue;
        };
        let label = format!("Streaming Album (Media {}/{})...", idx + 1, total_items);
        edit_status_html(
            client,
            status_peer,
            status_msg,
            format!("⏳ <b>{label}</b>\nTask ID: <code>{task_id}</code>"),
        )
        .await;

        let sub_task = format!("{task_id}-{}", idx + 1);
        let main_ref =
            make_message_location_refresher(client, source_peer, current_item.id(), false);
        let thumb_ref =
            make_message_location_refresher(client, source_peer, current_item.id(), true);
        let uploaded_media = build_reuploaded_media(
            engine,
            client,
            media_ctx.clone(),
            extracted,
            Some(main_ref),
            Some(thumb_ref),
            custom_thumb_msg,
            &label,
            status_peer,
            status_msg,
            &sub_task,
        )
        .await?;

        // Convert uploaded media into reusable server InputMedia via `messages.uploadMedia`
        // (with automatic photo -> document rescue if Telegram rejects extreme photo dimensions!)
        let server_media = match invoke_rpc_resilient(
            client,
            Some(&parent_cancel),
            &tl::functions::messages::UploadMedia {
                business_connection_id: None,
                peer: dest_peer.into(),
                media: uploaded_media.clone(),
            },
        )
        .await
        {
            Ok(sm) => sm,
            Err(err) => {
                if let Some(doc_fallback) = convert_uploaded_photo_to_doc(&uploaded_media) {
                    invoke_rpc_resilient(
                        client,
                        Some(&parent_cancel),
                        &tl::functions::messages::UploadMedia {
                            business_connection_id: None,
                            peer: dest_peer.into(),
                            media: doc_fallback,
                        },
                    )
                    .await
                    .context("messages.UploadMedia fallback gagal untuk item album")?
                } else {
                    return Err(err).context("messages.UploadMedia gagal untuk item album");
                }
            }
        };

        let reusable_input = match server_media {
            tl::enums::MessageMedia::Photo(mp) => {
                if let Some(tl::enums::Photo::Photo(p)) = mp.photo {
                    tl::enums::InputMedia::Photo(tl::types::InputMediaPhoto {
                        spoiler: mp.spoiler,
                        live_photo: false,
                        id: tl::enums::InputPhoto::Photo(tl::types::InputPhoto {
                            id: p.id,
                            access_hash: p.access_hash,
                            file_reference: p.file_reference,
                        }),
                        ttl_seconds: None,
                        video: None,
                    })
                } else {
                    continue;
                }
            }
            tl::enums::MessageMedia::Document(md) => {
                if let Some(tl::enums::Document::Document(d)) = md.document {
                    tl::enums::InputMedia::Document(tl::types::InputMediaDocument {
                        spoiler: md.spoiler,
                        id: tl::enums::InputDocument::Document(tl::types::InputDocument {
                            id: d.id,
                            access_hash: d.access_hash,
                            file_reference: d.file_reference,
                        }),
                        video_cover: None,
                        video_timestamp: None,
                        ttl_seconds: None,
                        query: None,
                    })
                } else {
                    continue;
                }
            }
            _ => continue,
        };

        let ents = current_item.fmt_entities().cloned().unwrap_or_default();
        let ents_opt = if ents.is_empty() { None } else { Some(ents) };
        let msg_text = current_item.text().to_string();
        let item_rand_id: i64 = rand::rng().random();

        fallback_items.push((reusable_input.clone(), msg_text.clone(), ents_opt.clone()));
        multi_media.push(tl::enums::InputSingleMedia::Media(
            tl::types::InputSingleMedia {
                media: reusable_input,
                random_id: item_rand_id,
                message: msg_text,
                entities: ents_opt,
            },
        ));
    }

    if multi_media.is_empty() {
        return Err(anyhow!("Tidak ada media valid di dalam media group ini."));
    }

    // Telegram allows up to 10 items per `SendMultiMedia` call
    let mut group_send_failed = false;
    for (chunk_idx, batch) in multi_media.chunks(10).enumerate() {
        let res = invoke_rpc_resilient(
            client,
            Some(&parent_cancel),
            &tl::functions::messages::SendMultiMedia {
                silent: false,
                background: false,
                clear_draft: false,
                noforwards: false,
                update_stickersets_order: false,
                invert_media: false,
                allow_paid_floodskip: false,
                peer: dest_peer.into(),
                reply_to: if chunk_idx == 0 {
                    reply_to_id.map(build_input_reply_to)
                } else {
                    None
                },
                multi_media: batch.to_vec(),
                schedule_date: None,
                send_as: None,
                quick_reply_shortcut: None,
                effect: None,
                allow_paid_stars: None,
            },
        )
        .await;
        if let Err(err) = res {
            warn!(
                task_id,
                error = %err,
                "SendMultiMedia rejected — falling back to sequential SendMedia"
            );
            group_send_failed = true;
            break;
        }
    }

    if group_send_failed {
        for (i, (media, caption, entities)) in fallback_items.into_iter().enumerate() {
            if parent_cancel.is_cancelled() {
                return Err(anyhow!("Copy album dibatalkan oleh pengguna."));
            }
            send_uploaded_media_always_succeed(
                client,
                Some(&parent_cancel),
                dest_peer,
                if i == 0 { reply_to_id } else { None },
                media,
                caption,
                entities,
            )
            .await
            .context("Fallback messages.SendMedia gagal untuk item album")?;
        }
    }

    info!(task_id, total_items, "Album media-group copy completed");
    Ok(())
}

/// End-to-end Telegram Story copy (`.scopy`).
#[allow(clippy::too_many_arguments)]
pub async fn execute_copy_story(
    engine: &CopyEngine,
    client: &Client,
    media_ctx: Option<MediaClientContext>,
    username: &str,
    story_id: i32,
    dest_peer: PeerRef,
    reply_to_id: Option<i32>,
    status_peer: Option<PeerRef>,
    status_msg: Option<&Message>,
    task_id: &str,
) -> Result<()> {
    let peer = client
        .resolve_username(username)
        .await?
        .ok_or_else(|| anyhow!("Username `@{username}` tidak ditemukan."))?;
    let pref = peer
        .to_ref()
        .await
        .map_err(|e| anyhow!("{e}"))?
        .ok_or_else(|| anyhow!("Tidak dapat memperoleh PeerRef untuk `@{username}`."))?;

    let tl::enums::stories::Stories::Stories(resp) = invoke_rpc_resilient(
        client,
        None,
        &tl::functions::stories::GetStoriesById {
            peer: pref.into(),
            id: vec![story_id],
        },
    )
    .await
    .context("stories.GetStoriesById gagal")?;

    let story = resp
        .stories
        .into_iter()
        .find_map(|s| match s {
            tl::enums::StoryItem::Item(item) => Some(item),
            _ => None,
        })
        .ok_or_else(|| anyhow!("Story #{story_id} tidak ditemukan atau sudah kedaluwarsa."))?;

    let extracted = extract_from_message_media(&story.media)
        .ok_or_else(|| anyhow!("Story tidak berisi media yang dapat disalin."))?;
    let story_refresher = make_story_location_refresher(client, pref, story_id);
    let input_media = build_reuploaded_media(
        engine,
        client,
        media_ctx,
        extracted,
        Some(story_refresher),
        None,
        None,
        "Streaming Story (Download + Upload)...",
        status_peer,
        status_msg,
        task_id,
    )
    .await?;

    let caption = story.caption.unwrap_or_default();
    let entities = story.entities;

    send_uploaded_media_always_succeed(
        client,
        None,
        dest_peer,
        reply_to_id,
        input_media,
        caption,
        entities,
    )
    .await
    .context("Gagal mengirim hasil copy Story")?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn build_reuploaded_media(
    engine: &CopyEngine,
    client: &Client,
    media_ctx: Option<MediaClientContext>,
    extracted: ExtractedMedia,
    main_refresher: Option<LocationRefreshFn>,
    thumb_refresher: Option<LocationRefreshFn>,
    custom_thumb_msg: Option<&Message>,
    progress_label: &str,
    status_peer: Option<PeerRef>,
    status_msg: Option<&Message>,
    task_id: &str,
) -> Result<tl::enums::InputMedia> {
    let status_clone = status_msg.cloned();
    let edit_client = client.clone();
    let tid = task_id.to_string();
    let label = progress_label.to_string();
    let on_progress = move |prog: TransferProgress| {
        if let Some(m) = status_clone.clone() {
            let html = prog.format_html(&label, &tid);
            let c = edit_client.clone();
            tokio::spawn(async move {
                edit_status_html(&c, status_peer, Some(&m), html).await;
            });
        }
    };

    match extracted {
        ExtractedMedia::Photo {
            location,
            dc_id,
            size: _,
            spoiler,
        } => {
            // Use EOF-driven download (`total_size = 0`) for Photos so inaccurate Telegram
            // `PhotoSize` byte estimates can never trigger `OFFSET_INVALID` past EOF.
            let input_file = engine
                .stream_reupload_file(
                    client,
                    media_ctx,
                    task_id,
                    location,
                    main_refresher,
                    dc_id,
                    0,
                    "photo.jpg".to_string(),
                    on_progress,
                )
                .await?;
            Ok(tl::enums::InputMedia::UploadedPhoto(
                tl::types::InputMediaUploadedPhoto {
                    spoiler,
                    live_photo: false,
                    file: input_file,
                    stickers: None,
                    ttl_seconds: None,
                    video: None,
                },
            ))
        }
        ExtractedMedia::Document {
            location,
            dc_id,
            size,
            mime_type,
            file_name,
            mut attributes,
            is_video,
            is_voice,
            spoiler,
            thumb_loc,
        } => {
            for attr in &mut attributes {
                if let tl::enums::DocumentAttribute::Video(v) = attr {
                    if !v.round_message {
                        v.supports_streaming = true;
                    }
                }
            }

            // Run main video stream AND thumbnail fetch+upload CONCURRENTLY so thumbnail adds 0ms latency!
            let thumb_client = client.clone();
            let thumb_mctx = media_ctx.clone();
            let thumb_engine = engine.clone();
            let thumb_task_id = format!("{task_id}-thumb");
            let custom_photo = custom_thumb_msg
                .filter(|_| is_video)
                .and_then(|m| extract_media_from_raw(&m.raw));

            let thumb_fut = async move {
                if let Some(ExtractedMedia::Photo {
                    location: tloc,
                    dc_id: tdc,
                    size: tsz,
                    ..
                }) = custom_photo
                {
                    if tsz > 0 && tsz <= 512 * 1024 {
                        thumb_engine
                            .fetch_and_upload_small_file(
                                &thumb_client,
                                thumb_mctx.as_ref(),
                                tloc,
                                None,
                                tdc,
                                "thumb.jpg".to_string(),
                                None,
                            )
                            .await
                            .ok()
                    } else {
                        thumb_engine
                            .stream_reupload_file(
                                &thumb_client,
                                thumb_mctx,
                                &thumb_task_id,
                                tloc,
                                None,
                                tdc,
                                0,
                                "thumb.jpg".to_string(),
                                |_| {},
                            )
                            .await
                            .ok()
                    }
                } else if let Some((tloc, tdc)) = thumb_loc {
                    thumb_engine
                        .fetch_and_upload_small_file(
                            &thumb_client,
                            thumb_mctx.as_ref(),
                            tloc,
                            thumb_refresher,
                            tdc,
                            "thumb.jpg".to_string(),
                            None,
                        )
                        .await
                        .ok()
                } else {
                    None
                }
            };

            let main_fut = engine.stream_reupload_file(
                client,
                media_ctx,
                task_id,
                location,
                main_refresher,
                dc_id,
                size,
                file_name,
                on_progress,
            );

            let (main_res, thumb_input) = tokio::join!(main_fut, thumb_fut);
            let input_file = main_res?;

            Ok(tl::enums::InputMedia::UploadedDocument(
                tl::types::InputMediaUploadedDocument {
                    nosound_video: false,
                    force_file: false,
                    spoiler,
                    file: input_file,
                    thumb: thumb_input,
                    mime_type,
                    attributes,
                    stickers: None,
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: None,
                },
            ))
            .map(|m| {
                let _ = (is_video, is_voice);
                m
            })
        }
    }
}

fn build_input_reply_to(reply_to_msg_id: i32) -> tl::enums::InputReplyTo {
    tl::enums::InputReplyTo::Message(tl::types::InputReplyToMessage {
        reply_to_msg_id,
        top_msg_id: None,
        reply_to_peer_id: None,
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        monoforum_peer_id: None,
        todo_item_id: None,
        poll_option: None,
        quote_rich: None,
    })
}

fn convert_uploaded_photo_to_doc(media: &tl::enums::InputMedia) -> Option<tl::enums::InputMedia> {
    if let tl::enums::InputMedia::UploadedPhoto(p) = media {
        Some(tl::enums::InputMedia::UploadedDocument(
            tl::types::InputMediaUploadedDocument {
                nosound_video: false,
                force_file: false,
                spoiler: p.spoiler,
                file: p.file.clone(),
                thumb: None,
                mime_type: "image/jpeg".to_string(),
                attributes: vec![tl::enums::DocumentAttribute::Filename(
                    tl::types::DocumentAttributeFilename {
                        file_name: "photo.jpg".to_string(),
                    },
                )],
                stickers: None,
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
            },
        ))
    } else {
        None
    }
}

/// Multi-stage post-upload `messages.SendMedia` rescue ensuring a 100%-uploaded file is NEVER wasted:
/// 1) Normal `SendMedia` (with automatic `FLOOD_WAIT` & 5xx/IO retry).
/// 2) If `REPLY_MESSAGE_ID_INVALID` / `MSG_ID_INVALID` -> strips `reply_to` and retries immediately.
/// 3) If `MEDIA_CAPTION_TOO_LONG` (e.g. Premium 2048-char caption copied by Non-Premium userbot) ->
///    sends the uploaded media with empty caption and delivers the full caption right below!
/// 4) If `ENTITY_*` -> strips malformed/unsupported entities and delivers media with plain caption.
/// 5) If `PHOTO_INVALID_DIMENSIONS` / `IMAGE_PROCESS_FAILED` -> converts uploaded photo to document
///    reusing the already-uploaded `InputFile` (0% re-upload!).
async fn send_uploaded_media_always_succeed(
    client: &Client,
    cancel: Option<&CancellationToken>,
    dest_peer: PeerRef,
    mut reply_to_id: Option<i32>,
    mut media: tl::enums::InputMedia,
    mut caption: String,
    mut entities: Option<Vec<tl::enums::MessageEntity>>,
) -> Result<()> {
    let mut deferred_full_caption: Option<(String, Vec<tl::enums::MessageEntity>)> = None;

    for rescue_step in 0..5usize {
        let random_id: i64 = rand::rng().random();
        let req = tl::functions::messages::SendMedia {
            silent: false,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer: dest_peer.into(),
            reply_to: reply_to_id.map(build_input_reply_to),
            media: media.clone(),
            message: caption.clone(),
            random_id,
            reply_markup: None,
            entities: entities.clone(),
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
        };

        match invoke_rpc_resilient(client, cancel, &req).await {
            Ok(_) => {
                if let Some((full_text, full_ents)) = deferred_full_caption {
                    let _ = send_text_resilient(
                        client,
                        cancel,
                        dest_peer,
                        full_text,
                        full_ents,
                        None,
                    )
                    .await;
                }
                return Ok(());
            }
            Err(InvocationError::Rpc(rpc_err)) if rescue_step < 4 => {
                let name = rpc_err.name.as_str();
                if (name.contains("REPLY_MESSAGE") || name == "MSG_ID_INVALID")
                    && reply_to_id.is_some()
                {
                    warn!("SendMedia reply_to message no longer exists — retrying without reply_to");
                    reply_to_id = None;
                    continue;
                }
                if name == "MEDIA_CAPTION_TOO_LONG" && !caption.is_empty() {
                    warn!("SendMedia MEDIA_CAPTION_TOO_LONG — sending media + full caption separately");
                    deferred_full_caption =
                        Some((std::mem::take(&mut caption), entities.take().unwrap_or_default()));
                    continue;
                }
                if name.starts_with("ENTITY_") && entities.is_some() {
                    warn!(error = %name, "SendMedia entity rejected — retrying with plain text caption");
                    entities = None;
                    continue;
                }
                if (name.contains("PHOTO_") || name == "IMAGE_PROCESS_FAILED")
                    && convert_uploaded_photo_to_doc(&media).is_some()
                {
                    warn!(error = %name, "SendMedia photo dimensions rejected — sending as lossless document");
                    if let Some(doc_media) = convert_uploaded_photo_to_doc(&media) {
                        media = doc_media;
                        continue;
                    }
                }
                return Err(anyhow!("messages.SendMedia ditolak: {rpc_err}"));
            }
            Err(e) => return Err(anyhow!("messages.SendMedia gagal: {e}")),
        }
    }
    Err(anyhow!("messages.SendMedia gagal setelah penyelamatan otomatis."))
}

/// Download any Telegram `Message`'s media to `dst_path` using the Turbo Multi-Socket + Pipelined
/// engine (`TCP_NODELAY`, 12 concurrent download streams, mid-stream `file_reference` refresh),
/// falling back cleanly to `msg.download_media(dst_path)` for non-standard media types.
pub async fn download_message_media_turbo(
    engine: &CopyEngine,
    client: &Client,
    media_ctx: Option<MediaClientContext>,
    source_peer: Option<PeerRef>,
    msg: &Message,
    dst_path: &Path,
) -> Result<bool> {
    if let Some(extracted) = extract_media_from_raw(&msg.raw) {
        let refresher = source_peer
            .map(|pref| make_message_location_refresher(client, pref, msg.id(), false));
        let (loc, dc_id, size) = match extracted {
            ExtractedMedia::Photo {
                location, dc_id, ..
            } => (location, dc_id, 0u64),
            ExtractedMedia::Document {
                location,
                dc_id,
                size,
                ..
            } => (location, dc_id, size),
        };
        match engine
            .download_location_to_path_turbo(client, media_ctx, loc, refresher, dc_id, size, dst_path)
            .await
        {
            Ok(()) => return Ok(true),
            Err(e) => {
                warn!(
                    msg_id = msg.id(),
                    error = %e,
                    "Turbo media download failed — trying msg.download_media fallback"
                );
            }
        }
    }
    msg.download_media(dst_path)
        .await
        .map_err(|e| anyhow!("Gagal mengunduh media: {e}"))
}

use crate::parser::TelegramLink;
use crate::pipeline::{CopyEngine, TransferProgress};
use anyhow::{anyhow, Context, Result};
use grammers_client::message::{InputMessage, Message};
use grammers_client::Client;
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use grammers_tl_types as tl;
use rand::Rng;
use std::collections::HashSet;
use std::time::Duration;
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
            // Pick largest photo size
            let mut best_type = String::new();
            let mut best_size: u64 = 0;
            for sz in &photo.sizes {
                match sz {
                    tl::enums::PhotoSize::Size(s) => {
                        if s.size as u64 >= best_size {
                            best_size = s.size as u64;
                            best_type = s.r#type.clone();
                        }
                    }
                    tl::enums::PhotoSize::Progressive(p) => {
                        let max_sz = p.sizes.last().copied().unwrap_or(0) as u64;
                        if max_sz >= best_size {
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

            // Pick best available thumbnail on document if present
            let thumb_loc = doc.thumbs.as_ref().and_then(|thumbs| {
                thumbs.iter().find_map(|sz| match sz {
                    tl::enums::PhotoSize::Size(s) => Some((
                        tl::enums::InputFileLocation::InputDocumentFileLocation(
                            tl::types::InputDocumentFileLocation {
                                id: doc.id,
                                access_hash: doc.access_hash,
                                file_reference: doc.file_reference.clone(),
                                thumb_size: s.r#type.clone(),
                            },
                        ),
                        doc.dc_id,
                    )),
                    _ => None,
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

/// Resolve a `PeerRef` for a private channel/supergroup ID (`t.me/c/<channel_id>/...`):
/// 1) O(1) direct `channels.GetChannels` check
/// 2) Safe raw `messages.GetDialogs` scan across both Main Chats (`folder_id: None`) and
///    Archived Chats (`folder_id: Some(1)`), avoiding grammers `Dialog::peer_ref().unwrap()` panics
/// 3) Linked Discussion Supergroup (`?thread=...` / Channel Comments) lookup via
///    `channels.GetFullChannel` on joined broadcast channels with `has_link == true` (allows copying
///    from comment threads even when the user never joined the discussion group!)
pub async fn resolve_private_channel_peer(client: &Client, channel_id: i64) -> Result<PeerRef> {
    let target = PeerId::channel(channel_id)
        .ok_or_else(|| anyhow!("Channel ID tidak valid: {channel_id}"))?;

    let mut linked_candidates: Vec<(i64, i64)> = Vec::new();
    let mut seen_candidates: HashSet<i64> = HashSet::new();

    // 1. Fast O(1) attempt via `channels.GetChannels`
    if let Ok(res) = client
        .invoke(&tl::functions::channels::GetChannels {
            id: vec![tl::enums::InputChannel::Channel(tl::types::InputChannel {
                channel_id,
                access_hash: 0,
            })],
        })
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

    // 2. Safe paginated raw `messages.GetDialogs` scan (Main + Archived folder_id=1)
    for folder_id in [None, Some(1)] {
        let mut offset_date = 0i32;
        let mut offset_id = 0i32;
        let mut offset_peer = tl::enums::InputPeer::Empty;
        let mut exclude_pinned = false;

        for _page in 0..8 {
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

            // Compute safe next-page offset without unwrapping missing hashes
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
    // of joined broadcast channels (`has_link == true`), allowing copy even without joining the discussion group!
    for (cand_id, cand_hash) in linked_candidates.into_iter().take(40) {
        let Ok(tl::enums::messages::ChatFull::Full(full)) = client
            .invoke(&tl::functions::channels::GetFullChannel {
                channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                    channel_id: cand_id,
                    access_hash: cand_hash,
                }),
            })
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
            let msgs = client.get_messages_by_id(pref, &[*message_id]).await?;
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
            let msgs = client.get_messages_by_id(pref, &[*message_id]).await?;
            let msg = msgs
                .into_iter()
                .flatten()
                .next()
                .ok_or_else(|| anyhow!("Pesan #{message_id} tidak ditemukan di `-100{channel_id}`."))?;
            Ok((pref, msg))
        }
        TelegramLink::Story { .. } => {
            Err(anyhow!("Gunakan `execute_copy_story` untuk link Story."))
        }
    }
}

/// End-to-end single-message copy (`.copy`, `.copyme`, `.send`, `.sendme`):
/// 1) Fast-path `messages.ForwardMessages(drop_author=true)` when unrestricted & no custom thumb
/// 2) Fallback to zero-disk Pipelined Streaming (`CopyEngine::stream_reupload_file`) for restricted
///    channels, self-destruct/timer media, or custom video thumbnails!
#[allow(clippy::too_many_arguments)]
pub async fn execute_copy_message(
    engine: &CopyEngine,
    client: &Client,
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
        match client.invoke(&fwd_req).await {
            Ok(_) => {
                debug!(task_id, "Fast-path copy (drop_author) succeeded");
                return Ok(());
            }
            Err(e) => {
                debug!(task_id, error = %e, "Fast-path rejected (likely restricted chat), falling back to pipelined stream");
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
        // Pure text message copy
        let mut im = InputMessage::new().text(caption);
        if !entities.is_empty() {
            im = im.fmt_entities(entities);
        }
        if let Some(rid) = reply_to_id {
            im = im.reply_to(Some(rid));
        }
        client.send_message(dest_peer, im).await?;
        return Ok(());
    };

    let input_media = build_reuploaded_media(
        engine,
        client,
        extracted,
        custom_thumb_msg,
        "Streaming Copy (Download + Upload)...",
        status_peer,
        status_msg,
        task_id,
    )
    .await?;

    let random_id: i64 = rand::rng().random();
    let send_req = tl::functions::messages::SendMedia {
        silent: false,
        background: false,
        clear_draft: false,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        peer: dest_peer.into(),
        reply_to: reply_to_id.map(build_input_reply_to),
        media: input_media,
        message: caption,
        random_id,
        reply_markup: None,
        entities: if entities.is_empty() {
            None
        } else {
            Some(entities)
        },
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
    };

    client
        .invoke(&send_req)
        .await
        .context("messages.SendMedia gagal setelah pipelined upload")?;
    info!(task_id, "Pipelined restricted copy completed successfully");
    Ok(())
}

/// End-to-end media-group copy (`.mcopy`):
/// 1) Collects all items sharing `grouped_id`.
/// 2) Fast-path `ForwardMessages(drop_author=true)` when unrestricted (<0.5s for 10-item album!).
/// 3) Fallback to zero-disk Pipelined Streaming + `UploadMedia` + `SendMultiMedia` for restricted albums.
#[allow(clippy::too_many_arguments)]
pub async fn execute_copy_media_group(
    engine: &CopyEngine,
    client: &Client,
    source_peer: PeerRef,
    anchor_msg: &Message,
    dest_peer: PeerRef,
    reply_to_id: Option<i32>,
    status_peer: Option<PeerRef>,
    status_msg: Option<&Message>,
    task_id: &str,
) -> Result<()> {
    let Some(gid) = anchor_msg.grouped_id() else {
        return execute_copy_message(
            engine,
            client,
            source_peer,
            anchor_msg,
            dest_peer,
            reply_to_id,
            status_peer,
            status_msg,
            None,
            task_id,
        )
        .await;
    };

    let center = anchor_msg.id();
    let ids: Vec<i32> = ((center - 9).max(1)..=(center + 9)).collect();
    let fetched = client.get_messages_by_id(source_peer, &ids).await?;
    let mut group_msgs: Vec<Message> = fetched
        .into_iter()
        .flatten()
        .filter(|m| m.grouped_id() == Some(gid))
        .collect();
    group_msgs.sort_by_key(|m| m.id());

    if group_msgs.len() <= 1 {
        return execute_copy_message(
            engine,
            client,
            source_peer,
            anchor_msg,
            dest_peer,
            reply_to_id,
            status_peer,
            status_msg,
            None,
            task_id,
        )
        .await;
    }

    // 1. Fast Path for unrestricted albums: single server-side ForwardMessages(drop_author=true)
    let any_restricted = group_msgs
        .iter()
        .any(|m| is_message_restricted(&m.raw));
    if !any_restricted {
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
        match client.invoke(&fwd_req).await {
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
                    "Fast-path album rejected (likely restricted channel), falling back to pipelined stream"
                );
            }
        }
    }

    // 2. Pipelined Restricted Album Copy
    let parent_cancel = engine.register_task(task_id.to_string());
    let _guard = ParentTaskGuard {
        engine,
        task_id: task_id.to_string(),
    };

    let total_items = group_msgs.len();
    let mut multi_media = Vec::with_capacity(total_items);
    for (idx, item) in group_msgs.iter().enumerate() {
        if parent_cancel.is_cancelled() {
            return Err(anyhow!("Copy album dibatalkan oleh pengguna."));
        }
        let Some(extracted) = extract_media_from_raw(&item.raw) else {
            continue;
        };
        let label = format!("Streaming Album (Item {}/{})...", idx + 1, total_items);
        edit_status_html(
            client,
            status_peer,
            status_msg,
            format!(
                "⏳ <b>{label}</b>\nTask ID: <code>{task_id}</code>"
            ),
        )
        .await;

        let sub_task = format!("{task_id}-{}", idx + 1);
        let uploaded_media = build_reuploaded_media(
            engine,
            client,
            extracted,
            None,
            &label,
            status_peer,
            status_msg,
            &sub_task,
        )
        .await?;

        // Convert uploaded media into reusable server InputMedia via messages.uploadMedia
        let server_media = client
            .invoke(&tl::functions::messages::UploadMedia {
                business_connection_id: None,
                peer: dest_peer.into(),
                media: uploaded_media,
            })
            .await
            .context("messages.UploadMedia gagal untuk item album")?;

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

        let ents = item.fmt_entities().cloned().unwrap_or_default();
        let item_rand_id: i64 = rand::rng().random();
        multi_media.push(tl::enums::InputSingleMedia::Media(
            tl::types::InputSingleMedia {
                media: reusable_input,
                random_id: item_rand_id,
                message: item.text().to_string(),
                entities: if ents.is_empty() { None } else { Some(ents) },
            },
        ));
    }

    if multi_media.is_empty() {
        return Err(anyhow!("Tidak ada media valid di dalam media group ini."));
    }

    client
        .invoke(&tl::functions::messages::SendMultiMedia {
            silent: false,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer: dest_peer.into(),
            reply_to: reply_to_id.map(build_input_reply_to),
            multi_media,
            schedule_date: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
        })
        .await
        .context("messages.SendMultiMedia gagal")?;

    Ok(())
}

/// Batch-copy `count` (clamped `1..=20`) consecutive messages starting at `start_msg_id`
/// (`.mcopy <link> <jumlah>`). Automatically groups albums (`grouped_id`) without duplicating items,
/// skips deleted IDs, updates status progress, and supports `.cancelcopy <task_id>`.
/// Returns `(succeeded_units, failed_units)`.
#[allow(clippy::too_many_arguments)]
pub async fn execute_copy_range(
    engine: &CopyEngine,
    client: &Client,
    source_peer: PeerRef,
    start_msg_id: i32,
    count: usize,
    dest_peer: PeerRef,
    reply_to_id: Option<i32>,
    status_peer: Option<PeerRef>,
    status_msg: Option<&Message>,
    task_id: &str,
) -> Result<(usize, usize)> {
    let clamped = count.clamp(1, 20);
    let ids: Vec<i32> = (0..clamped)
        .map(|offset| start_msg_id.saturating_add(offset as i32))
        .collect();

    let fetched = client.get_messages_by_id(source_peer, &ids).await?;
    let mut messages: Vec<Message> = fetched.into_iter().flatten().collect();
    messages.sort_by_key(|m| m.id());

    if messages.is_empty() {
        return Err(anyhow!(
            "Tidak ada pesan yang ditemukan mulai dari #{start_msg_id}."
        ));
    }

    // Deduplicate media-group albums so each album is copied once as a single unit
    let mut seen_groups: HashSet<i64> = HashSet::new();
    let mut units: Vec<(bool, Message)> = Vec::new();
    for msg in messages {
        if let Some(gid) = msg.grouped_id() {
            if seen_groups.insert(gid) {
                units.push((true, msg));
            }
        } else {
            units.push((false, msg));
        }
    }

    let parent_cancel = engine.register_task(task_id.to_string());
    let _guard = ParentTaskGuard {
        engine,
        task_id: task_id.to_string(),
    };

    let total_units = units.len();
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    for (idx, (is_album, msg)) in units.into_iter().enumerate() {
        if parent_cancel.is_cancelled() {
            return Err(anyhow!(
                "Batch copy dibatalkan ({succeeded}/{total_units} berhasil sebelum dibatalkan)."
            ));
        }

        let item_num = idx + 1;
        let kind_label = if is_album { "Album" } else { "Pesan" };
        edit_status_html(
            client,
            status_peer,
            status_msg,
            format!(
                "⏳ <b>Menyalin Batch {item_num}/{total_units}</b> ({kind_label} #{})...\n\
                 Berhasil: <code>{succeeded}</code> | Gagal: <code>{failed}</code>\n\
                 Task ID: <code>{task_id}</code>",
                msg.id()
            ),
        )
        .await;

        let sub_task = format!("{task_id}-{item_num}");
        let res = if is_album {
            execute_copy_media_group(
                engine,
                client,
                source_peer,
                &msg,
                dest_peer,
                if idx == 0 { reply_to_id } else { None },
                status_peer,
                status_msg,
                &sub_task,
            )
            .await
        } else {
            execute_copy_message(
                engine,
                client,
                source_peer,
                &msg,
                dest_peer,
                if idx == 0 { reply_to_id } else { None },
                status_peer,
                status_msg,
                None,
                &sub_task,
            )
            .await
        };

        match res {
            Ok(_) => succeeded += 1,
            Err(e) => {
                if parent_cancel.is_cancelled() {
                    return Err(anyhow!(
                        "Batch copy dibatalkan ({succeeded}/{total_units} berhasil sebelum dibatalkan)."
                    ));
                }
                warn!(task_id, msg_id = msg.id(), error = %e, "Range copy item failed");
                failed += 1;
            }
        }

        if item_num < total_units {
            tokio::select! {
                _ = parent_cancel.cancelled() => {
                    return Err(anyhow!(
                        "Batch copy dibatalkan ({succeeded}/{total_units} berhasil sebelum dibatalkan)."
                    ));
                }
                _ = tokio::time::sleep(Duration::from_millis(350)) => {}
            }
        }
    }

    if succeeded == 0 {
        return Err(anyhow!(
            "Semua {failed} pesan dalam rentang gagal disalin."
        ));
    }

    Ok((succeeded, failed))
}

/// End-to-end Telegram Story copy (`.scopy`).
#[allow(clippy::too_many_arguments)]
pub async fn execute_copy_story(
    engine: &CopyEngine,
    client: &Client,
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

    let tl::enums::stories::Stories::Stories(resp) = client
        .invoke(&tl::functions::stories::GetStoriesById {
            peer: pref.into(),
            id: vec![story_id],
        })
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
    let input_media = build_reuploaded_media(
        engine,
        client,
        extracted,
        None,
        "Streaming Story (Download + Upload)...",
        status_peer,
        status_msg,
        task_id,
    )
    .await?;

    let caption = story.caption.unwrap_or_default();
    let entities = story.entities;
    let random_id: i64 = rand::rng().random();

    client
        .invoke(&tl::functions::messages::SendMedia {
            silent: false,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer: dest_peer.into(),
            reply_to: reply_to_id.map(build_input_reply_to),
            media: input_media,
            message: caption,
            random_id,
            reply_markup: None,
            entities,
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
        })
        .await
        .context("Gagal mengirim hasil copy Story")?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn build_reuploaded_media(
    engine: &CopyEngine,
    client: &Client,
    extracted: ExtractedMedia,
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
            // Non-blocking progress edit: NEVER stalls chunk stream even if Telegram rate-limits edits!
            tokio::spawn(async move {
                edit_status_html(&c, status_peer, Some(&m), html).await;
            });
        }
    };

    match extracted {
        ExtractedMedia::Photo {
            location,
            dc_id,
            size,
            spoiler,
        } => {
            let input_file = engine
                .stream_reupload_file(
                    client,
                    task_id,
                    location,
                    dc_id,
                    size,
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
            // Ensure re-uploaded non-round videos have supports_streaming = true for instant playback!
            for attr in &mut attributes {
                if let tl::enums::DocumentAttribute::Video(v) = attr {
                    if !v.round_message {
                        v.supports_streaming = true;
                    }
                }
            }

            let input_file = engine
                .stream_reupload_file(
                    client,
                    task_id,
                    location,
                    dc_id,
                    size,
                    file_name,
                    on_progress,
                )
                .await?;

            // Optional custom thumbnail (replied photo) OR preserve source video thumbnail.
            // Uses lightweight single-shot transfer (no semaphore re-acquisition -> zero deadlock!).
            let thumb_input = if let Some(thumb_msg) = custom_thumb_msg {
                if let Some(ExtractedMedia::Photo {
                    location: tloc,
                    dc_id: tdc,
                    size: tsz,
                    ..
                }) = extract_media_from_raw(&thumb_msg.raw)
                {
                    if tsz <= 512 * 1024 {
                        engine
                            .fetch_and_upload_small_file(
                                client,
                                tloc,
                                tdc,
                                "thumb.jpg".to_string(),
                                None,
                            )
                            .await
                            .ok()
                    } else {
                        engine
                            .stream_reupload_file(
                                client,
                                &format!("{task_id}-thumb"),
                                tloc,
                                tdc,
                                tsz,
                                "thumb.jpg".to_string(),
                                |_| {},
                            )
                            .await
                            .ok()
                    }
                } else {
                    None
                }
            } else if let Some((tloc, tdc)) = thumb_loc {
                engine
                    .fetch_and_upload_small_file(
                        client,
                        tloc,
                        tdc,
                        "thumb.jpg".to_string(),
                        None,
                    )
                    .await
                    .ok()
            } else {
                None
            };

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

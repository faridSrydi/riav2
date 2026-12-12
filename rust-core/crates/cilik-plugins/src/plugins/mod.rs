pub mod admin;
pub mod afk_pm;
pub mod autoreact;
pub mod copy_vc;
pub mod fun_anim;
pub mod gcast;
pub mod locks_group;
pub mod media_dl;
pub mod media_edit;
pub mod notes_filters;
pub mod social_games;
pub mod tools;
pub mod utilities;

use crate::command::ParsedCommand;
use crate::manager::ClientManager;
use grammers_client::message::{InputMessage, Message};
use grammers_client::Client;
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};

/// Shared execution context passed to every userbot plugin command handler.
pub struct CommandContext<'a> {
    pub mgr: &'a ClientManager,
    pub client: &'a Client,
    pub user_id: i64,
    pub msg: &'a Message,
    pub cmd: ParsedCommand,
}

impl<'a> CommandContext<'a> {
    /// Returns `true` when this command was executed inside the user's Saved Messages chat.
    pub fn is_saved_messages(&self) -> bool {
        let pid = self.msg.peer_id();
        pid == PeerId::self_user()
            || (pid.kind() == PeerKind::User && pid.bare_id() == Some(self.user_id))
    }

    /// Send an `InputMessage` reply to the current chat (PM, Saved Messages, Group, or Channel),
    /// automatically resolving missing `access_hash` on `UpdateShortMessage` via `current_peer_ref()`.
    pub async fn reply_input(&self, msg_builder: InputMessage) {
        if let Some(peer_ref) = self.current_peer_ref().await {
            if self
                .client
                .send_message(peer_ref, msg_builder.reply_to(Some(self.msg.id())))
                .await
                .is_ok()
            {
                return;
            }
        }
        let _ = self
            .msg
            .reply(InputMessage::new().text("⚠️ Gagal mengirim balasan."))
            .await;
    }

    /// Send a formatted message with explicit TL `MessageEntity` list (e.g. Premium `.ping`
    /// with custom emoji + mention), retrying without `reply_to`, via `InputPeer::PeerSelf`
    /// in Saved Messages, and falling back to `fallback_html` if entities are rejected.
    pub async fn reply_entities_or_html(
        &self,
        plain: &str,
        entities: Vec<grammers_tl_types::enums::MessageEntity>,
        fallback_html: &str,
    ) {
        if let Some(peer_ref) = self.current_peer_ref().await {
            if self
                .client
                .send_message(
                    peer_ref,
                    InputMessage::new()
                        .text(plain)
                        .fmt_entities(entities.clone())
                        .reply_to(Some(self.msg.id())),
                )
                .await
                .is_ok()
            {
                return;
            }
            if self
                .client
                .send_message(
                    peer_ref,
                    InputMessage::new()
                        .text(plain)
                        .fmt_entities(entities.clone()),
                )
                .await
                .is_ok()
            {
                return;
            }
        }
        if self.is_saved_messages() {
            let self_ref = PeerRef {
                id: PeerId::self_user(),
                auth: PeerAuth::default(),
            };
            if self
                .client
                .send_message(
                    self_ref,
                    InputMessage::new()
                        .text(plain)
                        .fmt_entities(entities.clone())
                        .reply_to(Some(self.msg.id())),
                )
                .await
                .is_ok()
            {
                return;
            }
            if self
                .client
                .send_message(
                    self_ref,
                    InputMessage::new().text(plain).fmt_entities(entities),
                )
                .await
                .is_ok()
            {
                return;
            }
        }
        self.reply_html(fallback_html).await;
    }

    pub async fn reply_html(&self, html: impl AsRef<str>) {
        let html_str = html.as_ref();
        if let Some(peer_ref) = self.current_peer_ref().await {
            if self
                .client
                .send_message(
                    peer_ref,
                    InputMessage::new().html(html_str).reply_to(Some(self.msg.id())),
                )
                .await
                .is_ok()
            {
                return;
            }
            // Retry without reply_to (e.g. channel posts or deleted parent) and then plain-text fallback
            if self
                .client
                .send_message(peer_ref, InputMessage::new().html(html_str))
                .await
                .is_ok()
            {
                return;
            }
            if self
                .client
                .send_message(peer_ref, InputMessage::new().text(html_str))
                .await
                .is_ok()
            {
                return;
            }
        }
        if self.is_saved_messages() {
            let self_ref = PeerRef {
                id: PeerId::self_user(),
                auth: PeerAuth::default(),
            };
            if self
                .client
                .send_message(
                    self_ref,
                    InputMessage::new().html(html_str).reply_to(Some(self.msg.id())),
                )
                .await
                .is_ok()
            {
                return;
            }
            if self
                .client
                .send_message(self_ref, InputMessage::new().html(html_str))
                .await
                .is_ok()
            {
                return;
            }
        }
        if self
            .msg
            .reply(InputMessage::new().html(html_str))
            .await
            .is_err()
        {
            if let Err(e) = self.msg.reply(InputMessage::new().text(html_str)).await {
                tracing::warn!(
                    user_id = self.user_id,
                    peer_id = ?self.msg.peer_id(),
                    error = %e,
                    "reply_html exhausted all send fallbacks"
                );
            }
        }
    }

    pub async fn edit_or_reply_html(&self, html: impl AsRef<str>) {
        let html_str = html.as_ref();
        if self.msg.outgoing() {
            if let Some(peer_ref) = self.current_peer_ref().await {
                if self
                    .client
                    .edit_message(peer_ref, self.msg.id(), InputMessage::new().html(html_str))
                    .await
                    .is_ok()
                {
                    return;
                }
            }
            if self
                .msg
                .edit(InputMessage::new().html(html_str))
                .await
                .is_ok()
            {
                return;
            }
        }
        self.reply_html(html_str).await;
    }

    /// Enforce RiaaPro tier gating using O(1) RAM cache (replaces Ria's `@checkplan`).
    pub async fn require_pro(&self) -> bool {
        if self.mgr.config().is_admin(self.user_id) {
            return true;
        }
        let plan = self.mgr.hot_cache().get_plan(self.user_id);
        if !cilik_db::is_pro_plan(&plan) {
            self.reply_html(
                "Buka potensi penuh userbot Anda dengan <b>RiaaPro!</b> Tingkatkan sekarang untuk mengakses fitur luar biasa ini.",
            )
            .await;
            return false;
        }
        true
    }

    /// Enforce per-user daily external API quota (`.ai`, `.dl`, `.vid`, `.song`, `.rmbg`, `.ocr`).
    pub async fn require_api_quota(&self) -> bool {
        let plan = self.mgr.hot_cache().get_plan(self.user_id);
        let is_admin = self.mgr.config().is_admin(self.user_id);
        match self.mgr.guard().consume_daily_quota(self.user_id, &plan, is_admin) {
            crate::hot_cache::QuotaDecision::Allowed { .. } => true,
            crate::hot_cache::QuotaDecision::Exceeded { limit } => {
                self.reply_html(format!(
                    "⏳ <b>Kuota Harian Tercapai ({limit}x/hari)</b>\n\
                     Kuota akan reset otomatis pukul 00:00 WIB. Upgrade ke <b>RiaaPro</b> untuk kuota lebih besar!"
                ))
                .await;
                false
            }
        }
    }

    /// Resolve the current chat's `PeerRef` reliably across PMs (`UpdateShortMessage`),
    /// Saved Messages, Groups, and Channels — even when grammers' `MemorySession` does not
    /// yet have the peer's `access_hash` cached after a fresh server restart.
    pub async fn current_peer_ref(&self) -> Option<PeerRef> {
        if let Ok(Some(pr)) = self.msg.peer_ref().await {
            return Some(pr);
        }
        let target_id = self.msg.peer_id();
        // Guaranteed fast path for Saved Messages (chat with self)
        if self.is_saved_messages() {
            if let Ok(me) = self.client.get_me().await {
                if let Ok(Some(pr)) = me.to_ref().await {
                    return Some(pr);
                }
            }
            return Some(PeerRef {
                id: PeerId::self_user(),
                auth: PeerAuth::default(),
            });
        }
        // Fallback: scan the latest 60 dialogs (the chat where this command was JUST sent is at the top!)
        // This also populates grammers' in-memory session cache so subsequent calls are O(1).
        let mut dialogs = self.client.iter_dialogs().limit(60);
        while let Ok(Some(dialog)) = dialogs.next().await {
            let peer = dialog.peer();
            if peer.id() == target_id {
                if let Ok(Some(pr)) = peer.to_ref().await {
                    return Some(pr);
                }
                break;
            }
        }
        self.msg.peer_ref().await.ok().flatten()
    }

    pub fn chat_id_signed(&self) -> i64 {
        let pid = self.msg.peer_id();
        if pid == PeerId::self_user() {
            self.user_id
        } else {
            peer_id_to_bot_api_id(pid)
        }
    }

    /// Query the configured assistant bot (`USERNAME_BOT`) inline and send the first result to this chat.
    /// Returns `true` if sent via inline bot, or `false` if inline mode is disabled/blocked so callers can fall back cleanly.
    pub async fn send_inline_bot_query(&self, query: &str) -> bool {
        let Some(dest) = self.current_peer_ref().await else {
            return false;
        };
        send_inline_to_peer_with_reply(self.mgr, self.client, self.user_id, dest, query, None).await
    }

    /// Same as [`Self::send_inline_bot_query`], but sends the inline bot result as a reply to `self.msg`
    /// (matching v1 `reply_to_message_id=message.id` on `.help`, `.menu`, `.alive`, `.get`, etc.).
    pub async fn send_inline_bot_query_reply(&self, query: &str) -> bool {
        let Some(dest) = self.current_peer_ref().await else {
            return false;
        };
        send_inline_to_peer_with_reply(
            self.mgr,
            self.client,
            self.user_id,
            dest,
            query,
            Some(self.msg.id()),
        )
        .await
    }

    /// Client-level cancellation token so long-running commands stop immediately on hot-remove / expiry.
    pub fn cancel_token(&self) -> tokio_util::sync::CancellationToken {
        self.mgr
            .client_cancel_token(self.user_id)
            .unwrap_or_default()
    }
}

/// Convert common Markdown emphasis (`**bold**`, `__italic__`, `~~strike~~`, `||spoiler||`, `` `code` ``)
/// into Telegram-compatible HTML while leaving existing HTML tags (`<a href="...">`, `<b>`, `<code>`, etc.)
/// and URLs untouched. Prevents literal `**text**` stars from appearing in Telegram HTML messages.
pub fn markdown_to_telegram_html(input: &str) -> String {
    if !input.contains("**")
        && !input.contains("__")
        && !input.contains("~~")
        && !input.contains("||")
        && !input.contains('`')
    {
        return input.to_string();
    }

    // Split input into alternating plain-text segments and protected HTML/code/pre segments
    let mut out = String::with_capacity(input.len() + 32);
    let mut rest = input;
    let mut in_code_tag = false;
    let mut in_pre_tag = false;

    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            let text_seg = &rest[..lt];
            if !text_seg.is_empty() {
                if in_code_tag || in_pre_tag {
                    out.push_str(text_seg);
                } else {
                    out.push_str(&convert_markdown_segment(text_seg));
                }
            }
            let after_lt = &rest[lt..];
            if let Some(gt) = after_lt.find('>') {
                let tag = &after_lt[..=gt];
                let tag_lower = tag.to_ascii_lowercase();
                if tag_lower.starts_with("<code") {
                    in_code_tag = true;
                } else if tag_lower.starts_with("</code") {
                    in_code_tag = false;
                } else if tag_lower.starts_with("<pre") {
                    in_pre_tag = true;
                } else if tag_lower.starts_with("</pre") {
                    in_pre_tag = false;
                }
                out.push_str(tag);
                rest = &after_lt[gt + 1..];
            } else {
                // Lone `<` without closing `>` — treat remainder as text
                if in_code_tag || in_pre_tag {
                    out.push_str(after_lt);
                } else {
                    out.push_str(&convert_markdown_segment(after_lt));
                }
                break;
            }
        } else {
            if in_code_tag || in_pre_tag {
                out.push_str(rest);
            } else {
                out.push_str(&convert_markdown_segment(rest));
            }
            break;
        }
    }
    out
}

fn convert_markdown_segment(seg: &str) -> String {
    // 1. Inline code `` `...` `` first so markdown markers inside backticks stay literal
    let mut out = String::with_capacity(seg.len() + 16);
    let mut rest = seg;
    while let Some(open) = rest.find('`') {
        let before = &rest[..open];
        out.push_str(&convert_md_emphasis(before));
        let after = &rest[open + 1..];
        if let Some(close) = after.find('`') {
            let inner = &after[..close];
            if !inner.is_empty() && !inner.contains('\n') {
                out.push_str("<code>");
                out.push_str(&escape_html(inner));
                out.push_str("</code>");
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push('`');
        rest = after;
    }
    out.push_str(&convert_md_emphasis(rest));
    out
}

fn convert_md_emphasis(input: &str) -> String {
    let s = replace_paired_delim(input, "**", "<b>", "</b>", false);
    let s = replace_paired_delim(&s, "~~", "<s>", "</s>", false);
    let s = replace_paired_delim(&s, "||", "<tg-spoiler>", "</tg-spoiler>", false);
    replace_paired_delim(&s, "__", "<i>", "</i>", true)
}

fn replace_paired_delim(
    input: &str,
    delim: &str,
    open_tag: &str,
    close_tag: &str,
    word_boundary_only: bool,
) -> String {
    if !input.contains(delim) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len() + 16);
    let mut rest = input;
    let dlen = delim.len();

    while let Some(start) = rest.find(delim) {
        let prev_char = rest[..start].chars().next_back();
        let after_start = &rest[start + dlen..];
        let boundary_ok = !word_boundary_only
            || !prev_char.map(|c| c.is_alphanumeric()).unwrap_or(false);

        if boundary_ok {
            if let Some(end) = after_start.find(delim) {
                let inner = &after_start[..end];
                let next_char = after_start[end + dlen..].chars().next();
                let end_boundary_ok = !word_boundary_only
                    || !next_char.map(|c| c.is_alphanumeric()).unwrap_or(false);
                if !inner.trim().is_empty() && !inner.contains("\n\n") && end_boundary_ok {
                    out.push_str(&rest[..start]);
                    out.push_str(open_tag);
                    out.push_str(inner);
                    out.push_str(close_tag);
                    rest = &after_start[end + dlen..];
                    continue;
                }
            }
        }
        out.push_str(&rest[..start + dlen]);
        rest = after_start;
    }
    out.push_str(rest);
    out
}

/// Escape user/API-supplied strings before embedding inside Telegram HTML templates.
/// Prevents `BAD_REQUEST: can't parse entities` silent failures when text contains `<`, `>`, `&`, `"`.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Truncate a UTF-8 string safely on a char boundary so its byte length never exceeds `max_bytes`.
pub fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = 0;
    for (idx, ch) in input.char_indices() {
        if idx + ch.len_utf8() > max_bytes {
            break;
        }
        end = idx + ch.len_utf8();
    }
    input[..end].to_string()
}

/// Parse `FLOOD_WAIT_<N>` seconds from Telegram MTProto error strings.
pub fn parse_flood_wait_secs(err_msg: &str) -> Option<u64> {
    let idx = err_msg.find("FLOOD_WAIT_")?;
    let digits: String = err_msg[idx + 11..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u64>().ok()
}

/// Safely edit a status message with potentially long text (>4096 Telegram limit),
/// automatically splitting overflow into follow-up chunks so the status never gets stuck.
pub async fn edit_or_chunk_plain(
    status: &Message,
    client: &Client,
    chat: PeerRef,
    header_html: Option<&str>,
    body_plain: &str,
) {
    let prefix_len = header_html.map(|h| h.len() + 2).unwrap_or(0);
    let first_budget = 3850usize.saturating_sub(prefix_len).max(1000);

    let mut remaining = body_plain.trim();
    if remaining.is_empty() {
        let _ = status
            .edit(InputMessage::new().html("⚠️ Tidak ada teks hasil."))
            .await;
        return;
    }

    let first_chunk = truncate_utf8(remaining, first_budget);
    remaining = &remaining[first_chunk.len()..];

    let first_res = if let Some(hdr) = header_html {
        let escaped = escape_html(&first_chunk);
        status
            .edit(InputMessage::new().html(format!("{hdr}\n\n{escaped}")))
            .await
    } else {
        let formatted = markdown_to_telegram_html(&escape_html(&first_chunk));
        status.edit(InputMessage::new().html(&formatted)).await
    };
    if first_res.is_err() {
        let _ = status.edit(InputMessage::new().text(&first_chunk)).await;
    }

    let mut extra_sent = 0usize;
    while !remaining.is_empty() && extra_sent < 3 {
        let chunk = truncate_utf8(remaining, 3900);
        remaining = &remaining[chunk.len()..];
        let formatted = markdown_to_telegram_html(&escape_html(&chunk));
        if client
            .send_message(chat, InputMessage::new().html(&formatted))
            .await
            .is_err()
        {
            let _ = client
                .send_message(chat, InputMessage::new().text(&chunk))
                .await;
        }
        extra_sent += 1;
    }
}

/// Reusable inline bot sender with per-client `PeerRef` cache (prevents ResolveUsername FloodWait)
/// and UTF-8 safe 240-byte query truncation (Telegram hard limit is 256).
pub async fn send_inline_to_peer(
    mgr: &ClientManager,
    client: &Client,
    owner_uid: i64,
    dest: PeerRef,
    query: &str,
) -> bool {
    send_inline_to_peer_with_reply(mgr, client, owner_uid, dest, query, None).await
}

/// Same as [`send_inline_to_peer`], with optional `reply_to_msg_id` so inline cards (`.help`, `.menu`, `.alive`)
/// reply directly to the command message just like `.ping` and v1!
pub async fn send_inline_to_peer_with_reply(
    mgr: &ClientManager,
    client: &Client,
    owner_uid: i64,
    dest: PeerRef,
    query: &str,
    reply_to_msg_id: Option<i32>,
) -> bool {
    send_inline_to_peer_returning_id(mgr, client, owner_uid, dest, query, reply_to_msg_id)
        .await
        .is_some()
}

/// Send an inline bot query result and return `Some(sent_msg_id)` (or `Some(0)` if sent without message ID in Updates)
/// so callers like PM Permit can track and delete previous warning messages on `.ok`.
pub async fn send_inline_to_peer_returning_id(
    mgr: &ClientManager,
    client: &Client,
    owner_uid: i64,
    dest: PeerRef,
    query: &str,
    reply_to_msg_id: Option<i32>,
) -> Option<i32> {
    use grammers_tl_types as tl;
    use rand::Rng;

    let clean = mgr.config().username_bot.trim().trim_start_matches('@');
    if clean.is_empty() {
        return None;
    }
    let safe_query = truncate_utf8(query, 240);

    let bot_ref = if let Some(cached) = mgr.get_cached_inline_bot(owner_uid) {
        cached
    } else {
        let Ok(Some(bot_peer)) = client.resolve_username(clean).await else {
            return None;
        };
        let Ok(Some(resolved)) = bot_peer.to_ref().await else {
            return None;
        };
        mgr.set_cached_inline_bot(owner_uid, resolved);
        resolved
    };

    mgr.cache_inline_peer(owner_uid, peer_id_to_bot_api_id(dest.id), dest);

    let bot_results = match client
        .invoke(&tl::functions::messages::GetInlineBotResults {
            bot: bot_ref.into(),
            peer: dest.into(),
            geo_point: None,
            query: safe_query,
            offset: String::new(),
        })
        .await
    {
        Ok(tl::enums::messages::BotResults::Results(r)) => r,
        Err(_) => {
            // Invalidate cached bot PeerRef once in case access_hash rotated
            mgr.clear_cached_inline_bot(owner_uid);
            return None;
        }
    };

    let first = bot_results.results.first()?;
    let result_id = match first {
        tl::enums::BotInlineResult::Result(r) => r.id.clone(),
        tl::enums::BotInlineResult::BotInlineMediaResult(r) => r.id.clone(),
    };

    let build_req = |reply_id: Option<i32>| -> tl::functions::messages::SendInlineBotResult {
        let random_id: i64 = rand::rng().random();
        let reply_to = reply_id.map(|mid| {
            tl::types::InputReplyToMessage {
                reply_to_msg_id: mid,
                top_msg_id: None,
                reply_to_peer_id: None,
                quote_text: None,
                quote_entities: None,
                quote_offset: None,
                monoforum_peer_id: None,
                todo_item_id: None,
                poll_option: None,
                quote_rich: None,
            }
            .into()
        });
        tl::functions::messages::SendInlineBotResult {
            silent: false,
            background: false,
            clear_draft: false,
            hide_via: false,
            peer: dest.into(),
            reply_to,
            random_id,
            query_id: bot_results.query_id,
            id: result_id.clone(),
            schedule_date: None,
            send_as: None,
            quick_reply_shortcut: None,
            allow_paid_stars: None,
        }
    };

    let updates = match client.invoke(&build_req(reply_to_msg_id)).await {
        Ok(u) => u,
        Err(_) if reply_to_msg_id.is_some() => {
            // Fallback without reply_to in case original message was deleted concurrently
            client.invoke(&build_req(None)).await.ok()?
        }
        Err(_) => return None,
    };

    Some(extract_sent_msg_id_from_updates(&updates).unwrap_or(0))
}

pub(crate) fn extract_sent_msg_id_from_updates(updates: &grammers_tl_types::enums::Updates) -> Option<i32> {
    use grammers_tl_types::enums::{Message as TlMsg, Update, Updates};
    match updates {
        Updates::UpdateShortSentMessage(u) => Some(u.id),
        Updates::Updates(u) => u.updates.iter().find_map(|upd| match upd {
            Update::MessageId(m) => Some(m.id),
            Update::NewMessage(nm) => match &nm.message {
                TlMsg::Message(m) => Some(m.id),
                _ => None,
            },
            Update::NewChannelMessage(nm) => match &nm.message {
                TlMsg::Message(m) => Some(m.id),
                _ => None,
            },
            _ => None,
        }),
        Updates::Combined(u) => u.updates.iter().find_map(|upd| match upd {
            Update::MessageId(m) => Some(m.id),
            Update::NewMessage(nm) => match &nm.message {
                TlMsg::Message(m) => Some(m.id),
                _ => None,
            },
            Update::NewChannelMessage(nm) => match &nm.message {
                TlMsg::Message(m) => Some(m.id),
                _ => None,
            },
            _ => None,
        }),
        _ => None,
    }
}

/// Convert `grammers` `PeerId` to Bot-API / Pyrogram-style signed chat ID (`-100...` for channels).
pub fn peer_id_to_bot_api_id(pid: PeerId) -> i64 {
    let Some(bare) = pid.bare_id() else {
        return 0;
    };
    match pid.kind() {
        PeerKind::User => bare,
        PeerKind::Chat => -bare,
        PeerKind::Channel => -1_000_000_000_000 - bare,
    }
}

/// Returns `true` if `name` (lowercase) is a registered userbot command.
/// Used by non-prefix (`none`) mode so normal chat sentences never trigger command dispatch or `topcmd` writes.
pub fn is_known_command(name: &str) -> bool {
    matches!(
        name,
        "copy" | "copyme" | "mcopy" | "scopy" | "send" | "sendme" | "cancelcopy"
        | "startvc" | "stopvc" | "vctitle" | "judulos" | "joinvc" | "naik" | "gbut" | "runyek" | "leavevc" | "turun" | "end"
        | "gcast" | "gikes" | "cancelgcast" | "addbl" | "delbl" | "listbl"
        | "del" | "purge" | "pin" | "unpin" | "kick" | "ban" | "unban" | "mute" | "unmute" | "gban" | "ungban" | "listgban" | "gbanlist" | "zombies" | "join" | "leave" | "kickme"
        | "afk" | "unafk" | "pmpermit" | "ok" | "approve" | "no" | "disapprove"
        | "pmwlcm" | "setpmwlcm" | "wlcm" | "setwlcm"
        | "save" | "addnote" | "get" | "sget" | "notes" | "clear" | "delnote" | "delallnote" | "filter" | "filters" | "stop" | "addsudo" | "delsudo" | "listsudo"
        | "ping" | "setemoji" | "alive" | "help" | "menu" | "prefix" | "setprefix" | "id" | "whois" | "info" | "tagall" | "canceltag" | "batal" | "spam" | "dspam" | "tr" | "translate" | "saran"
        | "autoreact" | "delreact" | "listreact" | "lock" | "unlock" | "locks" | "staff" | "admins" | "invite" | "stats"
        | "hitung" | "calc" | "calculator" | "kalkulator" | "font" | "qrgen" | "remind" | "reminder" | "remindme" | "reminderme" | "sremind" | "sreminder" | "sremindme" | "sreminderme" | "price" | "conv" | "convert" | "adzan" | "tgm" | "ai" | "ask" | "openai" | "limit" | "sg"
        | "p" | "l" | "hai" | "hay" | "lipkol" | "love" | "lope" | "sayang" | "cinta" | "dino" | "heli" | "babi" | "santet" | "addanim" | "delanim" | "listanim"
        | "dl" | "pic" | "vid" | "video" | "song" | "lagu" | "togif" | "tomp3" | "toaudio" | "toogg" | "tovoice" | "tosticker" | "toimg" | "toimage" | "mtoi" | "kang" | "tiny" | "mmf" | "stt" | "packinfo" | "q" | "carbon" | "rmbg" | "ocr" | "qrread" | "write" | "nulis" | "tulis" | "bon" | "nota" | "tolink" | "totext"
        | "logs" | "logdel" | "setlogs" | "setting" | "mdhelp" | "markdownhelp" | "pdftoimg" | "imgtopdf" | "addpost" | "delpost" | "listpost" | "getpost" | "post" | "msg" | "asupan" | "ayang" | "ayang2" | "suit" | "uno" | "cilikai"
    )
}

/// Main command dispatcher routing all Wave-1 & Wave-2 plugins.
/// Map any userbot command name to its human-readable Plugin / Module category for dashboard analytics.
pub fn command_plugin_category(cmd: &str) -> &'static str {
    match cmd.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
        "copy" | "copyme" | "mcopy" | "scopy" | "send" | "sendme" | "cancelcopy" => {
            "Copy & Media"
        }
        "startvc" | "stopvc" | "vctitle" | "judulos" | "joinvc" | "naik" | "gbut" | "runyek"
        | "leavevc" | "turun" | "end" => "Voice Chat",
        "gcast" | "gikes" | "cancelgcast" | "addbl" | "delbl" | "listbl" => "Gcast & Blacklist",
        "del" | "purge" | "pin" | "unpin" | "kick" | "ban" | "unban" | "mute" | "unmute"
        | "gban" | "ungban" | "listgban" | "gbanlist" | "zombies" | "join" | "leave"
        | "kickme" => "Admin & Moderasi",
        "afk" | "unafk" | "pmpermit" | "ok" | "approve" | "no" | "disapprove" | "pmwlcm"
        | "setpmwlcm" | "wlcm" | "setwlcm" => "AFK, PM Permit & Welcome",
        "save" | "addnote" | "get" | "sget" | "notes" | "clear" | "delnote" | "delallnote"
        | "filter" | "filters" | "stop" | "addsudo" | "delsudo" | "listsudo" | "mdhelp"
        | "markdownhelp" => "Notes, Filter & Sudo",
        "ping" | "setemoji" | "alive" | "help" | "menu" | "prefix" | "setprefix" | "id"
        | "whois" | "info" | "tagall" | "canceltag" | "batal" | "spam" | "dspam" | "tr"
        | "translate" | "saran" => "Core Tools",
        "autoreact" | "delreact" | "listreact" | "lock" | "unlock" | "locks" | "staff"
        | "admins" | "invite" | "stats" => "AutoReact & Grup",
        "hitung" | "calc" | "calculator" | "kalkulator" | "font" | "qrgen" | "remind"
        | "reminder" | "remindme" | "reminderme" | "sremind" | "sreminder" | "sremindme"
        | "sreminderme" | "price" | "conv" | "convert" | "adzan" | "tgm" | "ai" | "ask"
        | "openai" | "limit" | "sg" | "cilikai" => "AI & Utilitas",
        "p" | "l" | "hai" | "hay" | "lipkol" | "love" | "lope" | "sayang" | "cinta" | "dino"
        | "heli" | "babi" | "santet" | "addanim" | "delanim" | "listanim" => "Fun & Animasi",
        "dl" | "pic" | "vid" | "video" | "song" | "lagu" => "Downloader & Media",
        "togif" | "tomp3" | "toaudio" | "toogg" | "tovoice" | "tosticker" | "toimg" | "toimage"
        | "mtoi" | "kang" | "tiny" | "mmf" | "stt" | "packinfo" | "q" | "carbon" | "rmbg"
        | "ocr" | "qrread" | "write" | "nulis" | "tulis" | "bon" | "nota" | "tolink"
        | "totext" | "pdftoimg" | "imgtopdf" => "Sticker & Editing",
        "logs" | "logdel" | "setlogs" | "setting" | "addpost" | "delpost" | "listpost"
        | "getpost" | "post" | "msg" | "asupan" | "ayang" | "ayang2" | "suit" | "uno" => {
            "Social, Logger & Games"
        }
        _ => "Lainnya",
    }
}

pub async fn dispatch_command(ctx: CommandContext<'_>) {
    let name = ctx.cmd.name.clone();
    if is_known_command(&name) {
        let plugin = command_plugin_category(&name);
        tracing::info!(user_id = ctx.user_id, cmd = %name, plugin, "Command executed");
        let _ = ctx.mgr.db().increment_top_cmd(&name).await;
    }

    match name.as_str() {
        // ==================== COPY & MEDIA STREAMING ====================
        "copy" => copy_vc::cmd_copy(&ctx, false, false).await,
        "copyme" => copy_vc::cmd_copy(&ctx, true, false).await,
        "mcopy" => copy_vc::cmd_copy(&ctx, false, true).await,
        "scopy" => copy_vc::cmd_scopy(&ctx).await,
        "send" => copy_vc::cmd_send(&ctx, false).await,
        "sendme" => copy_vc::cmd_send(&ctx, true).await,
        "cancelcopy" => copy_vc::cmd_cancelcopy(&ctx).await,

        // ==================== VOICE CHAT (HYBRID NTGCALLS) ====================
        "startvc" => copy_vc::cmd_startvc(&ctx).await,
        "stopvc" => copy_vc::cmd_stopvc(&ctx).await,
        "vctitle" | "judulos" => copy_vc::cmd_vctitle(&ctx).await,
        "joinvc" | "naik" => copy_vc::cmd_joinvc(&ctx, "cilikvc.mp3").await,
        "gbut" => copy_vc::cmd_joinvc(&ctx, "cilikvc.mp3").await,
        "runyek" => copy_vc::cmd_joinvc(&ctx, "yanto.mp3").await,
        "leavevc" | "turun" | "end" => copy_vc::cmd_leavevc(&ctx).await,

        // ==================== GCAST & BLACKLIST ====================
        "gcast" | "gikes" => gcast::cmd_gcast(&ctx).await,
        "cancelgcast" => gcast::cmd_cancelgcast(&ctx).await,
        "addbl" => gcast::cmd_addbl(&ctx).await,
        "delbl" => gcast::cmd_delbl(&ctx).await,
        "listbl" => gcast::cmd_listbl(&ctx).await,

        // ==================== ADMIN & MODERATION ====================
        "del" => admin::cmd_del(&ctx).await,
        "purge" => admin::cmd_purge(&ctx).await,
        "pin" => admin::cmd_pin(&ctx).await,
        "unpin" => admin::cmd_unpin(&ctx).await,
        "kick" => admin::cmd_kick(&ctx).await,
        "ban" => admin::cmd_ban(&ctx).await,
        "unban" => admin::cmd_unban(&ctx).await,
        "mute" => admin::cmd_mute(&ctx).await,
        "unmute" => admin::cmd_unmute(&ctx).await,
        "gban" => admin::cmd_gban(&ctx).await,
        "ungban" => admin::cmd_ungban(&ctx).await,
        "listgban" | "gbanlist" => admin::cmd_listgban(&ctx).await,
        "zombies" => admin::cmd_zombies(&ctx).await,
        "join" => admin::cmd_join(&ctx).await,
        "leave" | "kickme" => admin::cmd_leave(&ctx).await,

        // ==================== AFK, PM PERMIT & PM WELCOME ====================
        "afk" => afk_pm::cmd_afk(&ctx).await,
        "unafk" => afk_pm::cmd_unafk(&ctx).await,
        "pmpermit" => afk_pm::cmd_pmpermit(&ctx).await,
        "ok" | "approve" => afk_pm::cmd_approve(&ctx, true).await,
        "no" | "disapprove" => afk_pm::cmd_approve(&ctx, false).await,
        "pmwlcm" | "wlcm" => afk_pm::cmd_pmwlcm(&ctx).await,
        "setpmwlcm" | "setwlcm" => afk_pm::cmd_setpmwlcm(&ctx).await,

        // ==================== NOTES, FILTERS & SUDO ====================
        "save" | "addnote" => notes_filters::cmd_save_note(&ctx).await,
        "get" => notes_filters::cmd_get_note(&ctx, false).await,
        "sget" => notes_filters::cmd_get_note(&ctx, true).await,
        "notes" => notes_filters::cmd_list_notes(&ctx).await,
        "clear" | "delnote" => notes_filters::cmd_delete_note(&ctx).await,
        "delallnote" => notes_filters::cmd_delete_all_notes(&ctx).await,
        "filter" => notes_filters::cmd_save_filter(&ctx).await,
        "filters" => notes_filters::cmd_list_filters(&ctx).await,
        "stop" => notes_filters::cmd_delete_filter(&ctx).await,
        "addsudo" => notes_filters::cmd_sudo(&ctx, true).await,
        "delsudo" => notes_filters::cmd_sudo(&ctx, false).await,
        "listsudo" => notes_filters::cmd_list_sudo(&ctx).await,

        // ==================== CORE TOOLS & UTILITIES ====================
        "ping" => tools::cmd_ping(&ctx).await,
        "setemoji" => tools::cmd_setemoji(&ctx).await,
        "alive" => tools::cmd_alive(&ctx).await,
        "help" | "menu" => tools::cmd_help(&ctx).await,
        "prefix" | "setprefix" => tools::cmd_prefix(&ctx).await,
        "id" => tools::cmd_id(&ctx).await,
        "whois" | "info" => tools::cmd_whois(&ctx).await,
        "tagall" => tools::cmd_tagall(&ctx).await,
        "canceltag" | "batal" => tools::cmd_canceltag(&ctx).await,
        "spam" => tools::cmd_spam(&ctx, false).await,
        "dspam" => tools::cmd_spam(&ctx, true).await,
        "tr" | "translate" => tools::cmd_translate(&ctx).await,
        "saran" => tools::cmd_saran(&ctx).await,

        // ==================== WAVE-3: AUTOREACT, LOCKS, GROUP INFO ====================
        "autoreact" => autoreact::cmd_autoreact(&ctx).await,
        "delreact" => autoreact::cmd_delreact(&ctx).await,
        "listreact" => autoreact::cmd_listreact(&ctx).await,
        "lock" => locks_group::cmd_lock(&ctx, true).await,
        "unlock" => locks_group::cmd_lock(&ctx, false).await,
        "locks" => locks_group::cmd_locks(&ctx).await,
        "staff" | "admins" => locks_group::cmd_staff(&ctx).await,
        "invite" => locks_group::cmd_invite(&ctx).await,
        "stats" => locks_group::cmd_stats(&ctx).await,

        // ==================== WAVE-3: UTILITIES, CRYPTO, AI, QR, REMINDERS ====================
        "hitung" | "calc" | "calculator" | "kalkulator" => utilities::cmd_kalkulator(&ctx).await,
        "font" => utilities::cmd_font(&ctx).await,
        "qrgen" => utilities::cmd_qrgen(&ctx).await,
        "remind" | "reminder" => utilities::cmd_remind(&ctx, false, false).await,
        "remindme" | "reminderme" => utilities::cmd_remind(&ctx, true, false).await,
        "sremind" | "sreminder" => utilities::cmd_remind(&ctx, false, true).await,
        "sremindme" | "sreminderme" => utilities::cmd_remind(&ctx, true, true).await,
        "price" => utilities::cmd_crypto_price(&ctx).await,
        "conv" | "convert" => utilities::cmd_crypto_conv(&ctx).await,
        "adzan" => utilities::cmd_adzan(&ctx).await,
        "tgm" => utilities::cmd_telegraph(&ctx).await,
        "ai" | "ask" | "openai" => utilities::cmd_ai(&ctx).await,
        "limit" => utilities::cmd_limit(&ctx).await,
        "sg" => utilities::cmd_sangmata(&ctx).await,

        // ==================== WAVE-3: FUN & ANIMATIONS ====================
        "p" => fun_anim::cmd_quick_edit(&ctx, "Assalamualaikum").await,
        "l" => fun_anim::cmd_quick_edit(&ctx, "Waalaikumsalam").await,
        "hai" | "hay" | "lipkol" | "love" | "lope" | "sayang" | "cinta" | "dino" | "heli"
        | "babi" | "santet" => fun_anim::cmd_builtin_anim(&ctx, name.as_str()).await,
        "addanim" => fun_anim::cmd_addanim(&ctx).await,
        "delanim" => fun_anim::cmd_delanim(&ctx).await,
        "listanim" => fun_anim::cmd_listanim(&ctx).await,

        // ==================== FULL PARITY: DOWNLOADER, MEDIA, STICKER, AUDIO ====================
        "dl" => media_dl::cmd_dl(&ctx).await,
        "pic" => media_dl::cmd_pic(&ctx).await,
        "vid" | "video" => media_dl::cmd_youtube(&ctx, false).await,
        "song" | "lagu" => media_dl::cmd_youtube(&ctx, true).await,
        "togif" => media_edit::cmd_togif(&ctx).await,
        "tomp3" | "toaudio" => media_edit::cmd_tomp3(&ctx).await,
        "toogg" | "tovoice" => media_edit::cmd_toogg(&ctx).await,
        "tosticker" => media_edit::cmd_tosticker(&ctx).await,
        "toimg" | "toimage" | "mtoi" => media_edit::cmd_toimg(&ctx).await,
        "kang" => media_edit::cmd_kang(&ctx).await,
        "tiny" => media_edit::cmd_tiny(&ctx).await,
        "mmf" => media_edit::cmd_mmf(&ctx).await,
        "stt" => media_edit::cmd_stt(&ctx).await,
        "packinfo" => media_edit::cmd_packinfo(&ctx).await,
        "q" => media_edit::cmd_quotly(&ctx).await,
        "carbon" => media_edit::cmd_carbon(&ctx).await,
        "rmbg" => media_edit::cmd_rmbg(&ctx).await,
        "ocr" => media_edit::cmd_ocr(&ctx).await,
        "qrread" => media_edit::cmd_qrread(&ctx).await,
        "write" | "nulis" | "tulis" => media_edit::cmd_write(&ctx).await,
        "bon" | "nota" => media_edit::cmd_bon(&ctx).await,
        "tolink" => media_edit::cmd_tolink(&ctx).await,
        "totext" => media_edit::cmd_totext(&ctx).await,

        // ==================== FULL PARITY: LOGGER, AUTOPOST, SECRET, FUN, GAMES, CILIKAI ====================
        "logs" => social_games::cmd_logs(&ctx).await,
        "logdel" => social_games::cmd_logdel(&ctx).await,
        "setlogs" => social_games::cmd_setlogs(&ctx).await,
        "setting" => social_games::cmd_setting(&ctx).await,
        "mdhelp" | "markdownhelp" => notes_filters::cmd_mdhelp(&ctx).await,
        "pdftoimg" => social_games::cmd_pdf_inline_shortcut(&ctx, "pdftoimg").await,
        "imgtopdf" => social_games::cmd_pdf_inline_shortcut(&ctx, "imgtopdf").await,
        "addpost" => social_games::cmd_addpost(&ctx).await,
        "delpost" => social_games::cmd_delpost(&ctx).await,
        "listpost" | "getpost" => social_games::cmd_listpost(&ctx).await,
        "post" => social_games::cmd_post(&ctx).await,
        "msg" => social_games::cmd_secret_msg(&ctx).await,
        "asupan" => {
            social_games::cmd_channel_random_media(
                &ctx,
                "asupancilihehskbot",
                "<i>Asupan yang baik adalah makan 3x sehari dan minum air putih 8 gelas sehari...</i>",
            )
            .await
        }
        "ayang" => {
            social_games::cmd_channel_random_media(
                &ctx,
                "CeweLogoPack",
                "Ayang tidak ditemukan, karena kamu jomblo!",
            )
            .await
        }
        "ayang2" => {
            social_games::cmd_channel_random_media(
                &ctx,
                "fotocoworandom",
                "Ayang tidak ditemukan, karena kamu jomblo!",
            )
            .await
        }
        "suit" => social_games::cmd_suit(&ctx).await,
        "uno" => social_games::cmd_uno(&ctx).await,
        "cilikai" => social_games::cmd_cilikai(&ctx).await,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html_special_characters_safely() {
        assert_eq!(
            escape_html("Tom & Jerry <HD> \"2026\""),
            "Tom &amp; Jerry &lt;HD&gt; &quot;2026&quot;"
        );
    }

    #[test]
    fn truncates_utf8_on_valid_char_boundaries() {
        let emoji = "🔥".repeat(10); // 40 bytes
        let cut = truncate_utf8(&emoji, 10);
        assert!(cut.len() <= 10);
        assert_eq!(cut, "🔥🔥");
    }

    #[test]
    fn formats_pm_welcome_placeholders_safely() {
        let out = afk_pm::format_pm_welcome_text(
            "<b>Welcome {mention}</b> ({name} | {username} | {id})",
            "Ria <Owner>",
            Some("riaa_userbot"),
            12345,
        );
        assert!(out.contains("Ria &lt;Owner&gt;"));
        assert!(out.contains("@riaa_userbot"));
        assert!(out.contains("12345"));
        assert!(out.contains("tg://user?id=12345"));
    }

    #[test]
    fn converts_markdown_bold_and_preserves_html_and_urls() {
        let out = markdown_to_telegram_html(
            "Halo **Riaa Pro** & __italic__ `**literal**` <a href=\"https://t.me/my__bot\">link</a> ~~coret~~ ||rahasia||",
        );
        assert_eq!(
            out,
            "Halo <b>Riaa Pro</b> & <i>italic</i> <code>**literal**</code> <a href=\"https://t.me/my__bot\">link</a> <s>coret</s> <tg-spoiler>rahasia</tg-spoiler>"
        );
        // Existing <code> tags stay untouched
        assert_eq!(
            markdown_to_telegram_html("<code>**stay**</code> **bold**"),
            "<code>**stay**</code> <b>bold</b>"
        );
    }

    #[test]
    fn parses_telegram_flood_wait_seconds() {
        assert_eq!(parse_flood_wait_secs("RPC error 420: FLOOD_WAIT_42 (value: 42)"), Some(42));
        assert_eq!(parse_flood_wait_secs("CONNECTION_RESET"), None);
    }
}

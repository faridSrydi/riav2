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
            if send_html_to_peer(self.client, peer_ref, html_str, Some(self.msg.id()))
                .await
                .is_some()
            {
                return;
            }
            if send_html_to_peer(self.client, peer_ref, html_str, None)
                .await
                .is_some()
            {
                return;
            }
        }
        if self.is_saved_messages() {
            let self_ref = PeerRef {
                id: PeerId::self_user(),
                auth: PeerAuth::default(),
            };
            if send_html_to_peer(self.client, self_ref, html_str, Some(self.msg.id()))
                .await
                .is_some()
            {
                return;
            }
            if send_html_to_peer(self.client, self_ref, html_str, None)
                .await
                .is_some()
            {
                return;
            }
        }
        let primary = input_message_from_html(html_str);
        if self.msg.reply(primary).await.is_ok() {
            return;
        }
        let stripped = strip_custom_emoji_tags(html_str);
        if self
            .msg
            .reply(InputMessage::new().html(&stripped))
            .await
            .is_err()
        {
            if let Err(e) = self.msg.reply(InputMessage::new().text(&stripped)).await {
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
            let has_ce = html_has_custom_emoji(html_str);
            if let Some(peer_ref) = self.current_peer_ref().await {
                if self
                    .client
                    .edit_message(peer_ref, self.msg.id(), input_message_from_html(html_str))
                    .await
                    .is_ok()
                {
                    return;
                }
                if has_ce {
                    let stripped = strip_custom_emoji_tags(html_str);
                    if self
                        .client
                        .edit_message(peer_ref, self.msg.id(), InputMessage::new().html(&stripped))
                        .await
                        .is_ok()
                    {
                        return;
                    }
                }
            }
            if self
                .msg
                .edit(input_message_from_html(html_str))
                .await
                .is_ok()
            {
                return;
            }
            if has_ce {
                let stripped = strip_custom_emoji_tags(html_str);
                if self
                    .msg
                    .edit(InputMessage::new().html(&stripped))
                    .await
                    .is_ok()
                {
                    return;
                }
            }
        }
        self.reply_html(html_str).await;
    }

    /// Upload a local file to Telegram using the Turbo Multi-Socket + Pipelined Media Pool
    /// (`TCP_NODELAY = true`, 4 MiB buffers, 12 concurrent upload streams, No-Gzip, 10x retry).
    pub async fn upload_file_fast(
        &self,
        path: impl AsRef<std::path::Path>,
    ) -> anyhow::Result<grammers_client::media::Uploaded> {
        let mctx = self.mgr.copy_engine().media_client(self.user_id);
        self.mgr
            .copy_engine()
            .upload_local_file_turbo(self.client, mctx, path.as_ref())
            .await
    }

    /// Download any Telegram `Message` media to `dst_path` using the Turbo Multi-Socket + Pipelined
    /// Media Pool (`TCP_NODELAY = true`, 12 concurrent download streams, auto `file_reference` refresh).
    pub async fn download_msg_media_fast(
        &self,
        msg: &Message,
        dst_path: impl AsRef<std::path::Path>,
    ) -> anyhow::Result<bool> {
        let mctx = self.mgr.copy_engine().media_client(self.user_id);
        let peer = self.current_peer_ref().await;
        cilik_copy::download_message_media_turbo(
            self.mgr.copy_engine(),
            self.client,
            mctx,
            peer,
            msg,
            dst_path.as_ref(),
        )
        .await
    }

    /// Return the byte offset inside `self.msg.text()` where the arguments after `skip_tokens`
    /// whitespace-separated argument tokens begin (preserving exact UTF-16 alignment for entities
    /// and preserving newlines inside the remaining body).
    pub fn args_byte_offset(&self, skip_tokens: usize) -> Option<usize> {
        let text = self.msg.text();
        let trimmed = text.trim_start();

        let after_prefix = if self.cmd.prefix.is_empty() {
            trimmed
        } else {
            crate::command::strip_prefix_emoji_tolerant(trimmed, &self.cmd.prefix)?
        };
        let after_prefix_ws = after_prefix.trim_start();
        let cmd_token_len = after_prefix_ws
            .find(char::is_whitespace)
            .unwrap_or(after_prefix_ws.len());
        let mut cursor = &after_prefix_ws[cmd_token_len..];

        for _ in 0..skip_tokens {
            cursor = cursor.trim_start();
            if cursor.is_empty() {
                return None;
            }
            let tok_len = cursor.find(char::is_whitespace).unwrap_or(cursor.len());
            cursor = &cursor[tok_len..];
        }

        cursor = cursor.trim_start();
        if cursor.is_empty() {
            return None;
        }
        let base_ptr = text.as_ptr() as usize;
        let cur_ptr = cursor.as_ptr() as usize;
        Some(cur_ptr.saturating_sub(base_ptr))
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

/// Returns `true` if `html` contains a Telegram `<tg-emoji ...>` or legacy `<emoji id=...>` tag.
pub fn html_has_custom_emoji(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("<tg-emoji") || lower.contains("<emoji ")
}

/// Normalize legacy Pyrogram `<emoji id=123>🔥</emoji>` tags and single-quoted `<tg-emoji emoji-id='123'>`
/// into standard Telegram HTML `<tg-emoji emoji-id="123">🔥</tg-emoji>`.
pub fn normalize_custom_emoji_tags(html: &str) -> String {
    if !html_has_custom_emoji(html) {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + 32);
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after_lt = &rest[lt..];
        let Some(gt) = after_lt.find('>') else {
            out.push_str(after_lt);
            return out;
        };
        let tag = &after_lt[..=gt];
        let tag_lower = tag.to_ascii_lowercase();

        if tag_lower.starts_with("<emoji ") {
            if let Some(doc_id) = extract_numeric_attr(tag, "id") {
                out.push_str(&format!("<tg-emoji emoji-id=\"{doc_id}\">"));
                rest = &after_lt[gt + 1..];
                continue;
            }
        } else if tag_lower == "</emoji>" {
            out.push_str("</tg-emoji>");
            rest = &after_lt[gt + 1..];
            continue;
        } else if tag_lower.starts_with("<tg-emoji") {
            if let Some(doc_id) = extract_numeric_attr(tag, "emoji-id")
                .or_else(|| extract_numeric_attr(tag, "id"))
            {
                out.push_str(&format!("<tg-emoji emoji-id=\"{doc_id}\">"));
                rest = &after_lt[gt + 1..];
                continue;
            }
        }

        out.push_str(tag);
        rest = &after_lt[gt + 1..];
    }
    out.push_str(rest);
    out
}

/// Strip `<tg-emoji ...>` / `</tg-emoji>` / `<emoji ...>` / `</emoji>` wrapper tags while keeping
/// the inner fallback emoji and all other HTML formatting tags (`<b>`, `<i>`, `<code>`, `<a>`, etc.).
pub fn strip_custom_emoji_tags(html: &str) -> String {
    if !html_has_custom_emoji(html) {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after_lt = &rest[lt..];
        let Some(gt) = after_lt.find('>') else {
            out.push_str(after_lt);
            return out;
        };
        let tag = &after_lt[..=gt];
        let tag_lower = tag.to_ascii_lowercase();
        if tag_lower.starts_with("<tg-emoji")
            || tag_lower == "</tg-emoji>"
            || tag_lower.starts_with("<emoji ")
            || tag_lower == "</emoji>"
        {
            rest = &after_lt[gt + 1..];
            continue;
        }
        out.push_str(tag);
        rest = &after_lt[gt + 1..];
    }
    out.push_str(rest);
    out
}

fn extract_numeric_attr(tag: &str, attr_name: &str) -> Option<i64> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let pos = lower.find(&needle)?;
    let val_slice = tag[pos + needle.len()..].trim_start();
    let digits: String = val_slice
        .trim_start_matches('"')
        .trim_start_matches('\'')
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<i64>().ok()
    }
}

/// Parse Telegram HTML into `(plain_text, TL MessageEntity list)` WITH full support for
/// `<tg-emoji emoji-id="...">` and legacy `<emoji id=...>`, which `grammers-client` v0.12's
/// built-in `InputMessage::html()` drops.
pub fn parse_html_with_custom_emoji(
    html: &str,
) -> (String, Vec<grammers_tl_types::enums::MessageEntity>) {
    use grammers_tl_types as tl;

    const EMOJI_SCHEME: &str = "tg://cilik-emoji?id=";
    let normalized = normalize_custom_emoji_tags(html);

    let mut rewritten = String::with_capacity(normalized.len() + 32);
    let mut rest = normalized.as_str();
    while let Some(lt) = rest.find('<') {
        rewritten.push_str(&rest[..lt]);
        let after_lt = &rest[lt..];
        let Some(gt) = after_lt.find('>') else {
            rewritten.push_str(after_lt);
            rest = "";
            break;
        };
        let tag = &after_lt[..=gt];
        let tag_lower = tag.to_ascii_lowercase();
        if tag_lower.starts_with("<tg-emoji") {
            if let Some(doc_id) = extract_numeric_attr(tag, "emoji-id") {
                let after_open = &after_lt[gt + 1..];
                let after_open_lower = after_open.to_ascii_lowercase();
                if let Some(close_pos) = after_open_lower.find("</tg-emoji>") {
                    let inner = &after_open[..close_pos];
                    rewritten.push_str(&format!("<a href=\"{EMOJI_SCHEME}{doc_id}\">{inner}</a>"));
                    rest = &after_open[close_pos + "</tg-emoji>".len()..];
                    continue;
                }
            }
        }
        rewritten.push_str(tag);
        rest = &after_lt[gt + 1..];
    }
    rewritten.push_str(rest);

    let (plain, mut entities) = grammers_client::parsers::parse_html_message(&rewritten);
    for ent in &mut entities {
        if let tl::enums::MessageEntity::TextUrl(u) = ent {
            if let Some(id_str) = u.url.strip_prefix(EMOJI_SCHEME) {
                if let Ok(doc_id) = id_str.parse::<i64>() {
                    *ent = tl::enums::MessageEntity::CustomEmoji(
                        tl::types::MessageEntityCustomEmoji {
                            offset: u.offset,
                            length: u.length,
                            document_id: doc_id,
                        },
                    );
                }
            }
        }
    }
    (plain, entities)
}

/// Build an `InputMessage` from Telegram HTML, automatically upgrading `<tg-emoji>` / `<emoji id=...>`
/// tags into real MTProto `MessageEntityCustomEmoji` entities.
pub fn input_message_from_html(html: &str) -> InputMessage {
    if !html_has_custom_emoji(html) {
        return InputMessage::new().html(html);
    }
    let (plain, entities) = parse_html_with_custom_emoji(html);
    InputMessage::new().text(plain).fmt_entities(entities)
}

/// Send Telegram HTML (including Premium `<tg-emoji>` entities) to `peer_ref` with automatic
/// fallback for non-Premium accounts (`strip_custom_emoji_tags` -> plain text).
pub async fn send_html_to_peer(
    client: &Client,
    peer_ref: PeerRef,
    html: &str,
    reply_to: Option<i32>,
) -> Option<Message> {
    let has_ce = html_has_custom_emoji(html);
    let mut primary = input_message_from_html(html);
    if let Some(rid) = reply_to {
        primary = primary.reply_to(Some(rid));
    }
    if let Ok(sent) = client.send_message(peer_ref, primary).await {
        return Some(sent);
    }
    if has_ce {
        let stripped = strip_custom_emoji_tags(html);
        let mut fb_html = InputMessage::new().html(&stripped);
        if let Some(rid) = reply_to {
            fb_html = fb_html.reply_to(Some(rid));
        }
        if let Ok(sent) = client.send_message(peer_ref, fb_html).await {
            return Some(sent);
        }
    }
    let plain_fb = strip_custom_emoji_tags(html);
    let mut fb_txt = InputMessage::new().text(&plain_fb);
    if let Some(rid) = reply_to {
        fb_txt = fb_txt.reply_to(Some(rid));
    }
    client.send_message(peer_ref, fb_txt).await.ok()
}

/// A UTF-16 entity span used to serialize MTProto or Bot API message entities back into valid nested HTML.
#[derive(Debug, Clone)]
pub struct HtmlEntitySpan {
    pub start: usize,
    pub end: usize,
    pub priority: u8,
    pub open_tag: String,
    pub close_tag: String,
}

fn contains_manual_telegram_html_tag(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    const TAGS: &[&str] = &[
        "<b>", "</b>", "<i>", "</i>", "<u>", "</u>", "<s>", "</s>",
        "<code>", "</code>", "<pre>", "</pre>", "<a ", "</a>",
        "<blockquote>", "<blockquote ", "</blockquote>",
        "<tg-spoiler>", "</tg-spoiler>", "<tg-emoji", "</tg-emoji>", "<emoji ",
    ];
    TAGS.iter().any(|t| lower.contains(t))
}

/// Serialize `text` + UTF-16 `HtmlEntitySpan`s into clean, properly nested Telegram HTML.
/// Automatically preserves raw `<...>` tags if the user manually wrote Telegram HTML tags,
/// while escaping stray `<`, `>`, `&` otherwise.
pub fn serialize_utf16_spans_to_html(text: &str, mut spans: Vec<HtmlEntitySpan>) -> String {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let total = utf16.len();
    spans.retain(|s| s.start < s.end && s.start < total);
    for s in &mut spans {
        if s.end > total {
            s.end = total;
        }
    }
    if spans.is_empty() {
        return text.to_string();
    }

    let preserve_raw_html = contains_manual_telegram_html_tag(text);
    let mut points: Vec<usize> = Vec::with_capacity(spans.len() * 2 + 2);
    points.push(0);
    points.push(total);
    for s in &spans {
        points.push(s.start);
        points.push(s.end);
    }
    points.sort_unstable();
    points.dedup();

    let mut out = String::with_capacity(text.len() + spans.len() * 24);
    let mut stack: Vec<HtmlEntitySpan> = Vec::new();

    for win in points.windows(2) {
        let pos = win[0];
        let next_pos = win[1];

        // 1. Close spans ending at `pos` (re-opening inner overlapping spans cleanly)
        if let Some(deepest_idx) = stack.iter().position(|s| s.end <= pos) {
            let mut reopen: Vec<HtmlEntitySpan> = Vec::new();
            while stack.len() > deepest_idx {
                let top = stack.pop().unwrap();
                out.push_str(&top.close_tag);
                if top.end > pos {
                    reopen.push(top);
                }
            }
            for s in reopen.into_iter().rev() {
                out.push_str(&s.open_tag);
                stack.push(s);
            }
        }

        // 2. Open spans starting at `pos` (longer/outer first, then lower priority first)
        let mut starting: Vec<HtmlEntitySpan> = spans
            .iter()
            .filter(|s| s.start == pos)
            .cloned()
            .collect();
        starting.sort_by(|a, b| b.end.cmp(&a.end).then_with(|| a.priority.cmp(&b.priority)));
        for s in starting {
            out.push_str(&s.open_tag);
            stack.push(s);
        }

        // 3. Emit text slice
        if next_pos > pos {
            let seg = String::from_utf16_lossy(&utf16[pos..next_pos]);
            if preserve_raw_html {
                out.push_str(&seg);
            } else {
                out.push_str(&escape_html(&seg));
            }
        }
    }

    while let Some(top) = stack.pop() {
        out.push_str(&top.close_tag);
    }
    out
}

/// Convert an MTProto message (`text` + `fmt_entities()`) starting at `byte_start` into Telegram HTML,
/// preserving Premium Custom Emojis (`<tg-emoji emoji-id="...">`), native formatting, and `[Label](buttonurl:...)`.
pub fn tl_message_to_telegram_html(
    text: &str,
    entities: &[grammers_tl_types::enums::MessageEntity],
    byte_start: usize,
) -> String {
    use grammers_tl_types as tl;

    if byte_start >= text.len() {
        return String::new();
    }
    let slice_raw = &text[byte_start..];
    let lead_ws = slice_raw.len() - slice_raw.trim_start().len();
    let eff_start = byte_start + lead_ws;
    let slice = text[eff_start..].trim_end();
    if slice.is_empty() {
        return String::new();
    }
    if entities.is_empty() {
        return slice.to_string();
    }

    let utf16_base = text[..eff_start].encode_utf16().count();
    let utf16_len = slice.encode_utf16().count();
    let utf16_limit = utf16_base + utf16_len;

    let mut spans: Vec<HtmlEntitySpan> = Vec::new();
    for ent in entities {
        let (off, len, prio, open, close) = match ent {
            tl::enums::MessageEntity::CustomEmoji(e) => (
                e.offset,
                e.length,
                90u8,
                format!("<tg-emoji emoji-id=\"{}\">", e.document_id),
                "</tg-emoji>".to_string(),
            ),
            tl::enums::MessageEntity::Bold(e) => (e.offset, e.length, 20, "<b>".into(), "</b>".into()),
            tl::enums::MessageEntity::Italic(e) => (e.offset, e.length, 25, "<i>".into(), "</i>".into()),
            tl::enums::MessageEntity::Underline(e) => (e.offset, e.length, 30, "<u>".into(), "</u>".into()),
            tl::enums::MessageEntity::Strike(e) => (e.offset, e.length, 35, "<s>".into(), "</s>".into()),
            tl::enums::MessageEntity::Spoiler(e) => {
                (e.offset, e.length, 40, "<tg-spoiler>".into(), "</tg-spoiler>".into())
            }
            tl::enums::MessageEntity::Code(e) => (e.offset, e.length, 70, "<code>".into(), "</code>".into()),
            tl::enums::MessageEntity::Pre(e) => {
                if e.language.trim().is_empty() {
                    (e.offset, e.length, 65, "<pre>".into(), "</pre>".into())
                } else {
                    (
                        e.offset,
                        e.length,
                        65,
                        format!("<pre><code class=\"language-{}\">", escape_html(e.language.trim())),
                        "</code></pre>".into(),
                    )
                }
            }
            tl::enums::MessageEntity::Blockquote(e) => (
                e.offset,
                e.length,
                10,
                if e.collapsed {
                    "<blockquote expandable>".into()
                } else {
                    "<blockquote>".into()
                },
                "</blockquote>".into(),
            ),
            tl::enums::MessageEntity::TextUrl(e) => {
                if e.url
                    .get(..10)
                    .map(|p| p.eq_ignore_ascii_case("buttonurl:"))
                    .unwrap_or(false)
                {
                    (e.offset, e.length, 85, "[".into(), format!("]({})", e.url))
                } else {
                    (
                        e.offset,
                        e.length,
                        50,
                        format!("<a href=\"{}\">", escape_html(&e.url)),
                        "</a>".into(),
                    )
                }
            }
            tl::enums::MessageEntity::MentionName(e) => (
                e.offset,
                e.length,
                50,
                format!("<a href=\"tg://user?id={}\">", e.user_id),
                "</a>".into(),
            ),
            _ => continue,
        };
        if off < 0 || len <= 0 {
            continue;
        }
        let s = off as usize;
        let e = s + (len as usize);
        if e <= utf16_base || s >= utf16_limit {
            continue;
        }
        let rel_s = s.saturating_sub(utf16_base);
        let rel_e = e.min(utf16_limit).saturating_sub(utf16_base);
        if rel_s < rel_e {
            spans.push(HtmlEntitySpan {
                start: rel_s,
                end: rel_e,
                priority: prio,
                open_tag: open,
                close_tag: close,
            });
        }
    }

    serialize_utf16_spans_to_html(slice, spans)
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
        | "afk" | "unafk" | "pmpermit" | "setpmpermit" | "getpmpermit" | "ok" | "approve" | "no" | "disapprove"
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
        "afk" | "unafk" | "pmpermit" | "setpmpermit" | "getpmpermit" | "ok" | "approve" | "no"
        | "disapprove" | "pmwlcm" | "setpmwlcm" | "wlcm" | "setwlcm" => {
            "AFK, PM Permit & Welcome"
        }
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
        "setpmpermit" => afk_pm::cmd_setpmpermit(&ctx).await,
        "getpmpermit" => afk_pm::cmd_getpmpermit(&ctx).await,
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

    #[test]
    fn parses_custom_emoji_html_nested_inside_bold() {
        use grammers_tl_types::enums::MessageEntity;
        let html = "<b><tg-emoji emoji-id=\"5269563867305879894\">🔥</tg-emoji> Promo</b> <emoji id=123456>⚡</emoji>";
        let (plain, entities) = parse_html_with_custom_emoji(html);
        assert_eq!(plain, "🔥 Promo ⚡");
        let custom_ids: Vec<(i32, i32, i64)> = entities
            .iter()
            .filter_map(|e| match e {
                MessageEntity::CustomEmoji(c) => Some((c.offset, c.length, c.document_id)),
                _ => None,
            })
            .collect();
        assert_eq!(
            custom_ids,
            vec![(0, 2, 5269563867305879894), (9, 1, 123456)]
        );
        assert!(entities.iter().any(|e| matches!(e, MessageEntity::Bold(_))));
    }

    #[test]
    fn serializes_tl_entities_with_custom_emoji_and_offset() {
        use grammers_tl_types as tl;
        let full = ".save promo 🔥 Halo";
        let fire_u16 = ".save promo ".encode_utf16().count() as i32;
        let entities = vec![
            tl::enums::MessageEntity::Bold(tl::types::MessageEntityBold {
                offset: fire_u16,
                length: 7, // 🔥 (2) + " Halo" (5)
            }),
            tl::enums::MessageEntity::CustomEmoji(tl::types::MessageEntityCustomEmoji {
                offset: fire_u16,
                length: 2,
                document_id: 5368324170671202286,
            }),
        ];
        let out = tl_message_to_telegram_html(full, &entities, ".save promo ".len());
        assert_eq!(
            out,
            "<b><tg-emoji emoji-id=\"5368324170671202286\">🔥</tg-emoji> Halo</b>"
        );
    }
}

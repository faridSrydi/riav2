use crate::manager::ClientManager;
use crate::plugins::{escape_html, CommandContext};
use chrono::Utc;
use chrono_tz::Asia::Jakarta;
use cilik_db::NoteEntry;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_session::types::PeerKind;
use grammers_tl_types as tl;
use serde_json::{json, Value};

/// Validate and normalize a note keyword (single word, no MongoDB-unsafe `.` or `$`).
pub fn sanitize_note_key(raw: &str) -> Result<String, &'static str> {
    let key = raw.trim().trim_start_matches('#').to_ascii_lowercase();
    if key.is_empty() {
        return Err("Nama note tidak boleh kosong.");
    }
    if key.len() > 40 {
        return Err("Nama note maksimal 40 karakter.");
    }
    if key.contains('.') || key.contains('$') || key.chars().any(char::is_whitespace) {
        return Err("Nama note harus 1 kata tanpa spasi, titik (.), atau simbol $.");
    }
    Ok(key)
}

/// Extract v1-compatible `[Label](buttonurl:Target)` definitions from raw note text.
/// Returns `(cleaned_body, raw_button_specs)`.
pub fn extract_note_buttons(raw: &str) -> (String, Vec<String>) {
    let mut cleaned = String::with_capacity(raw.len());
    let mut buttons = Vec::new();
    let mut rest = raw;

    while let Some(open_b) = rest.find('[') {
        let after_open = &rest[open_b + 1..];
        let Some(close_b) = after_open.find("](") else {
            cleaned.push_str(&rest[..open_b + 1]);
            rest = after_open;
            continue;
        };
        let label = &after_open[..close_b];
        let after_paren = &after_open[close_b + 2..];

        // Case-insensitive `buttonurl:` prefix check
        let prefix = after_paren.get(..10).unwrap_or("");
        if !prefix.eq_ignore_ascii_case("buttonurl:") {
            cleaned.push_str(&rest[..open_b + 1]);
            rest = after_open;
            continue;
        }
        let target_and_rest = &after_paren[10..];
        let Some(close_p) = target_and_rest.find(')') else {
            cleaned.push_str(&rest[..open_b + 1]);
            rest = after_open;
            continue;
        };

        // Strip optional `//` right after `buttonurl:` (supports both `buttonurl:https://...` and `buttonurl://https://...`)
        let raw_t = target_and_rest[..close_p].trim();
        let target = raw_t.strip_prefix("//").unwrap_or(raw_t).trim();
        let label_trimmed = label.trim();
        if label_trimmed.is_empty() || target.is_empty() || label_trimmed.contains('\n') {
            cleaned.push_str(&rest[..open_b + 1]);
            rest = after_open;
            continue;
        }

        cleaned.push_str(&rest[..open_b]);
        buttons.push(format!("[{label_trimmed}](buttonurl:{target})"));
        rest = &target_and_rest[close_p + 1..];
    }
    cleaned.push_str(rest);

    // Clean up extra whitespace left behind on lines where buttons used to be
    let body = cleaned
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();

    (body, buttons)
}

/// Build Telegram Bot API `inline_keyboard` JSON from v1-style `[Label](buttonurl:...)` specs.
/// Supports:
/// - External/Telegram URLs (`http://`, `https://`, `tg://`, `t.me/...`, `telegram.me/...`)
/// - `:same` suffix to keep the NEXT button on the same row (exact v1 `noteshelper.py` behavior)
/// - `close` target → `callback_data: close <uid> <mid> <cid>`
/// - `#katakunci` or `katakunci` → `callback_data: call_notes_sample <uid> <target> <mid> <cid>`
pub fn build_note_inline_keyboard(
    buttons: &[String],
    owner_uid: i64,
    orig_msg_id: i32,
    chat_id: i64,
) -> Option<Value> {
    build_inline_keyboard_with_cb(buttons, owner_uid, orig_msg_id, chat_id, "call_notes_sample")
}

/// Shared inline keyboard builder for Notes (`call_notes_sample`), Filters (`call_filter_sample`),
/// and PM Permit (`call_notes_sample` so PM Permit buttons can jump to any saved Note!).
pub fn build_inline_keyboard_with_cb(
    buttons: &[String],
    owner_uid: i64,
    orig_msg_id: i32,
    chat_id: i64,
    cb_prefix: &str,
) -> Option<Value> {
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut temp_row: Vec<Value> = Vec::new();

    for spec in buttons {
        let Some(after_open) = spec.strip_prefix('[') else {
            continue;
        };
        let Some((label, rhs)) = after_open.split_once("](") else {
            continue;
        };
        let Some(inner) = rhs.strip_suffix(')') else {
            continue;
        };
        let Some(raw_after_scheme) = inner
            .get(..10)
            .filter(|p| p.eq_ignore_ascii_case("buttonurl:"))
            .map(|_| inner[10..].trim())
        else {
            continue;
        };
        let raw_target = raw_after_scheme
            .strip_prefix("//")
            .unwrap_or(raw_after_scheme)
            .trim();

        let same_row = raw_target.to_ascii_lowercase().contains(":same");
        let target = raw_target
            .replace(":same", "")
            .replace(":SAME", "")
            .trim()
            .to_string();
        if label.trim().is_empty() || target.is_empty() {
            continue;
        }

        let target_lower = target.to_ascii_lowercase();
        let is_username = target.starts_with('@')
            && target.len() > 3
            && target[1..].chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let is_url = is_username
            || target_lower.starts_with("http://")
            || target_lower.starts_with("https://")
            || target_lower.starts_with("tg://")
            || target_lower.contains("t.me/")
            || target_lower.contains("telegram.me/")
            || (target_lower.contains('.') && !target_lower.contains(' '));

        let btn = if is_url {
            let final_url = if is_username {
                format!("https://t.me/{}", target.trim_start_matches('@'))
            } else if target_lower.starts_with("http://")
                || target_lower.starts_with("https://")
                || target_lower.starts_with("tg://")
            {
                target
            } else {
                format!("https://{target}")
            };
            json!({ "text": label.trim(), "url": final_url })
        } else if target_lower.contains("close") {
            let cb = if orig_msg_id != 0 && chat_id != 0 {
                format!("close {owner_uid} {orig_msg_id} {chat_id}")
            } else {
                format!("close {owner_uid}")
            };
            json!({ "text": label.trim(), "callback_data": cb })
        } else {
            let note_target = target.trim_start_matches('#').to_ascii_lowercase();
            let full_cb = if orig_msg_id != 0 && chat_id != 0 {
                format!("{cb_prefix} {owner_uid} {note_target} {orig_msg_id} {chat_id}")
            } else {
                format!("{cb_prefix} {owner_uid} {note_target}")
            };
            // Telegram Bot API hard limit for callback_data is 64 bytes
            let cb = if full_cb.len() <= 64 {
                full_cb
            } else {
                let compact = format!("{cb_prefix} {owner_uid} {note_target}");
                if compact.len() <= 64 {
                    compact
                } else {
                    compact.chars().take(64).collect()
                }
            };
            json!({ "text": label.trim(), "callback_data": cb })
        };

        temp_row.push(btn);
        if !same_row {
            rows.push(std::mem::take(&mut temp_row));
        }
    }

    if !temp_row.is_empty() {
        rows.push(temp_row);
    }

    if rows.is_empty() {
        None
    } else {
        Some(json!({ "inline_keyboard": rows }))
    }
}

/// Apply v1-parity dynamic placeholders to note text (`{me}`, `{name}`, `{first}`, `{username}`, `{mention}`, `{id}`, `{date}`, `{time}`).
pub fn apply_note_placeholders(
    template: &str,
    me_name: &str,
    peer_name: &str,
    peer_username: &str,
    peer_id: i64,
) -> String {
    let now_wib = Utc::now().with_timezone(&Jakarta);
    let date_str = now_wib.format("%d-%m-%Y").to_string();
    let time_str = now_wib.format("%H:%M WIB").to_string();

    let safe_me = escape_html(me_name);
    let safe_peer = escape_html(peer_name);
    let uname_display = if peer_username.is_empty() || peer_username == "-" {
        "-".to_string()
    } else if peer_username.starts_with('@') {
        escape_html(peer_username)
    } else {
        format!("@{}", escape_html(peer_username))
    };
    let mention = if peer_id > 0 {
        format!("<a href=\"tg://user?id={peer_id}\">{safe_peer}</a>")
    } else {
        safe_peer.clone()
    };

    template
        .replace("{me}", &safe_me)
        .replace("{name}", &safe_peer)
        .replace("{first}", &safe_peer)
        .replace("{username}", &uname_display)
        .replace("{mention}", &mention)
        .replace("{id}", &peer_id.to_string())
        .replace("{date}", &date_str)
        .replace("{time}", &time_str)
}

pub async fn cmd_save_note(ctx: &CommandContext<'_>) {
    let Some(raw_name) = ctx.cmd.args.first() else {
        ctx.reply_html(
            "Usage: <code>.save &lt;nama&gt; &lt;isi&gt;</code> (atau balas ke pesan).\n\
             💡 Mendukung tombol URL &amp; callback:\n\
             <code>[Google](buttonurl:https://google.com:same) [Menu 2](buttonurl:#menu2)</code>\n\
             Untuk note foto/video/media, atur langsung lewat Bot PM → <code>/setting</code> → <b>Notes</b>.",
        )
        .await;
        return;
    };
    let key = match sanitize_note_key(raw_name) {
        Ok(k) => k,
        Err(msg) => {
            ctx.reply_html(format!("⚠️ {msg}")).await;
            return;
        }
    };

    let raw_content = if ctx.cmd.args.len() > 1 {
        // Preserve newlines after the note name!
        let text = ctx.msg.text();
        if let Some(idx) = text.find(raw_name.as_str()) {
            text[idx + raw_name.len()..].trim().to_string()
        } else {
            ctx.cmd.args[1..].join(" ")
        }
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("⚠️ Berikan isi note atau balas ke pesan teks.")
            .await;
        return;
    };

    if raw_content.trim().is_empty() {
        ctx.reply_html("⚠️ Isi note tidak boleh kosong. Untuk note media/foto, gunakan Bot PM → <code>/setting</code> → <b>Notes</b>.")
            .await;
        return;
    }

    let (body, buttons) = extract_note_buttons(&raw_content);
    let entry = NoteEntry {
        content: if body.is_empty() && !buttons.is_empty() {
            format!("📝 Note: {key}")
        } else {
            body
        },
        buttons,
        media_type: None,
        file_id: None,
    };

    match ctx.mgr.db().save_rich_note(ctx.user_id, &key, &entry).await {
        Ok(_) => {
            let kind = entry.type_label();
            let safe_key = escape_html(&key);
            let btn_info = if entry.has_buttons() {
                format!(" ({} tombol)", entry.buttons.len())
            } else {
                String::new()
            };
            ctx.reply_html(format!(
                "📝 Note <code>{safe_key}</code> berhasil disimpan!\n• <b>Tipe:</b> <code>{kind}</code>{btn_info}\n• Panggil dengan: <code>.get {safe_key}</code>"
            ))
            .await;
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Gagal simpan note: <code>{}</code>",
                escape_html(&e.to_string())
            ))
            .await;
        }
    }
}

pub async fn cmd_get_note(ctx: &CommandContext<'_>, silent: bool) {
    let Some(raw_name) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.get &lt;nama&gt;</code> atau <code>.sget &lt;nama&gt;</code>")
            .await;
        return;
    };
    let key = raw_name.trim().trim_start_matches('#').to_ascii_lowercase();
    let note = match ctx.mgr.db().get_rich_note(ctx.user_id, &key).await {
        Ok(Some(n)) => n,
        _ => {
            ctx.reply_html(format!(
                "⚠️ Note <code>{}</code> tidak ditemukan.",
                escape_html(&key)
            ))
            .await;
            return;
        }
    };

    // Determine target peer context (replied user if present, otherwise current chat/sender)
    let (peer_id, peer_name, peer_uname) = if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        match rep.sender() {
            Some(Peer::User(u)) => (
                u.id().bare_id_unchecked(),
                u.full_name(),
                u.username().unwrap_or("-").to_string(),
            ),
            _ => (
                rep.sender_id().map(|p| p.bare_id_unchecked()).unwrap_or(ctx.user_id),
                "User".to_string(),
                "-".to_string(),
            ),
        }
    } else if let Some(Peer::User(u)) = ctx.msg.peer() {
        (
            u.id().bare_id_unchecked(),
            u.full_name(),
            u.username().unwrap_or("-").to_string(),
        )
    } else {
        (ctx.user_id, "User".to_string(), "-".to_string())
    };

    // If the note contains inline buttons OR Bot API media (`file_id`), deliver via Inline Bot (`notes_buttonsample`)!
    if note.has_buttons() || note.has_media() {
        let safe_peer_name = peer_name.replace('|', " ");
        let safe_peer_uname = peer_uname.replace('|', "");
        let inline_q = format!(
            "notes_buttonsample {}|{}|{}|{}|{}|{}",
            key,
            ctx.msg.id(),
            ctx.chat_id_signed(),
            peer_id,
            safe_peer_uname,
            safe_peer_name
        );
        let sent = if silent {
            ctx.send_inline_bot_query(&inline_q).await
        } else {
            ctx.send_inline_bot_query_reply(&inline_q).await
        };
        if sent {
            if silent {
                let _ = ctx.msg.delete().await;
            }
            return;
        }
        // Fallback if inline mode is restricted in this chat: send plain text + button summary
        let me_name = ctx
            .client
            .get_me()
            .await
            .map(|m| m.full_name())
            .unwrap_or_else(|_| "User".to_string());
        let mut rendered =
            apply_note_placeholders(&note.content, &me_name, &peer_name, &peer_uname, peer_id);
        if note.has_buttons() {
            rendered.push_str("\n\n<i>(Inline bot diblokir di chat ini — tombol tidak dapat ditampilkan)</i>");
        }
        if ctx.msg.reply(InputMessage::new().html(&rendered)).await.is_err() {
            let _ = ctx.msg.reply(InputMessage::new().text(&rendered)).await;
        }
        if silent {
            let _ = ctx.msg.delete().await;
        }
        return;
    }

    // Plain-text note (no buttons, no Bot API media)
    let me_name = ctx
        .client
        .get_me()
        .await
        .map(|m| m.full_name())
        .unwrap_or_else(|_| "User".to_string());
    let rendered =
        apply_note_placeholders(&note.content, &me_name, &peer_name, &peer_uname, peer_id);

    if silent {
        if let Some(chat) = ctx.current_peer_ref().await {
            if ctx
                .client
                .send_message(chat, InputMessage::new().html(&rendered))
                .await
                .is_err()
            {
                let _ = ctx
                    .client
                    .send_message(chat, InputMessage::new().text(&rendered))
                    .await;
            }
            let _ = ctx.msg.delete().await;
            return;
        }
    }

    if ctx.msg.reply(InputMessage::new().html(&rendered)).await.is_err() {
        let _ = ctx.msg.reply(InputMessage::new().text(&rendered)).await;
    }
}

pub async fn cmd_list_notes(ctx: &CommandContext<'_>) {
    let notes = ctx
        .mgr
        .db()
        .list_rich_notes(ctx.user_id)
        .await
        .unwrap_or_default();
    if notes.is_empty() {
        ctx.reply_html(
            "ℹ️ Belum ada note tersimpan.\n\
             💡 Tambah via <code>.save &lt;nama&gt; &lt;isi&gt;</code> atau atur lewat Bot PM → <code>/setting</code> → <b>Notes</b>.",
        )
        .await;
        return;
    }
    let body = notes
        .iter()
        .map(|(k, n)| format!("• <code>{}</code> (<i>{}</i>)", escape_html(k), n.type_label()))
        .collect::<Vec<_>>()
        .join("\n");
    ctx.reply_html(format!(
        "<b>📝 Daftar Notes ({}):</b>\n{body}\n\n💡 Kelola note tombol &amp; media di Bot PM → <code>/setting</code>",
        notes.len()
    ))
    .await;
}

pub async fn cmd_delete_note(ctx: &CommandContext<'_>) {
    let Some(name) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.clear &lt;nama&gt;</code> atau <code>.delnote &lt;nama&gt;</code>")
            .await;
        return;
    };
    let key = name.trim().trim_start_matches('#').to_ascii_lowercase();
    let _ = ctx.mgr.db().delete_note(ctx.user_id, &key).await;
    ctx.reply_html(format!("🗑️ Note <code>{}</code> dihapus.", escape_html(&key)))
        .await;
}

pub async fn cmd_delete_all_notes(ctx: &CommandContext<'_>) {
    let _ = ctx.mgr.db().delete_all_notes(ctx.user_id).await;
    ctx.reply_html("🗑️ Semua note berhasil dihapus.").await;
}

// ==================== FILTERS ====================

pub async fn cmd_save_filter(ctx: &CommandContext<'_>) {
    let Some(raw_trigger) = ctx.cmd.args.first() else {
        ctx.reply_html(
            "Usage: <code>.filter &lt;kata&gt; &lt;balasan&gt;</code> atau balas ke pesan.\n\
             Mendukung tombol <code>[Label](buttonurl:https://...)</code>. Untuk media/foto, atur di Bot PM → <code>/setting</code> → <b>Filter</b>.",
        )
        .await;
        return;
    };
    let key = match sanitize_note_key(raw_trigger) {
        Ok(k) => k,
        Err(msg) => {
            ctx.reply_html(format!("⚠️ {msg}")).await;
            return;
        }
    };
    let raw_reply = if ctx.cmd.args.len() > 1 {
        let text = ctx.msg.text();
        if let Some(idx) = text.find(raw_trigger.as_str()) {
            text[idx + raw_trigger.len()..].trim().to_string()
        } else {
            ctx.cmd.args[1..].join(" ")
        }
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("⚠️ Berikan teks balasan filter atau balas ke pesan.")
            .await;
        return;
    };
    if raw_reply.trim().is_empty() {
        ctx.reply_html("⚠️ Isi balasan filter tidak boleh kosong.").await;
        return;
    }

    let (body, buttons) = extract_note_buttons(&raw_reply);
    let entry = NoteEntry {
        content: if body.is_empty() && !buttons.is_empty() {
            format!("🎯 {key}")
        } else {
            body
        },
        buttons,
        media_type: None,
        file_id: None,
    };

    match ctx.mgr.db().save_rich_filter(ctx.user_id, &key, &entry).await {
        Ok(_) => {
            ctx.mgr
                .hot_cache()
                .set_rich_filter(ctx.user_id, key.clone(), entry.clone());
            let btn_info = if entry.has_buttons() {
                format!(" ({} tombol)", entry.buttons.len())
            } else {
                String::new()
            };
            ctx.reply_html(format!(
                "✅ Filter <code>{}</code> disimpan! (<i>{}</i>{btn_info})",
                escape_html(&key),
                entry.type_label()
            ))
            .await
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Gagal: <code>{}</code>",
                escape_html(&e.to_string())
            ))
            .await
        }
    }
}

pub async fn cmd_list_filters(ctx: &CommandContext<'_>) {
    let list = ctx
        .mgr
        .db()
        .list_rich_filters(ctx.user_id)
        .await
        .unwrap_or_default();
    if list.is_empty() {
        ctx.reply_html(
            "ℹ️ Belum ada filter aktif.\nTambah via <code>.filter &lt;kata&gt; &lt;balasan&gt;</code> atau di Bot PM → <code>/setting</code> → <b>Filter</b>.",
        )
        .await;
        return;
    }
    let body = list
        .iter()
        .map(|(k, n)| format!("• <code>{}</code> (<i>{}</i>)", escape_html(k), n.type_label()))
        .collect::<Vec<_>>()
        .join("\n");
    ctx.reply_html(format!(
        "<b>🎯 Daftar Filter ({}):</b>\n{body}\n\nKelola filter media &amp; tombol di Bot PM → <code>/setting</code>",
        list.len()
    ))
    .await;
}

pub async fn cmd_delete_filter(ctx: &CommandContext<'_>) {
    let Some(trigger) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.stop &lt;kata&gt;</code>").await;
        return;
    };
    let key = trigger.to_ascii_lowercase();
    ctx.mgr.hot_cache().remove_filter(ctx.user_id, &key);
    let _ = ctx.mgr.db().delete_filter(ctx.user_id, &key).await;
    ctx.reply_html(format!("🗑️ Filter <code>{}</code> dihapus.", escape_html(&key)))
        .await;
}

/// Passive incoming PM-only filter matcher (O(1) RAM lookup — zero MongoDB hits; supports rich media & buttons!).
/// Strictly ignores ALL groups/channels and ALL bots (fail-closed if sender cannot be verified as a human user).
pub async fn handle_incoming_filters(
    mgr: &ClientManager,
    client: &grammers_client::Client,
    owner_uid: i64,
    msg: &Message,
) {
    // Strictly PM (private chat) ONLY — never trigger in groups, supergroups, or channels!
    if msg.peer_id().kind() != PeerKind::User {
        return;
    }
    // Never trigger on inline bot messages (sent via @bot)
    if msg.via_bot_id().is_some() {
        return;
    }

    let text = msg.text().trim();
    if text.is_empty() {
        return;
    }
    let lower = text.to_ascii_lowercase();
    let Some((trigger, entry)) = mgr.hot_cache().match_rich_filter(owner_uid, &lower) else {
        return;
    };

    // Never trigger filters on messages sent by ANY bot, Telegram service (777000), or self
    let raw_sender_uid = msg
        .sender_id()
        .map(|p| p.bare_id_unchecked())
        .unwrap_or_else(|| msg.peer_id().bare_id_unchecked());
    let own_bot_uid = mgr
        .config()
        .bot_token
        .split(':')
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    if raw_sender_uid <= 0
        || raw_sender_uid == owner_uid
        || raw_sender_uid == 777000
        || (own_bot_uid > 0 && raw_sender_uid == own_bot_uid)
        || mgr.is_known_bot(raw_sender_uid)
    {
        return;
    }

    let known_user = match msg.sender() {
        Some(Peer::User(u)) => Some(u),
        _ => match msg.peer() {
            Some(Peer::User(u)) => Some(u),
            _ => None,
        },
    };

    let (sender_id, sender_name, sender_uname) = if let Some(u) = known_user {
        if u.is_bot() || u.support() {
            mgr.mark_known_bot(u.id().bare_id_unchecked());
            return;
        }
        (
            u.id().bare_id_unchecked(),
            u.full_name().replace('|', " "),
            u.username().unwrap_or("-").replace('|', ""),
        )
    } else {
        // Handle `UpdateShortMessage` in PM where Telegram omits the User object.
        // Fail-closed: if we cannot verify via `users.getUsers` that sender is a human user (not a bot), DO NOT trigger!
        let Ok(Some(peer_ref)) = msg.peer_ref().await else {
            return;
        };
        let Ok(users) = client
            .invoke(&tl::functions::users::GetUsers {
                id: vec![peer_ref.into()],
            })
            .await
        else {
            return;
        };
        let Some(tl::enums::User::User(u)) = users.into_iter().next() else {
            return;
        };
        if u.bot || u.support {
            mgr.mark_known_bot(raw_sender_uid);
            return;
        }
        let full = match (u.first_name.as_deref(), u.last_name.as_deref()) {
            (Some(f), Some(l)) if !l.is_empty() => format!("{f} {l}"),
            (Some(f), _) if !f.is_empty() => f.to_string(),
            _ => "User".to_string(),
        };
        (
            u.id,
            full.replace('|', " "),
            u.username.unwrap_or_else(|| "-".to_string()).replace('|', ""),
        )
    };

    if entry.has_buttons() || entry.has_media() {
        if let Ok(Some(peer_ref)) = msg.peer_ref().await {
            let chat_id = crate::plugins::peer_id_to_bot_api_id(peer_ref.id);
            let inline_q = format!(
                "filter_buttonsample {trigger}|{}|{chat_id}|{sender_id}|{sender_uname}|{sender_name}",
                msg.id()
            );
            if crate::plugins::send_inline_to_peer_with_reply(
                mgr,
                client,
                owner_uid,
                peer_ref,
                &inline_q,
                Some(msg.id()),
            )
            .await
            {
                return;
            }
        }
    }

    let me_name = client
        .get_me()
        .await
        .map(|m| m.full_name())
        .unwrap_or_else(|_| "User".to_string());
    let rendered = apply_note_placeholders(
        &entry.content,
        &me_name,
        &sender_name,
        &sender_uname,
        sender_id,
    );
    if msg.reply(InputMessage::new().html(&rendered)).await.is_err() {
        let _ = msg.reply(InputMessage::new().text(&rendered)).await;
    }
}

// ==================== SUDO USERS ====================

pub async fn cmd_sudo(ctx: &CommandContext<'_>, add: bool) {
    if !ctx.msg.outgoing() {
        ctx.reply_html("⛔ Hanya pemilik akun yang bisa mengubah daftar SUDO.")
            .await;
        return;
    }
    let target_uid = if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.sender_id().map(|p| p.bare_id_unchecked())
    } else {
        ctx.cmd.args.first().and_then(|s| s.parse::<i64>().ok())
    };
    let Some(uid) = target_uid else {
        ctx.reply_html("<b>Balas ke pesan user atau berikan user_id angka!</b>")
            .await;
        return;
    };

    if add {
        ctx.mgr.hot_cache().add_sudo(ctx.user_id, uid);
        let _ = ctx.mgr.db().add_sudo_user(ctx.user_id, uid).await;
        ctx.reply_html(format!("✅ User <code>{uid}</code> ditambahkan ke SUDO."))
            .await;
    } else {
        ctx.mgr.hot_cache().remove_sudo(ctx.user_id, uid);
        let _ = ctx.mgr.db().remove_sudo_user(ctx.user_id, uid).await;
        ctx.reply_html(format!("🗑️ User <code>{uid}</code> dihapus dari SUDO."))
            .await;
    }
}

pub async fn cmd_list_sudo(ctx: &CommandContext<'_>) {
    let list = ctx
        .mgr
        .db()
        .get_sudo_users(ctx.user_id)
        .await
        .unwrap_or_default();
    if list.is_empty() {
        ctx.reply_html("ℹ️ Daftar SUDO kosong.").await;
        return;
    }
    let body = list
        .iter()
        .map(|id| format!("• <code>{id}</code>"))
        .collect::<Vec<_>>()
        .join("\n");
    ctx.reply_html(format!("<b>👑 Daftar SUDO ({}):</b>\n{body}", list.len()))
        .await;
}

/// Interactive Markdown / HTML + Button formatting guide via inline bot (with HTML fallback).
pub async fn cmd_mdhelp(ctx: &CommandContext<'_>) {
    let query = format!("markdown_help {} {} {}", ctx.user_id, ctx.msg.id(), ctx.chat_id_signed());
    if ctx.send_inline_bot_query_reply(&query).await {
        return;
    }
    ctx.reply_html(
        "<b>📝 Panduan Format &amp; Tombol Notes</b>\n\n\
         • <b>Tebal:</b> <code>&lt;b&gt;teks&lt;/b&gt;</code>\n\
         • <i>Miring:</i> <code>&lt;i&gt;teks&lt;/i&gt;</code>\n\
         • <code>Monospace:</code> <code>&lt;code&gt;teks&lt;/code&gt;</code>\n\
         • <u>Garis bawah:</u> <code>&lt;u&gt;teks&lt;/u&gt;</code>\n\
         • <s>Coret:</s> <code>&lt;s&gt;teks&lt;/s&gt;</code>\n\
         • <b>Tombol URL:</b> <code>[Teks](buttonurl:https://t.me/riaa_userbot)</code>\n\
         • <b>Sejajar (:same):</b> <code>[Kiri](buttonurl:https://a.com:same) [Kanan](buttonurl:https://b.com)</code>\n\
         • <b>Tombol Callback Note:</b> <code>[Menu 2](buttonurl:#nama_note)</code>\n\
         • <b>Tombol Close:</b> <code>[Tutup](buttonurl:close)</code>\n\
         • <b>Variabel:</b> <code>{me}</code>, <code>{name}</code>, <code>{username}</code>, <code>{mention}</code>, <code>{id}</code>, <code>{date}</code>, <code>{time}</code>",
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_url_same_callback_and_close_buttons() {
        let raw = "Halo <b>{name}</b>!\nPilih menu:\n[Channel](buttonurl:https://t.me/SmallUbot:same) [Next](buttonurl:#menu2)\n[Tutup](buttonurl:close)";
        let (body, btns) = extract_note_buttons(raw);
        assert_eq!(body, "Halo <b>{name}</b>!\nPilih menu:");
        assert_eq!(btns.len(), 3);
        assert_eq!(btns[0], "[Channel](buttonurl:https://t.me/SmallUbot:same)");
        assert_eq!(btns[1], "[Next](buttonurl:#menu2)");
        assert_eq!(btns[2], "[Tutup](buttonurl:close)");

        let kb = build_note_inline_keyboard(&btns, 12345, 77, -100999).expect("keyboard");
        let rows = kb["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        // Row 0 has Channel + Next because Channel had `:same`
        assert_eq!(rows[0].as_array().unwrap().len(), 2);
        assert_eq!(rows[0][0]["url"], "https://t.me/SmallUbot");
        assert_eq!(rows[0][1]["callback_data"], "call_notes_sample 12345 menu2 77 -100999");
        // Row 1 has Close
        assert_eq!(rows[1].as_array().unwrap().len(), 1);
        assert_eq!(rows[1][0]["callback_data"], "close 12345 77 -100999");
    }

    #[test]
    fn preserves_regular_markdown_links_without_buttonurl() {
        let raw = "Lihat [panduan](https://example.com) ini.\n[Buka](buttonurl:t.me/SmallUbot)";
        let (body, btns) = extract_note_buttons(raw);
        assert_eq!(body, "Lihat [panduan](https://example.com) ini.");
        assert_eq!(btns.len(), 1);
        let kb = build_note_inline_keyboard(&btns, 1, 0, 0).unwrap();
        assert_eq!(kb["inline_keyboard"][0][0]["url"], "https://t.me/SmallUbot");
    }

    #[test]
    fn supports_double_slash_username_domain_and_filter_cb_prefix() {
        let raw = "Info\n\
            [Admin](buttonurl://@smallubot:same) [Web](buttonurl:wa.me/628123456)\n\
            [Promo](buttonurl://https://example.com:SAME) [Detail](buttonurl:#promo2)";
        let (body, btns) = extract_note_buttons(raw);
        assert_eq!(body, "Info");
        assert_eq!(btns.len(), 4);

        let kb = build_inline_keyboard_with_cb(&btns, 42, 0, 0, "call_filter_sample").unwrap();
        let rows = kb["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0]["url"], "https://t.me/smallubot");
        assert_eq!(rows[0][1]["url"], "https://wa.me/628123456");
        assert_eq!(rows[1][0]["url"], "https://example.com");
        assert_eq!(rows[1][1]["callback_data"], "call_filter_sample 42 promo2");
    }

    #[test]
    fn applies_note_placeholders_with_escaped_html() {
        let out = apply_note_placeholders(
            "Hi {mention} ({username}) id={id} from {me}",
            "Boss <1>",
            "Alice & Bob",
            "alice",
            999,
        );
        assert_eq!(
            out,
            "Hi <a href=\"tg://user?id=999\">Alice &amp; Bob</a> (@alice) id=999 from Boss &lt;1&gt;"
        );
    }
}

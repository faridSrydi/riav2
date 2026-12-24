use crate::plugins::{edit_or_chunk_plain, escape_html, CommandContext};
use base64::Engine;
use grammers_client::media::Attribute;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_tl_types as tl;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const MAX_FFMPEG_INPUT_BYTES: u64 = 100 * 1024 * 1024; // 100 MiB
const MAX_IMAGE_API_BYTES: u64 = 15 * 1024 * 1024; // 15 MiB (OCR / QR / RMBG)
const MAX_WHISPER_BYTES: u64 = 25 * 1024 * 1024; // 25 MiB (OpenAI Whisper limit)
const MAX_TOLINK_BYTES: u64 = 50 * 1024 * 1024; // 50 MiB

fn inspect_media_byte_size(msg: &Message) -> Option<u64> {
    if let tl::enums::Message::Message(m) = &msg.raw {
        if let Some(tl::enums::MessageMedia::Document(d)) = &m.media {
            if let Some(tl::enums::Document::Document(doc)) = &d.document {
                return Some(doc.size.max(0) as u64);
            }
        }
    }
    None
}

async fn download_replied_media(
    ctx: &CommandContext<'_>,
    msg: &Message,
    suffix: &str,
    max_bytes: u64,
) -> anyhow::Result<tempfile::NamedTempFile> {
    if let Some(sz) = inspect_media_byte_size(msg) {
        if sz > max_bytes {
            anyhow::bail!(
                "Ukuran file terlalu besar ({:.1} MB, maks {} MB)",
                sz as f64 / (1024.0 * 1024.0),
                max_bytes / (1024 * 1024)
            );
        }
    }
    let tmp = tempfile::Builder::new().suffix(suffix).tempfile()?;
    let downloaded = tokio::time::timeout(
        Duration::from_secs(180),
        ctx.download_msg_media_fast(msg, tmp.path()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Unduh media timeout (>180 detik)"))??;
    if !downloaded {
        anyhow::bail!("Pesan tidak mengandung media yang dapat diunduh");
    }
    let actual_len = tokio::fs::metadata(tmp.path()).await?.len();
    if actual_len > max_bytes {
        anyhow::bail!(
            "Ukuran file melebihi batas ({} MB)",
            max_bytes / (1024 * 1024)
        );
    }
    Ok(tmp)
}

async fn run_ffmpeg(ctx: &CommandContext<'_>, args: &[&str]) -> anyhow::Result<()> {
    let _permit = ctx.mgr.guard().acquire_ffmpeg().await?;
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.arg("-y").args(args).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("ffmpeg timeout (>60 detik) — proses dibatalkan"))??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("ffmpeg error: {}", err.lines().last().unwrap_or("failed"));
    }
    Ok(())
}

/// Write drawtext content to a temporary UTF-8 file so ffmpeg `textfile=` is 100% immune
/// to quotes (`'`), colons (`:`), percent signs (`%`), backslashes, and newlines.
async fn write_drawtext_file(content: &str) -> anyhow::Result<tempfile::NamedTempFile> {
    let tmp = tempfile::Builder::new().suffix(".txt").tempfile()?;
    let mut f = tokio::fs::File::create(tmp.path()).await?;
    f.write_all(content.as_bytes()).await?;
    f.flush().await?;
    Ok(tmp)
}

/// Pick the best available local TTF font (project resources first, then system DejaVu) for headless Linux VPS.
fn resolve_drawtext_font_opt(ctx: &CommandContext<'_>, preferred: &str) -> String {
    let candidates = [
        ctx.mgr.config().resources_dir.join(preferred),
        ctx.mgr.config().resources_dir.join("assfont.ttf"),
        ctx.mgr.config().resources_dir.join("atwriter.ttf"),
        std::path::PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
        std::path::PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
    ];
    for p in candidates {
        if p.exists() {
            return format!("fontfile='{}':", escape_ffmpeg_path(&p));
        }
    }
    String::new()
}

// ==================== CONVERTER (.togif / .tomp3 / .toogg / .tosticker / .toimg) ====================

pub async fn cmd_togif(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke video untuk dijadikan GIF!</b>").await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🎞️ <code>Mengonversi ke GIF...</code>")).await else {
        return;
    };

    let src = match download_replied_media(ctx, &rep, ".mp4", MAX_FFMPEG_INPUT_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".mp4").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    let res = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-an",
        "-vf",
        "scale=480:-2,fps=15",
        "-t",
        "10",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        dst.path().to_str().unwrap_or(""),
    ])
    .await;

    if let Err(e) = res {
        let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }

    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new()
                        .mime_type("video/mp4")
                        .document(uploaded)
                        .attribute(Attribute::Video {
                            round_message: false,
                            supports_streaming: true,
                            duration: Duration::from_secs(0),
                            w: 480,
                            h: 480,
                        }),
                )
                .await
            {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim GIF: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload GIF: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

pub async fn cmd_tomp3(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke video atau voice note!</b>").await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🎵 <code>Mengonversi ke MP3...</code>")).await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".bin", MAX_FFMPEG_INPUT_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".mp3").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-vn",
        "-c:a",
        "libmp3lame",
        "-b:a",
        "192k",
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new().document(uploaded).attribute(Attribute::Audio {
                        duration: Duration::from_secs(0),
                        title: Some("Converted Audio".into()),
                        performer: Some("Riaa Userbot".into()),
                    }),
                )
                .await
            {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim MP3: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload MP3: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

pub async fn cmd_toogg(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke video atau audio!</b>").await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🎙️ <code>Mengonversi ke Voice Note...</code>")).await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".bin", MAX_FFMPEG_INPUT_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".ogg").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-vn",
        "-c:a",
        "libopus",
        "-b:a",
        "64k",
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new()
                        .mime_type("audio/ogg")
                        .document(uploaded)
                        .attribute(Attribute::Voice {
                            duration: Duration::from_secs(0),
                            waveform: None,
                        }),
                )
                .await
            {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim VN: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload VN: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

pub async fn cmd_tosticker(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke foto untuk dijadikan stiker!</b>").await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".png", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string()))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".webp").tempfile() else {
        return;
    };
    let vf = "scale='if(gt(iw,ih),512,-1)':'if(gt(iw,ih),-1,512)'";
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-vf",
        vf,
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string()))).await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            let _ = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new().mime_type("image/webp").document(uploaded),
                )
                .await;
        }
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal upload stiker: <code>{}</code>", escape_html(&e.to_string()))).await;
        }
    }
}

pub async fn cmd_toimg(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke stiker untuk dijadikan gambar!</b>").await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🖼️ <code>Mengonversi stiker ke gambar...</code>")).await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".webp", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".png").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-frames:v",
        "1",
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx
                .client
                .send_message(chat, InputMessage::new().photo(uploaded))
                .await
            {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim gambar: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload gambar: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

// ==================== STICKER SUITE (.kang / .tiny / .mmf / .stt / .packinfo) ====================

pub async fn cmd_kang(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke foto atau stiker untuk di-kang ke pack!</b>")
            .await;
        return;
    };
    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("✨ <code>Menambahkan stiker ke pack...</code>"))
        .await
    else {
        return;
    };

    let src = match download_replied_media(ctx, &rep, ".bin", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".png").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    let vf = "scale='if(gt(iw,ih),512,-1)':'if(gt(iw,ih),-1,512)'";
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-vf",
        vf,
        "-frames:v",
        "1",
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }

    let emoji = ctx
        .cmd
        .args
        .first()
        .filter(|a| a.parse::<u32>().is_err())
        .cloned()
        .unwrap_or_else(|| "✨".to_string());
    let pack_num: u32 = ctx
        .cmd
        .args
        .iter()
        .find_map(|a| a.parse::<u32>().ok())
        .unwrap_or(1);

    let pack_short = format!("cilik_u{}_v{pack_num}_by_stickers", ctx.user_id);
    let pack_title = format!("Cilik Pack Vol.{pack_num}");

    let Ok(Some(stickers_bot)) = ctx.client.resolve_username("Stickers").await else {
        let _ = status.edit(InputMessage::new().html("❌ Tidak dapat menghubungi @Stickers.")).await;
        return;
    };
    let Ok(Some(bot_ref)) = stickers_bot.to_ref().await else {
        let _ = status.edit(InputMessage::new().html("❌ Tidak dapat membuka dialog @Stickers.")).await;
        return;
    };

    let set_exists = ctx
        .client
        .invoke(&tl::functions::messages::GetStickerSet {
            stickerset: tl::enums::InputStickerSet::ShortName(
                tl::types::InputStickerSetShortName {
                    short_name: pack_short.clone(),
                },
            ),
            hash: 0,
        })
        .await
        .is_ok();

    let Ok(uploaded) = ctx.upload_file_fast(dst.path()).await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal upload stiker.")).await;
        return;
    };

    // Always reset any dangling @Stickers state before starting a fresh flow
    let _ = ctx.client.send_message(bot_ref, InputMessage::new().text("/cancel")).await;
    tokio::time::sleep(Duration::from_millis(600)).await;

    let last_sent = if set_exists {
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text("/addsticker")).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text(&pack_short)).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().file(uploaded)).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text(&emoji)).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        ctx.client.send_message(bot_ref, InputMessage::new().text("/done")).await.ok()
    } else {
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text("/newpack")).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text(&pack_title)).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().file(uploaded)).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text(&emoji)).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text("/publish")).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = ctx.client.send_message(bot_ref, InputMessage::new().text("/skip")).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        ctx.client.send_message(bot_ref, InputMessage::new().text(&pack_short)).await.ok()
    };

    // Wait briefly and inspect @Stickers final response to detect errors (e.g. full pack / bad emoji)
    let min_id = last_sent.map(|m| m.id()).unwrap_or(0);
    let mut bot_reply = String::new();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(750)).await;
        let mut msgs = ctx.client.iter_messages(bot_ref).limit(3);
        while let Ok(Some(m)) = msgs.next().await {
            if !m.outgoing() && m.id() > min_id {
                bot_reply = m.text().to_string();
                break;
            }
        }
        if !bot_reply.is_empty() {
            break;
        }
    }

    let low = bot_reply.to_ascii_lowercase();
    if !bot_reply.is_empty()
        && (low.contains("invalid") || low.contains("sorry") || low.contains("error") || low.contains("limit") || low.contains("taken"))
    {
        let _ = status
            .edit(InputMessage::new().html(format!(
                "⚠️ <b>@Stickers menolak permintaan:</b>\n<code>{}</code>",
                escape_html(&bot_reply)
            )))
            .await;
        return;
    }

    let _ = status
        .edit(InputMessage::new().html(format!(
            "✅ <b>Stiker berhasil ditambahkan!</b>\n🔗 <a href=\"https://t.me/addstickers/{pack_short}\">Lihat Pack</a>"
        )))
        .await;
}

pub async fn cmd_tiny(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke stiker untuk mengecilkannya!</b>").await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".webp", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string()))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".webp").tempfile() else {
        return;
    };
    let vf = "scale=160:-1,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=0x00000000";
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-vf",
        vf,
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string()))).await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            let _ = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new().mime_type("image/webp").document(uploaded),
                )
                .await;
        }
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal upload stiker: <code>{}</code>", escape_html(&e.to_string()))).await;
        }
    }
}

pub async fn cmd_mmf(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("Usage: balas ke foto/stiker dengan <code>.mmf teks atas;teks bawah</code>")
            .await;
        return;
    };
    if ctx.cmd.args_raw.is_empty() {
        ctx.reply_html("Usage: <code>.mmf teks atas;teks bawah</code>").await;
        return;
    }
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".png", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            ctx.reply_html(format!("❌ <code>{}</code>", escape_html(&e.to_string()))).await;
            return;
        }
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".webp").tempfile() else {
        return;
    };

    let parts: Vec<&str> = ctx.cmd.args_raw.split(';').collect();
    let top_raw = parts.first().copied().unwrap_or("").trim();
    let bottom_raw = parts.get(1).copied().unwrap_or("").trim();
    let font_opt = resolve_drawtext_font_opt(ctx, "assfont.ttf");

    let mut filters = vec!["scale=512:-1".to_string()];
    let mut _keep_files: Vec<tempfile::NamedTempFile> = Vec::new();
    if !top_raw.is_empty() {
        if let Ok(tf) = write_drawtext_file(&wrap_lines(top_raw, 24).join("\n")).await {
            filters.push(format!(
                "drawtext={font_opt}textfile='{}':fontcolor=white:borderw=3:bordercolor=black:fontsize=38:x=(w-text_w)/2:y=20",
                escape_ffmpeg_path(tf.path())
            ));
            _keep_files.push(tf);
        }
    }
    if !bottom_raw.is_empty() {
        if let Ok(tf) = write_drawtext_file(&wrap_lines(bottom_raw, 24).join("\n")).await {
            filters.push(format!(
                "drawtext={font_opt}textfile='{}':fontcolor=white:borderw=3:bordercolor=black:fontsize=38:x=(w-text_w)/2:y=h-text_h-20",
                escape_ffmpeg_path(tf.path())
            ));
            _keep_files.push(tf);
        }
    }
    let vf = filters.join(",");
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-vf",
        &vf,
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        ctx.reply_html(format!("❌ Gagal memify: <code>{}</code>", escape_html(&e.to_string()))).await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            let _ = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new().mime_type("image/webp").document(uploaded),
                )
                .await;
        }
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal upload stiker: <code>{}</code>", escape_html(&e.to_string()))).await;
        }
    }
}

pub async fn cmd_stt(ctx: &CommandContext<'_>) {
    let text = if !ctx.cmd.args_raw.is_empty() {
        ctx.cmd.args_raw.clone()
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("Usage: <code>.stt Halo Cilik</code>").await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".webp").tempfile() else {
        return;
    };
    let Ok(tf) = write_drawtext_file(&wrap_lines(&text, 18).join("\n")).await else {
        return;
    };
    let font_opt = resolve_drawtext_font_opt(ctx, "assfont.ttf");
    let vf = format!(
        "format=rgba,drawtext={font_opt}textfile='{}':fontcolor=white:borderw=4:bordercolor=black:fontsize=46:x=(w-text_w)/2:y=(h-text_h)/2",
        escape_ffmpeg_path(tf.path())
    );
    if let Err(e) = run_ffmpeg(ctx, &[
        "-f",
        "lavfi",
        "-i",
        "color=c=0x000000@0.0:s=512x512:d=1",
        "-vf",
        &vf,
        "-frames:v",
        "1",
        dst.path().to_str().unwrap_or(""),
    ])
    .await
    {
        ctx.reply_html(format!(
            "❌ Gagal membuat stiker teks: <code>{}</code>",
            escape_html(&e.to_string())
        ))
        .await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            let _ = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new().mime_type("image/webp").document(uploaded),
                )
                .await;
        }
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal upload stiker: <code>{}</code>", escape_html(&e.to_string()))).await;
        }
    }
}

pub async fn cmd_packinfo(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("<b>Balas ke stiker untuk melihat info pack!</b>").await;
        return;
    };
    let Some(grammers_client::media::Media::Sticker(st)) = rep.media() else {
        ctx.reply_html("⚠️ Pesan yang dibalas bukan stiker.").await;
        return;
    };
    let stickerset = match &st.document.raw.document {
        Some(tl::enums::Document::Document(doc)) => doc.attributes.iter().find_map(|a| match a {
            tl::enums::DocumentAttribute::Sticker(s) => Some(s.stickerset.clone()),
            _ => None,
        }),
        _ => None,
    };
    let Some(stickerset) = stickerset else {
        ctx.reply_html("⚠️ Stiker ini tidak memiliki informasi pack.").await;
        return;
    };

    match ctx
        .client
        .invoke(&tl::functions::messages::GetStickerSet {
            stickerset,
            hash: 0,
        })
        .await
    {
        Ok(tl::enums::messages::StickerSet::Set(set)) => {
            let tl::enums::StickerSet::Set(info) = set.set;
            ctx.reply_html(format!(
                "<b>🎨 Info Sticker Pack</b>\n\n\
                 • <b>Judul:</b> {}\n\
                 • <b>Short Name:</b> <code>{}</code>\n\
                 • <b>Jumlah Stiker:</b> <code>{}</code>\n\
                 • <b>Link:</b> https://t.me/addstickers/{}",
                escape_html(&info.title),
                escape_html(&info.short_name),
                info.count,
                escape_html(&info.short_name)
            ))
            .await;
        }
        _ => ctx.reply_html("❌ Gagal mengambil informasi sticker pack.").await,
    }
}

// ==================== QUOTLY (.q) & CARBON (.carbon) ====================

pub async fn cmd_quotly(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("Usage: balas ke pesan teks lalu ketik <code>.q [warna]</code>")
            .await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let color = match ctx
        .cmd
        .args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("white") => "#ffffff",
        Some("blue") => "#1b4f72",
        Some("red") => "#7b241c",
        Some("green") => "#145a32",
        Some("purple") => "#4a235a",
        Some("pink") => "#880e4f",
        Some("grey") | Some("gray") => "#424949",
        _ => "#1b1429",
    };

    let (sender_id, first_name, username) = match rep.sender() {
        Some(Peer::User(u)) => (
            u.id().bare_id_unchecked(),
            u.full_name(),
            u.username().unwrap_or("").to_string(),
        ),
        _ => (ctx.user_id, "User".to_string(), String::new()),
    };

    let payload = json!({
        "type": "quote",
        "format": "webp",
        "backgroundColor": color,
        "width": 512,
        "height": 768,
        "scale": 2,
        "messages": [{
            "entities": [],
            "avatar": true,
            "from": {
                "id": sender_id,
                "name": first_name,
                "username": username
            },
            "text": rep.text(),
            "replyMessage": {}
        }]
    });

    let http = ctx.mgr.http();
    let Ok(resp) = http
        .post("https://bot.lyo.su/quote/generate")
        .json(&payload)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        ctx.reply_html("❌ Gagal menghubungi API Quotly.").await;
        return;
    };
    let Ok(val) = resp.json::<Value>().await else {
        ctx.reply_html("❌ Respons Quotly tidak valid.").await;
        return;
    };
    let Some(img_b64) = val.pointer("/result/image").and_then(|v| v.as_str()) else {
        ctx.reply_html("❌ API Quotly tidak mengembalikan gambar.").await;
        return;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(img_b64) else {
        ctx.reply_html("❌ Gagal mendekode stiker Quotly.").await;
        return;
    };

    let Ok(tmp) = tempfile::Builder::new().suffix(".webp").tempfile() else {
        return;
    };
    if let Ok(mut f) = tokio::fs::File::create(tmp.path()).await {
        let _ = f.write_all(&bytes).await;
        let _ = f.flush().await;
    }
    match ctx.upload_file_fast(tmp.path()).await {
        Ok(uploaded) => {
            let _ = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new().mime_type("image/webp").document(uploaded),
                )
                .await;
        }
        Err(e) => {
            ctx.reply_html(format!("❌ Gagal upload Quotly: <code>{}</code>", escape_html(&e.to_string()))).await;
        }
    }
}

pub async fn cmd_carbon(ctx: &CommandContext<'_>) {
    let color_arg = ctx.cmd.args.first().map(|s| s.to_ascii_lowercase());
    let (bg, code) = match color_arg.as_deref() {
        Some("blue") => ("rgba(0, 47, 255, 0.8)", ctx.cmd.args[1..].join(" ")),
        Some("black") => ("rgba(0, 0, 0, 1)", ctx.cmd.args[1..].join(" ")),
        Some("green") => ("rgba(0, 255, 0, 1)", ctx.cmd.args[1..].join(" ")),
        Some("red") => ("rgba(255, 0, 0, 1)", ctx.cmd.args[1..].join(" ")),
        Some("purple") => ("rgba(189, 0, 255, 1)", ctx.cmd.args[1..].join(" ")),
        Some("orange") => ("rgba(255, 155, 0, 1)", ctx.cmd.args[1..].join(" ")),
        Some("pink") => ("rgba(255, 57, 255, 0.8)", ctx.cmd.args[1..].join(" ")),
        _ => ("rgba(171, 184, 195, 1)", ctx.cmd.args_raw.clone()),
    };

    let code = if !code.trim().is_empty() {
        code
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("Usage: <code>.carbon [warna] &lt;kode/teks&gt;</code> atau balas ke pesan.")
            .await;
        return;
    };

    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🎨 <code>Membuat Carbon...</code>")).await else {
        return;
    };

    let http = ctx.mgr.http();
    let Ok(resp) = http
        .post("https://carbonara.solopov.dev/api/cook")
        .json(&json!({ "code": code, "backgroundColor": bg }))
        .timeout(Duration::from_secs(25))
        .send()
        .await
    else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal menghubungi API Carbonara.")).await;
        return;
    };
    let Ok(bytes) = resp.bytes().await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membaca gambar Carbon.")).await;
        return;
    };
    let Ok(tmp) = tempfile::Builder::new().suffix(".png").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    if let Ok(mut f) = tokio::fs::File::create(tmp.path()).await {
        let _ = f.write_all(&bytes).await;
        let _ = f.flush().await;
    }
    match ctx.upload_file_fast(tmp.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new()
                        .photo(uploaded)
                        .html("✨ <b>Carbonised by Riaa Userbot</b>"),
                )
                .await
            {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim Carbon: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload Carbon: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

// ==================== RMBG (.rmbg), OCR (.ocr), QRREAD (.qrread), WRITE (.write), TOLINK (.tolink), TOTEXT (.totext) ====================

pub async fn cmd_rmbg(ctx: &CommandContext<'_>) {
    if !ctx.require_api_quota().await {
        return;
    }
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("Usage: balas ke foto lalu ketik <code>.rmbg</code>").await;
        return;
    };
    let api_key = std::env::var("RMBG_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let Some(key) = api_key else {
        ctx.reply_html("⚠️ Setel <code>RMBG_API_KEY</code> di <code>.env</code> untuk menggunakan <code>.rmbg</code>.")
            .await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("✂️ <code>Menghapus background...</code>")).await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".jpg", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(raw_bytes) = tokio::fs::read(src.path()).await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membaca file gambar.")).await;
        return;
    };

    let form = reqwest::multipart::Form::new()
        .part(
            "image_file",
            reqwest::multipart::Part::bytes(raw_bytes).file_name("input.jpg"),
        )
        .text("size", "auto");

    let http = ctx.mgr.http();
    let Ok(resp) = http
        .post("https://api.remove.bg/v1.0/removebg")
        .header("X-Api-Key", key.trim())
        .multipart(form)
        .timeout(Duration::from_secs(30))
        .send()
        .await
    else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal menghubungi API remove.bg.")).await;
        return;
    };
    if !resp.status().is_success() {
        let _ = status
            .edit(InputMessage::new().html(format!("❌ remove.bg error: HTTP {}", resp.status())))
            .await;
        return;
    }
    let Ok(png_bytes) = resp.bytes().await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membaca hasil remove.bg.")).await;
        return;
    };
    let Ok(dst) = tempfile::Builder::new().suffix(".png").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    if let Ok(mut f) = tokio::fs::File::create(dst.path()).await {
        let _ = f.write_all(&png_bytes).await;
        let _ = f.flush().await;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx
                .client
                .send_message(chat, InputMessage::new().file(uploaded))
                .await
            {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim PNG: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload PNG: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

pub async fn cmd_ocr(ctx: &CommandContext<'_>) {
    if !ctx.require_pro().await || !ctx.require_api_quota().await {
        return;
    }
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("Usage: balas ke foto lalu ketik <code>.ocr [lang]</code>")
            .await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let lang = ctx.cmd.args.first().map(|s| s.as_str()).unwrap_or("eng");
    let api_key = std::env::var("OCR_SPACE_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "helloworld".to_string());

    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🔍 <code>Membaca teks OCR...</code>")).await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".png", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(bytes) = tokio::fs::read(src.path()).await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membaca file gambar.")).await;
        return;
    };
    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(bytes).file_name("ocr.png"),
        )
        .text("apikey", api_key)
        .text("language", lang.to_string());

    let http = ctx.mgr.http();
    let Ok(resp) = http
        .post("https://api.ocr.space/parse/image")
        .multipart(form)
        .timeout(Duration::from_secs(30))
        .send()
        .await
    else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal menghubungi API OCR.space.")).await;
        return;
    };
    if let Ok(val) = resp.json::<Value>().await {
        if let Some(parsed) = val
            .pointer("/ParsedResults/0/ParsedText")
            .and_then(|v| v.as_str())
        {
            if !parsed.trim().is_empty() {
                edit_or_chunk_plain(&status, ctx.client, chat, Some("📄 <b>Hasil OCR:</b>"), parsed)
                    .await;
                return;
            }
        }
    }
    let _ = status.edit(InputMessage::new().html("⚠️ Tidak ada teks yang terdeteksi.")).await;
}

pub async fn cmd_qrread(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("Usage: balas ke foto QR Code lalu ketik <code>.qrread</code>")
            .await;
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🔍 <code>Membaca QR Code...</code>")).await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".png", MAX_IMAGE_API_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(bytes) = tokio::fs::read(src.path()).await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membaca file gambar.")).await;
        return;
    };
    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(bytes).file_name("qr.png"),
    );

    let http = ctx.mgr.http();
    let Ok(resp) = http
        .post("https://api.qrserver.com/v1/read-qr-code/")
        .multipart(form)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal menghubungi decoder QR.")).await;
        return;
    };
    if let Ok(val) = resp.json::<Value>().await {
        if let Some(data) = val.pointer("/0/symbol/0/data").and_then(|v| v.as_str()) {
            let _ = status
                .edit(InputMessage::new().html(format!(
                    "🔳 <b>Data QR Code:</b>\n<code>{}</code>",
                    escape_html(data)
                )))
                .await;
            return;
        }
    }
    let _ = status.edit(InputMessage::new().html("⚠️ QR Code tidak dapat dibaca.")).await;
}

pub async fn cmd_write(ctx: &CommandContext<'_>) {
    let text = if !ctx.cmd.args_raw.is_empty() {
        ctx.cmd.args_raw.clone()
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("Usage: <code>.write Halo Dunia</code> atau balas ke pesan.")
            .await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("✍️ <code>Menulis di kertas...</code>")).await else {
        return;
    };

    let wrapped = wrap_lines(&text, 48).join("\n");
    let Ok(tf) = write_drawtext_file(&wrapped).await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file teks.")).await;
        return;
    };
    let kertas = ctx.mgr.config().resources_dir.join("kertas.jpg");
    let Ok(dst) = tempfile::Builder::new().suffix(".jpg").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };

    let font_opt = resolve_drawtext_font_opt(ctx, "assfont.ttf");
    let vf = format!(
        "drawtext={font_opt}textfile='{}':fontcolor=0x011637:fontsize=30:x=150:y=140:line_spacing=10",
        escape_ffmpeg_path(tf.path())
    );

    let res = if Path::new(&kertas).exists() {
        run_ffmpeg(ctx, &[
            "-i",
            kertas.to_str().unwrap_or(""),
            "-vf",
            &vf,
            dst.path().to_str().unwrap_or(""),
        ])
        .await
    } else {
        run_ffmpeg(ctx, &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0xfdfbf7:s=1024x1280:d=1",
            "-vf",
            &vf,
            "-frames:v",
            "1",
            dst.path().to_str().unwrap_or(""),
        ])
        .await
    };

    if let Err(e) = res {
        let _ = status.edit(InputMessage::new().html(format!("❌ Gagal menulis: <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }

    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx
                .client
                .send_message(chat, InputMessage::new().photo(uploaded))
                .await
            {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim gambar: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload gambar: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

pub async fn cmd_bon(ctx: &CommandContext<'_>) {
    let content = if !ctx.cmd.args_raw.is_empty() {
        ctx.cmd.args_raw.clone()
    } else {
        format!("NAME: User\nID: {}\nPLAN: Riaa Userbot v2", ctx.user_id)
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🧾 <code>Membuat nota...</code>")).await else {
        return;
    };

    let Ok(tf) = write_drawtext_file(&wrap_lines(&content, 40).join("\n")).await else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file teks.")).await;
        return;
    };
    let nota = ctx.mgr.config().resources_dir.join("nota.png");
    let Ok(dst) = tempfile::Builder::new().suffix(".png").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };

    let font_opt = resolve_drawtext_font_opt(ctx, "atwriter.ttf");
    let vf = format!(
        "drawtext={font_opt}textfile='{}':fontcolor=0x011637:fontsize=36:x=120:y=180:line_spacing=12",
        escape_ffmpeg_path(tf.path())
    );

    let res = if Path::new(&nota).exists() {
        run_ffmpeg(ctx, &["-i", nota.to_str().unwrap_or(""), "-vf", &vf, dst.path().to_str().unwrap_or("")]).await
    } else {
        run_ffmpeg(ctx, &[
            "-f", "lavfi", "-i", "color=c=0xfef9e7:s=900x1100:d=1",
            "-vf", &vf, "-frames:v", "1", dst.path().to_str().unwrap_or(""),
        ]).await
    };

    if let Err(e) = res {
        let _ = status.edit(InputMessage::new().html(format!("❌ Gagal membuat nota: <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }
    match ctx.upload_file_fast(dst.path()).await {
        Ok(uploaded) => {
            if let Err(e) = ctx.client.send_message(chat, InputMessage::new().photo(uploaded)).await {
                let _ = status.edit(InputMessage::new().html(format!("❌ Gagal kirim nota: <code>{}</code>", escape_html(&e.to_string())))).await;
                return;
            }
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ Gagal upload nota: <code>{}</code>", escape_html(&e.to_string())))).await;
        }
    }
}

fn detect_media_filename_and_mime(msg: &Message) -> (String, String) {
    if let tl::enums::Message::Message(m) = &msg.raw {
        match &m.media {
            Some(tl::enums::MessageMedia::Photo(_)) => {
                return ("image.jpg".to_string(), "image/jpeg".to_string());
            }
            Some(tl::enums::MessageMedia::Document(md)) => {
                if let Some(tl::enums::Document::Document(doc)) = &md.document {
                    let mime = if doc.mime_type.trim().is_empty() {
                        "application/octet-stream".to_string()
                    } else {
                        doc.mime_type.clone()
                    };
                    for attr in &doc.attributes {
                        if let tl::enums::DocumentAttribute::Filename(f) = attr {
                            if !f.file_name.trim().is_empty() {
                                return (f.file_name.trim().to_string(), mime);
                            }
                        }
                    }
                    let ext = match mime.as_str() {
                        "image/jpeg" | "image/jpg" => "jpg",
                        "image/png" => "png",
                        "image/webp" => "webp",
                        "image/gif" => "gif",
                        "video/mp4" => "mp4",
                        "video/webm" => "webm",
                        "audio/mpeg" => "mp3",
                        "audio/ogg" => "ogg",
                        "application/pdf" => "pdf",
                        "application/zip" => "zip",
                        _ => mime
                            .split('/')
                            .nth(1)
                            .and_then(|s| s.split(';').next())
                            .filter(|s| !s.is_empty() && s.len() <= 8)
                            .unwrap_or("bin"),
                    };
                    return (format!("media.{ext}"), mime);
                }
            }
            _ => {}
        }
    }
    ("upload.jpg".to_string(), "image/jpeg".to_string())
}

fn normalize_tmpfiles_direct_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if let Some(rest) = trimmed.strip_prefix("https://tmpfiles.org/") {
        if !rest.starts_with("dl/") {
            return format!("https://tmpfiles.org/dl/{rest}");
        }
    } else if let Some(rest) = trimmed.strip_prefix("http://tmpfiles.org/") {
        if !rest.starts_with("dl/") {
            return format!("https://tmpfiles.org/dl/{rest}");
        }
    }
    trimmed.to_string()
}

/// Multi-host anonymous media-to-direct-link uploader (Telegraph upload replacement).
/// Cascade: ImgBB (optional via `IMGBB_API_KEY`) -> Catbox.moe -> Qu.ax -> Litterbox (72h) -> Tmpfiles.org.
pub async fn upload_bytes_to_public_link(
    http: &reqwest::Client,
    bytes: &[u8],
    file_name: &str,
    mime_type: &str,
) -> anyhow::Result<(String, &'static str)> {
    let mut errors: Vec<String> = Vec::new();

    // 0. Optional ImgBB (permanent image host if IMGBB_API_KEY is configured)
    if mime_type.starts_with("image/") {
        if let Ok(api_key) = std::env::var("IMGBB_API_KEY") {
            let key = api_key.trim();
            if !key.is_empty() {
                let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                let form = reqwest::multipart::Form::new()
                    .text("key", key.to_string())
                    .text("image", b64);
                match http
                    .post("https://api.imgbb.com/1/upload")
                    .multipart(form)
                    .timeout(Duration::from_secs(25))
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => {
                        if let Ok(v) = r.json::<Value>().await {
                            if let Some(url) = v
                                .pointer("/data/url")
                                .and_then(|u| u.as_str())
                                .filter(|u| u.starts_with("http"))
                            {
                                return Ok((url.to_string(), "ImgBB"));
                            }
                        }
                        errors.push("ImgBB: respons JSON tidak valid".to_string());
                    }
                    Ok(r) => errors.push(format!("ImgBB: HTTP {}", r.status())),
                    Err(e) => errors.push(format!("ImgBB: {e}")),
                }
            }
        }
    }

    // 1. Catbox.moe (permanent direct link, up to 200 MB)
    {
        let part = reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name(file_name.to_string())
            .mime_str(mime_type)
            .unwrap_or_else(|_| {
                reqwest::multipart::Part::bytes(bytes.to_vec()).file_name(file_name.to_string())
            });
        let form = reqwest::multipart::Form::new()
            .text("reqtype", "fileupload")
            .part("fileToUpload", part);
        match http
            .post("https://catbox.moe/user/api.php")
            .multipart(form)
            .timeout(Duration::from_secs(25))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                if let Ok(txt) = r.text().await {
                    let clean = txt.trim();
                    if clean.starts_with("http://") || clean.starts_with("https://") {
                        return Ok((clean.to_string(), "Catbox"));
                    }
                    errors.push(format!("Catbox: respons tak terduga ({clean})"));
                }
            }
            Ok(r) => errors.push(format!("Catbox: HTTP {}", r.status())),
            Err(e) => errors.push(format!("Catbox: {e}")),
        }
    }

    // 2. Qu.ax (permanent direct link, fast CDN)
    {
        let part = reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name(file_name.to_string())
            .mime_str(mime_type)
            .unwrap_or_else(|_| {
                reqwest::multipart::Part::bytes(bytes.to_vec()).file_name(file_name.to_string())
            });
        let form = reqwest::multipart::Form::new().part("files[]", part);
        match http
            .post("https://qu.ax/upload.php")
            .multipart(form)
            .timeout(Duration::from_secs(25))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                if let Ok(v) = r.json::<Value>().await {
                    if let Some(url) = v
                        .pointer("/files/0/url")
                        .and_then(|u| u.as_str())
                        .filter(|u| u.starts_with("http"))
                    {
                        return Ok((url.to_string(), "Qu.ax"));
                    }
                }
                errors.push("Qu.ax: respons JSON tidak valid".to_string());
            }
            Ok(r) => errors.push(format!("Qu.ax: HTTP {}", r.status())),
            Err(e) => errors.push(format!("Qu.ax: {e}")),
        }
    }

    // 3. Litterbox (Catbox mirror, 72h direct link)
    {
        let part = reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name(file_name.to_string())
            .mime_str(mime_type)
            .unwrap_or_else(|_| {
                reqwest::multipart::Part::bytes(bytes.to_vec()).file_name(file_name.to_string())
            });
        let form = reqwest::multipart::Form::new()
            .text("reqtype", "fileupload")
            .text("time", "72h")
            .part("fileToUpload", part);
        match http
            .post("https://litterbox.catbox.moe/resources/internals/api.php")
            .multipart(form)
            .timeout(Duration::from_secs(25))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                if let Ok(txt) = r.text().await {
                    let clean = txt.trim();
                    if clean.starts_with("http://") || clean.starts_with("https://") {
                        return Ok((clean.to_string(), "Litterbox (72h)"));
                    }
                    errors.push(format!("Litterbox: respons tak terduga ({clean})"));
                }
            }
            Ok(r) => errors.push(format!("Litterbox: HTTP {}", r.status())),
            Err(e) => errors.push(format!("Litterbox: {e}")),
        }
    }

    // 4. Tmpfiles.org (direct link via /dl/)
    {
        let part = reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name(file_name.to_string())
            .mime_str(mime_type)
            .unwrap_or_else(|_| {
                reqwest::multipart::Part::bytes(bytes.to_vec()).file_name(file_name.to_string())
            });
        let form = reqwest::multipart::Form::new().part("file", part);
        match http
            .post("https://tmpfiles.org/api/v1/upload")
            .multipart(form)
            .timeout(Duration::from_secs(25))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                if let Ok(v) = r.json::<Value>().await {
                    if let Some(raw_url) = v
                        .pointer("/data/url")
                        .and_then(|u| u.as_str())
                        .filter(|u| u.starts_with("http"))
                    {
                        return Ok((normalize_tmpfiles_direct_url(raw_url), "Tmpfiles"));
                    }
                }
                errors.push("Tmpfiles: respons JSON tidak valid".to_string());
            }
            Ok(r) => errors.push(format!("Tmpfiles: HTTP {}", r.status())),
            Err(e) => errors.push(format!("Tmpfiles: {e}")),
        }
    }

    tracing::warn!(errors = ?errors, "All media upload hosts failed");
    anyhow::bail!("Semua server upload sedang gagal/ sibuk. Coba lagi sebentar.");
}

/// Shared handler for `.tolink` and `.tgm` (when replying to or captioning a photo/video/sticker/file).
pub async fn upload_message_media_to_link(ctx: &CommandContext<'_>, target: &Message) {
    let chat = ctx.current_peer_ref().await;
    let status = if let Some(peer) = chat {
        match ctx
            .client
            .send_message(
                peer,
                InputMessage::new()
                    .html("🌐 <code>Mengunggah media ke link publik...</code>")
                    .reply_to(Some(ctx.msg.id())),
            )
            .await
        {
            Ok(m) => Some(m),
            Err(_) => ctx
                .client
                .send_message(
                    peer,
                    InputMessage::new().html("🌐 <code>Mengunggah media ke link publik...</code>"),
                )
                .await
                .ok(),
        }
    } else {
        ctx.msg
            .reply(InputMessage::new().html("🌐 <code>Mengunggah media ke link publik...</code>"))
            .await
            .ok()
    };

    let edit_or_reply = |html: String| async {
        if let (Some(peer), Some(st)) = (chat, status.as_ref()) {
            if ctx
                .client
                .edit_message(peer, st.id(), InputMessage::new().html(&html))
                .await
                .is_ok()
            {
                return;
            }
        }
        if let Some(st) = status.as_ref() {
            if st.edit(InputMessage::new().html(&html)).await.is_ok() {
                return;
            }
        }
        ctx.reply_html(html).await;
    };

    let (file_name, mime_type) = detect_media_filename_and_mime(target);
    let suffix = file_name
        .rsplit_once('.')
        .map(|(_, ext)| format!(".{ext}"))
        .unwrap_or_else(|| ".bin".to_string());

    let src = match download_replied_media(ctx, target, &suffix, MAX_TOLINK_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            edit_or_reply(format!("❌ <code>{}</code>", escape_html(&e.to_string()))).await;
            return;
        }
    };
    let Ok(bytes) = tokio::fs::read(src.path()).await else {
        edit_or_reply("❌ Gagal membaca file media.".to_string()).await;
        return;
    };
    if bytes.is_empty() {
        edit_or_reply("❌ File media kosong.".to_string()).await;
        return;
    }

    match upload_bytes_to_public_link(ctx.mgr.http(), &bytes, &file_name, &mime_type).await {
        Ok((url, host)) => {
            if ctx.send_inline_bot_query_reply(&format!("tg_m {url}")).await {
                if let (Some(peer), Some(st)) = (chat, status.as_ref()) {
                    let _ = ctx.client.delete_messages(peer, &[st.id()]).await;
                } else if let Some(st) = status.as_ref() {
                    let _ = st.delete().await;
                }
                return;
            }
            let safe_url = escape_html(&url);
            edit_or_reply(format!(
                "✅ <b>Berhasil diunggah!</b>\n\
                 • <b>Server:</b> <code>{host}</code>\n\
                 • <b>Link:</b> <code>{safe_url}</code>\n\
                 • <a href=\"{safe_url}\">🌐 Buka Link</a>"
            ))
            .await;
        }
        Err(e) => {
            edit_or_reply(format!("❌ <code>{}</code>", escape_html(&e.to_string()))).await;
        }
    }
}

pub async fn cmd_tolink(ctx: &CommandContext<'_>) {
    if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        if rep.media().is_some() {
            upload_message_media_to_link(ctx, &rep).await;
            return;
        }
    }
    if ctx.msg.media().is_some() {
        upload_message_media_to_link(ctx, ctx.msg).await;
        return;
    }
    ctx.reply_html("Usage: balas ke foto/video/stiker/file lalu ketik <code>.tolink</code> (atau <code>.tgm</code>).")
        .await;
}

pub async fn cmd_totext(ctx: &CommandContext<'_>) {
    let Some(rep) = ctx.msg.get_reply().await.ok().flatten() else {
        ctx.reply_html("Usage: balas ke voice note / audio / video lalu ketik <code>.totext</code>")
            .await;
        return;
    };
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx.msg.reply(InputMessage::new().html("🎙️ <code>Mengonversi suara ke teks...</code>")).await else {
        return;
    };
    let src = match download_replied_media(ctx, &rep, ".ogg", MAX_FFMPEG_INPUT_BYTES).await {
        Ok(f) => f,
        Err(e) => {
            let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
            return;
        }
    };
    let Ok(wav) = tempfile::Builder::new().suffix(".wav").tempfile() else {
        let _ = status.edit(InputMessage::new().html("❌ Gagal membuat file sementara.")).await;
        return;
    };
    if let Err(e) = run_ffmpeg(ctx, &[
        "-i",
        src.path().to_str().unwrap_or(""),
        "-ar",
        "16000",
        "-ac",
        "1",
        wav.path().to_str().unwrap_or(""),
    ])
    .await
    {
        let _ = status.edit(InputMessage::new().html(format!("❌ <code>{}</code>", escape_html(&e.to_string())))).await;
        return;
    }

    if let Ok(meta) = tokio::fs::metadata(wav.path()).await {
        if meta.len() > MAX_WHISPER_BYTES {
            let _ = status
                .edit(InputMessage::new().html("❌ Durasi audio terlalu panjang (hasil WAV > 25 MB batas Whisper API)."))
                .await;
            return;
        }
    }

    if let Ok(api_key) = std::env::var("OPENAI_API_KEY") {
        if !api_key.trim().is_empty() {
            if let Ok(bytes) = tokio::fs::read(wav.path()).await {
                let form = reqwest::multipart::Form::new()
                    .part(
                        "file",
                        reqwest::multipart::Part::bytes(bytes).file_name("audio.wav"),
                    )
                    .text("model", "whisper-1")
                    .text("language", "id");
                let http = ctx.mgr.http();
                if let Ok(resp) = http
                    .post("https://api.openai.com/v1/audio/transcriptions")
                    .bearer_auth(api_key.trim())
                    .multipart(form)
                    .timeout(Duration::from_secs(40))
                    .send()
                    .await
                {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(text) = val.get("text").and_then(|v| v.as_str()) {
                            edit_or_chunk_plain(
                                &status,
                                ctx.client,
                                chat,
                                Some("🗣️ <b>Hasil Transkripsi:</b>"),
                                text,
                            )
                            .await;
                            return;
                        }
                    }
                }
            }
        }
    }

    let _ = status
        .edit(InputMessage::new().html("⚠️ Setel <code>OPENAI_API_KEY</code> di <code>.env</code> untuk mengaktifkan transkripsi Whisper <code>.totext</code>."))
        .await;
}

fn escape_ffmpeg_path(p: &Path) -> String {
    p.to_str()
        .unwrap_or("")
        .replace('\\', "/")
        .replace(':', "\\:")
}

fn wrap_lines(text: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut cur = String::new();
        for ch in line.chars() {
            cur.push(ch);
            if cur.chars().count() >= max_chars {
                out.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() || line.is_empty() {
            out.push(cur);
        }
        if out.len() >= 25 {
            break;
        }
    }
    out
}

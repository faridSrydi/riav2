use crate::plugins::{edit_or_chunk_plain, escape_html, CommandContext};
use chrono::{DateTime, Duration as ChronoDuration, NaiveTime, TimeZone, Utc};
use chrono_tz::Asia::Jakarta;
use grammers_client::message::InputMessage;
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use image::Luma;
use qrcode::QrCode;
use serde_json::Value;
use std::time::{Duration, UNIX_EPOCH};

// ==================== SAFE KALKULATOR (NO EVAL / ZERO RCE) ====================

pub async fn cmd_kalkulator(ctx: &CommandContext<'_>) {
    if ctx.cmd.args_raw.is_empty() {
        // Launch interactive inline calculator keyboard via `@username_bot` (matches v1!)
        if ctx.send_inline_bot_query("callculator").await {
            return;
        }
        ctx.reply_html(
            "🧮 <b>Kalkulator v2</b>\n\
             Usage: <code>.hitung (25 + 15) * 3 / 2</code>\n\
             Operator didukung: <code>+ - * / % ^ ( )</code>",
        )
        .await;
        return;
    }

    match eval_math_expr(&ctx.cmd.args_raw) {
        Ok(val) => {
            let formatted = if (val.fract()).abs() < 1e-10 {
                format!("{:.0}", val)
            } else {
                format!("{:.6}", val)
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_string()
            };
            ctx.reply_html(format!(
                "🧮 <b>Hasil:</b>\n<code>{}</code> = <b><code>{formatted}</code></b>",
                escape_html(&ctx.cmd.args_raw)
            ))
            .await;
        }
        Err(e) => {
            ctx.reply_html(format!(
                "❌ Ekspresi matematika tidak valid: <code>{}</code>",
                escape_html(&e)
            ))
            .await;
        }
    }
}

pub fn eval_math_expr(input: &str) -> Result<f64, String> {
    let clean = input.replace('x', "*").replace('×', "*").replace('÷', "/");
    let mut parser = MathParser::new(&clean);
    let result = parser.parse_expr()?;
    parser.skip_ws();
    if !parser.is_eof() {
        return Err(format!("Token tak terduga di '{}'", parser.rest()));
    }
    if !result.is_finite() {
        return Err("Hasil tidak terhingga / pembagian dengan nol".to_string());
    }
    Ok(result)
}

struct MathParser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> MathParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            s: input.as_bytes(),
            pos: 0,
        }
    }
    fn is_eof(&self) -> bool {
        self.pos >= self.s.len()
    }
    fn rest(&self) -> &str {
        std::str::from_utf8(&self.s[self.pos..]).unwrap_or("")
    }
    fn skip_ws(&mut self) {
        while !self.is_eof() && self.s[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.s.get(self.pos).copied()
    }
    fn parse_expr(&mut self) -> Result<f64, String> {
        let mut left = self.parse_term()?;
        while let Some(op) = self.peek() {
            match op {
                b'+' => {
                    self.pos += 1;
                    left += self.parse_term()?;
                }
                b'-' => {
                    self.pos += 1;
                    left -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Ok(left)
    }
    fn parse_term(&mut self) -> Result<f64, String> {
        let mut left = self.parse_power()?;
        while let Some(op) = self.peek() {
            match op {
                b'*' => {
                    self.pos += 1;
                    left *= self.parse_power()?;
                }
                b'/' => {
                    self.pos += 1;
                    let r = self.parse_power()?;
                    if r == 0.0 {
                        return Err("Pembagian dengan nol".into());
                    }
                    left /= r;
                }
                b'%' => {
                    self.pos += 1;
                    let r = self.parse_power()?;
                    if r == 0.0 {
                        return Err("Modulo dengan nol".into());
                    }
                    left %= r;
                }
                _ => break,
            }
        }
        Ok(left)
    }
    fn parse_power(&mut self) -> Result<f64, String> {
        let base = self.parse_unary()?;
        if self.peek() == Some(b'^') {
            self.pos += 1;
            let exp = self.parse_power()?;
            return Ok(base.powf(exp));
        }
        Ok(base)
    }
    fn parse_unary(&mut self) -> Result<f64, String> {
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.pos += 1;
                Ok(-self.parse_unary()?)
            }
            _ => self.parse_primary(),
        }
    }
    fn parse_primary(&mut self) -> Result<f64, String> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let v = self.parse_expr()?;
            if self.peek() != Some(b')') {
                return Err("Kurung tutup ')' hilang".into());
            }
            self.pos += 1;
            return Ok(v);
        }
        let start = self.pos;
        while !self.is_eof() && (self.s[self.pos].is_ascii_digit() || self.s[self.pos] == b'.') {
            self.pos += 1;
        }
        if start == self.pos {
            return Err("Angka diharapkan".into());
        }
        let num_str = std::str::from_utf8(&self.s[start..self.pos]).map_err(|e| e.to_string())?;
        num_str.parse::<f64>().map_err(|_| format!("Angka tidak valid: {num_str}"))
    }
}

// ==================== OFFLINE UNICODE FONT GENERATOR ====================

pub async fn cmd_font(ctx: &CommandContext<'_>) {
    let source = if !ctx.cmd.args_raw.is_empty() {
        ctx.cmd.args_raw.clone()
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("Usage: <code>.font Halo Dunia</code> atau balas ke pesan.")
            .await;
        return;
    };

    // Prefer interactive inline font switcher via `@username_bot` (matches v1!), fallback to all-in-one text.
    let truncated: String = source.chars().take(180).collect();
    if ctx
        .send_inline_bot_query(&format!("get_font {truncated}"))
        .await
    {
        return;
    }

    let bold = escape_html(&map_unicode_font(&source, 0x1D400, 0x1D41A, Some(0x1D7CE)));
    let italic = escape_html(&map_unicode_font(&source, 0x1D434, 0x1D44E, None));
    let mono = escape_html(&map_unicode_font(&source, 0x1D670, 0x1D68A, Some(0x1D7F6)));
    let double = escape_html(&map_unicode_font(&source, 0x1D538, 0x1D552, Some(0x1D7D8)));
    let smallcaps = escape_html(&to_smallcaps(&source));

    let out = format!(
        "<b>✨ Font Generator:</b>\n\n\
         • <b>Bold:</b> <code>{bold}</code>\n\
         • <b>Italic:</b> <code>{italic}</code>\n\
         • <b>Mono:</b> <code>{mono}</code>\n\
         • <b>Double:</b> <code>{double}</code>\n\
         • <b>SmallCaps:</b> <code>{smallcaps}</code>"
    );
    ctx.reply_html(out).await;
}

pub fn map_unicode_font(text: &str, upper_base: u32, lower_base: u32, digit_base: Option<u32>) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                char::from_u32(upper_base + (c as u32 - 'A' as u32)).unwrap_or(c)
            } else if c.is_ascii_lowercase() {
                char::from_u32(lower_base + (c as u32 - 'a' as u32)).unwrap_or(c)
            } else if c.is_ascii_digit() {
                digit_base
                    .and_then(|b| char::from_u32(b + (c as u32 - '0' as u32)))
                    .unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

pub fn to_smallcaps(text: &str) -> String {
    const MAP: &str = "ᴀʙᴄᴅᴇꜰɢʜɪᴊᴋʟᴍɴᴏᴘǫʀꜱᴛᴜᴠᴡxʏᴢ";
    let table: Vec<char> = MAP.chars().collect();
    text.chars()
        .map(|c| {
            let lower = c.to_ascii_lowercase();
            if lower.is_ascii_lowercase() {
                table[(lower as usize) - ('a' as usize)]
            } else {
                c
            }
        })
        .collect()
}

// ==================== OFFLINE QR CODE GENERATOR ====================

pub async fn cmd_qrgen(ctx: &CommandContext<'_>) {
    let data = if !ctx.cmd.args_raw.is_empty() {
        ctx.cmd.args_raw.clone()
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("Usage: <code>.qrgen https://t.me/riaa_userbot</code> atau balas ke pesan.")
            .await;
        return;
    };

    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };

    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("⚙️ <code>Membuat gambar QR Code...</code>"))
        .await
    else {
        return;
    };

    let qr_res = tokio::task::spawn_blocking(move || -> anyhow::Result<tempfile::NamedTempFile> {
        let code = QrCode::new(data.as_bytes())?;
        let img = code
            .render::<Luma<u8>>()
            .min_dimensions(512, 512)
            .quiet_zone(true)
            .build();
        let tmp = tempfile::Builder::new().suffix(".png").tempfile()?;
        img.save(tmp.path())?;
        Ok(tmp)
    })
    .await;

    let Ok(Ok(tmp_file)) = qr_res else {
        let _ = status
            .edit(InputMessage::new().html("❌ Gagal membuat QR Code."))
            .await;
        return;
    };

    match ctx.client.upload_file(tmp_file.path()).await {
        Ok(uploaded) => {
            let _ = ctx
                .client
                .send_message(
                    chat,
                    InputMessage::new()
                        .photo(uploaded)
                        .html("🔳 <b>QR Code berhasil dibuat!</b>"),
                )
                .await;
            let _ = status.delete().await;
        }
        Err(e) => {
            let _ = status
                .edit(InputMessage::new().html(format!("❌ Gagal upload QR: <code>{e}</code>")))
                .await;
        }
    }
}

// ==================== REMINDERS (TELEGRAM SCHEDULED MESSAGES) ====================

pub fn parse_reminder_schedule(
    spec: &str,
    now_utc: DateTime<Utc>,
) -> Result<(Vec<DateTime<Utc>>, String), String> {
    let lower = spec.trim().to_ascii_lowercase();

    // Check repeat suffix like `10mx3`
    let (base, repeat) = if let Some(idx) = lower.rfind('x') {
        let count_str = &lower[idx + 1..];
        if let Ok(cnt) = count_str.parse::<usize>() {
            (&lower[..idx], cnt.clamp(1, 20))
        } else {
            (lower.as_str(), 1)
        }
    } else {
        (lower.as_str(), 1)
    };

    if base.contains(':') {
        let parts: Vec<&str> = base.split(':').collect();
        if parts.len() != 2 {
            return Err("Format jam harus HH:MM (contoh: 23:30)".into());
        }
        let hour: u32 = parts[0].parse().map_err(|_| "Jam tidak valid")?;
        let min: u32 = parts[1].parse().map_err(|_| "Menit tidak valid")?;
        let nt = NaiveTime::from_hms_opt(hour, min, 0).ok_or("Jam/menit di luar rentang")?;
        let now_jkt = now_utc.with_timezone(&Jakarta);
        let mut target_jkt = Jakarta
            .from_local_datetime(&now_jkt.date_naive().and_time(nt))
            .single()
            .ok_or("Konversi zona waktu WIB gagal")?;
        if target_jkt <= now_jkt {
            target_jkt += ChronoDuration::days(1);
        }
        let label = target_jkt.format("%d-%m-%Y %H:%M WIB").to_string();
        return Ok((vec![target_jkt.with_timezone(&Utc)], label));
    }

    // Parse relative duration e.g. 30s, 15m, 2h, 1d, 1w
    let num_part: String = base.chars().take_while(|c| c.is_ascii_digit()).collect();
    let unit_part: String = base.chars().skip_while(|c| c.is_ascii_digit()).collect();
    let val: i64 = num_part
        .parse()
        .map_err(|_| "Durasi waktu tidak valid (contoh: 10m, 2h, 30s, 23:30)")?;
    if val <= 0 {
        return Err("Durasi harus lebih besar dari 0".into());
    }
    let step_secs: i64 = match unit_part.as_str() {
        "s" | "sec" | "detik" => val,
        "m" | "min" | "menit" => val * 60,
        "h" | "j" | "jam" => val * 3600,
        "d" | "hari" => val * 86400,
        "w" | "minggu" => val * 604800,
        _ => return Err("Satuan waktu tidak dikenal. Gunakan s/m/h/d/w atau HH:MM".into()),
    };

    let mut times = Vec::with_capacity(repeat);
    let mut cursor = now_utc;
    for _ in 0..repeat {
        cursor += ChronoDuration::seconds(step_secs);
        times.push(cursor);
    }
    let first_jkt = times[0]
        .with_timezone(&Jakarta)
        .format("%d-%m-%Y %H:%M:%S WIB")
        .to_string();
    Ok((times, first_jkt))
}

pub async fn cmd_remind(ctx: &CommandContext<'_>, to_self: bool, silent: bool) {
    if !ctx.require_pro().await {
        return;
    }
    if ctx.cmd.args.is_empty() {
        ctx.reply_html(
            "🕒 <b>Reminders</b>\n\
             Usage: <code>.remind 30m Makan siang!</code> atau <code>.remind 23:30 Tidur!</code>\n\
             Pengulangan: <code>.remind 1mx5 Bangun!</code>",
        )
        .await;
        return;
    }

    let time_spec = &ctx.cmd.args[0];
    let text = if ctx.cmd.args.len() > 1 {
        ctx.cmd.args[1..].join(" ")
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("⚠️ Berikan teks pengingat atau balas ke pesan.")
            .await;
        return;
    };

    let (times, label) = match parse_reminder_schedule(time_spec, Utc::now()) {
        Ok(v) => v,
        Err(e) => {
            ctx.reply_html(format!("❌ {e}")).await;
            return;
        }
    };

    let target_peer = if to_self {
        PeerRef {
            id: PeerId::self_user(),
            auth: PeerAuth::default(),
        }
    } else {
        let Some(p) = ctx.current_peer_ref().await else {
            return;
        };
        p
    };

    let mut scheduled = 0usize;
    for dt in &times {
        let secs = dt.timestamp().max(0) as u64;
        let sys_time = UNIX_EPOCH + Duration::from_secs(secs);
        let msg = InputMessage::new().text(&text).schedule_date(Some(sys_time));
        if ctx.client.send_message(target_peer, msg).await.is_ok() {
            scheduled += 1;
        }
    }

    let dest_str = if to_self { "Saved Messages" } else { "obrolan ini" };
    let notice = ctx
        .msg
        .reply(InputMessage::new().html(format!(
            "🕒 <b>Pengingat dijadwalkan</b> ke {dest_str}!\n\
             • <b>Jadwal pertama:</b> <code>{label}</code>\n\
             • <b>Jumlah pesan:</b> <code>{scheduled}</code>"
        )))
        .await
        .ok();

    if silent {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = ctx.msg.delete().await;
        if let Some(n) = notice {
            let _ = n.delete().await;
        }
    }
}

// ==================== CRYPTO PRICE & CONVERTER ====================

pub async fn cmd_crypto_price(ctx: &CommandContext<'_>) {
    let Some(coin) = ctx.cmd.args.first() else {
        ctx.reply_html("Usage: <code>.price btc</code>").await;
        return;
    };
    let sym = coin.to_ascii_uppercase();
    let http = ctx.mgr.http();
    let mut req = http
        .get("https://min-api.cryptocompare.com/data/price")
        .query(&[("fsym", sym.as_str()), ("tsyms", "USD,IDR,BTC")])
        .timeout(Duration::from_secs(10));
    if let Ok(key) = std::env::var("CRYPTOCOMPARE_API_KEY") {
        if !key.trim().is_empty() {
            req = req.header("authorization", format!("Apikey {}", key.trim()));
        }
    }

    let Ok(resp) = req.send().await else {
        ctx.reply_html("❌ Gagal menghubungi API harga Crypto.").await;
        return;
    };
    let Ok(val) = resp.json::<Value>().await else {
        ctx.reply_html("❌ Respons API Crypto tidak valid.").await;
        return;
    };
    let Some(usd) = val.get("USD").and_then(|v| v.as_f64()) else {
        ctx.reply_html(format!("⚠️ Coin <code>{sym}</code> tidak ditemukan."))
            .await;
        return;
    };
    let idr = val.get("IDR").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let btc = val.get("BTC").and_then(|v| v.as_f64()).unwrap_or(0.0);

    ctx.reply_html(format!(
        "🪙 <b>Harga {sym} Saat Ini</b>\n\n\
         • <b>USD:</b> <code>${usd:.4}</code>\n\
         • <b>IDR:</b> <code>Rp {idr:.0}</code>\n\
         • <b>BTC:</b> <code>{btc:.8} BTC</code>"
    ))
    .await;
}

pub async fn cmd_crypto_conv(ctx: &CommandContext<'_>) {
    if ctx.cmd.args.len() < 3 {
        ctx.reply_html("Usage: <code>.conv 2 btc eth</code> atau <code>.conv 100 usdt idr</code>")
            .await;
        return;
    }
    let Ok(amount) = ctx.cmd.args[0].parse::<f64>() else {
        ctx.reply_html("⚠️ Jumlah harus berupa angka.").await;
        return;
    };
    let from = ctx.cmd.args[1].to_ascii_uppercase();
    let to = ctx.cmd.args[2].to_ascii_uppercase();

    let http = ctx.mgr.http();
    let Ok(resp) = http
        .get("https://min-api.cryptocompare.com/data/price")
        .query(&[("fsym", from.as_str()), ("tsyms", to.as_str())])
        .timeout(Duration::from_secs(10))
        .send()
        .await
    else {
        ctx.reply_html("❌ Gagal menghubungi layanan konversi.").await;
        return;
    };
    let Ok(val) = resp.json::<Value>().await else {
        ctx.reply_html("❌ Respons tidak valid.").await;
        return;
    };
    let Some(rate) = val.get(&to).and_then(|v| v.as_f64()) else {
        ctx.reply_html("⚠️ Pasangan mata uang tidak ditemukan.").await;
        return;
    };
    let total = amount * rate;
    ctx.reply_html(format!(
        "💱 <b>Konversi Crypto</b>\n<code>{amount} {from}</code> = <b><code>{total:.6} {to}</code></b>"
    ))
    .await;
}

// ==================== JADWAL ADZAN (ALADHAN HTTPS API) ====================

pub async fn cmd_adzan(ctx: &CommandContext<'_>) {
    if ctx.cmd.args_raw.is_empty() {
        ctx.reply_html("Usage: <code>.adzan Jakarta</code>").await;
        return;
    }
    let city = ctx.cmd.args_raw.trim();
    let http = ctx.mgr.http();
    let Ok(resp) = http
        .get("https://api.aladhan.com/v1/timingsByCity")
        .query(&[("city", city), ("country", "Indonesia"), ("method", "20")])
        .timeout(Duration::from_secs(10))
        .send()
        .await
    else {
        ctx.reply_html("❌ Gagal menghubungi API jadwal shalat.").await;
        return;
    };
    let Ok(val) = resp.json::<Value>().await else {
        ctx.reply_html("❌ Respons jadwal shalat tidak valid.").await;
        return;
    };
    let safe_city = escape_html(city);
    let Some(t) = val.pointer("/data/timings") else {
        ctx.reply_html(format!("⚠️ Kota <code>{safe_city}</code> tidak ditemukan."))
            .await;
        return;
    };
    let date = val
        .pointer("/data/date/readable")
        .and_then(|v| v.as_str())
        .unwrap_or("-");
    let g = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("-");

    ctx.reply_html(format!(
        "🕌 <b>Jadwal Shalat — {safe_city}</b>\n\
         📅 <code>{date}</code>\n\n\
         • <b>Subuh:</b> <code>{}</code>\n\
         • <b>Terbit:</b> <code>{}</code>\n\
         • <b>Zuhur:</b> <code>{}</code>\n\
         • <b>Ashar:</b> <code>{}</code>\n\
         • <b>Maghrib:</b> <code>{}</code>\n\
         • <b>Isya:</b> <code>{}</code>",
        g("Fajr"),
        g("Sunrise"),
        g("Dhuhr"),
        g("Asr"),
        g("Maghrib"),
        g("Isha")
    ))
    .await;
}

// ==================== IMAGE/MEDIA & TEXT TO LINK (.tgm) ====================

async fn publish_text_to_public_link(
    http: &reqwest::Client,
    text: &str,
    short_name: &str,
    author_name: &str,
    title: &str,
) -> Option<(String, &'static str)> {
    // 1. Telegraph Instant Page (still works for text articles)
    if let Ok(acc_res) = http
        .post("https://api.telegra.ph/createAccount")
        .form(&[("short_name", short_name), ("author_name", author_name)])
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        if let Some(access_token) = acc_res
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| {
                v.pointer("/result/access_token")
                    .and_then(|s| s.as_str())
                    .map(String::from)
            })
        {
            let content_json = serde_json::json!([{"tag": "p", "children": [text]}]).to_string();
            if let Ok(page_res) = http
                .post("https://api.telegra.ph/createPage")
                .form(&[
                    ("access_token", access_token.as_str()),
                    ("title", title),
                    ("content", content_json.as_str()),
                    ("return_content", "false"),
                ])
                .timeout(Duration::from_secs(10))
                .send()
                .await
            {
                if let Ok(v) = page_res.json::<Value>().await {
                    if let Some(url) = v
                        .pointer("/result/url")
                        .and_then(|u| u.as_str())
                        .filter(|u| u.starts_with("http"))
                    {
                        return Some((url.to_string(), "Telegraph"));
                    }
                }
            }
        }
    }

    // 2. Fallback: paste.rs (instant permanent text paste)
    if let Ok(resp) = http
        .post("https://paste.rs/")
        .body(text.to_string())
        .timeout(Duration::from_secs(12))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(url) = resp.text().await {
                let clean = url.trim();
                if clean.starts_with("http://") || clean.starts_with("https://") {
                    return Some((clean.to_string(), "Paste.rs"));
                }
            }
        }
    }

    // 3. Fallback: dpaste.org
    if let Ok(resp) = http
        .post("https://dpaste.org/api/")
        .form(&[("content", text), ("format", "url")])
        .timeout(Duration::from_secs(12))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(url) = resp.text().await {
                let clean = url.trim();
                if clean.starts_with("http://") || clean.starts_with("https://") {
                    return Some((clean.to_string(), "dpaste"));
                }
            }
        }
    }

    None
}

pub async fn cmd_telegraph(ctx: &CommandContext<'_>) {
    let replied = ctx.msg.get_reply().await.ok().flatten();

    // 1. Media / Image to Direct Link (Catbox -> Qu.ax -> Litterbox -> Tmpfiles cascade!)
    if let Some(ref rep) = replied {
        if rep.media().is_some() {
            crate::plugins::media_edit::upload_message_media_to_link(ctx, rep).await;
            return;
        }
    }
    if ctx.msg.media().is_some() {
        crate::plugins::media_edit::upload_message_media_to_link(ctx, ctx.msg).await;
        return;
    }

    // 2. Text to Public Page Link (Telegraph -> Paste.rs -> dpaste cascade!)
    let text = if let Some(rep) = replied {
        rep.text().trim().to_string()
    } else if !ctx.cmd.args_raw.trim().is_empty() {
        ctx.cmd.args_raw.trim().to_string()
    } else {
        ctx.reply_html(
            "Usage: balas ke <b>foto/video/stiker/file</b> atau <b>teks</b> lalu ketik <code>.tgm</code>.",
        )
        .await;
        return;
    };

    if text.is_empty() {
        ctx.reply_html(
            "Usage: balas ke <b>foto/video/stiker/file</b> atau <b>teks</b> lalu ketik <code>.tgm</code>.",
        )
        .await;
        return;
    }

    let chat = ctx.current_peer_ref().await;
    let status = if let Some(peer) = chat {
        ctx.client
            .send_message(
                peer,
                InputMessage::new()
                    .html("🌐 <code>Mengunggah teks ke link publik...</code>")
                    .reply_to(Some(ctx.msg.id())),
            )
            .await
            .ok()
    } else {
        ctx.msg
            .reply(InputMessage::new().html("🌐 <code>Mengunggah teks ke link publik...</code>"))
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

    if let Some((url, host)) = publish_text_to_public_link(
        ctx.mgr.http(),
        &text,
        "riav2",
        "Riaa Userbot v2",
        "Riaa Userbot Note",
    )
    .await
    {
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
        return;
    }

    edit_or_reply("❌ Gagal mengunggah teks ke server publik. Coba lagi sebentar.".to_string()).await;
}

// ==================== AI ASSISTANT (.ai / .ask / .openai) ====================

pub async fn cmd_ai(ctx: &CommandContext<'_>) {
    if !ctx.require_api_quota().await {
        return;
    }
    let prompt = if !ctx.cmd.args_raw.is_empty() {
        ctx.cmd.args_raw.clone()
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text().to_string()
    } else {
        ctx.reply_html("Usage: <code>.ai jelaskan cara kerja Rust</code>")
            .await;
        return;
    };

    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("🤖 <code>Thinking...</code>"))
        .await
    else {
        return;
    };

    let http = ctx.mgr.http();

    // 1. Prefer official OpenAI API if OPENAI_API_KEY is configured
    if let Ok(api_key) = std::env::var("OPENAI_API_KEY") {
        if !api_key.trim().is_empty() {
            let model = std::env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-4o-mini".into());
            let base = std::env::var("OPENAI_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".into());
            let url = format!("{}/chat/completions", base.trim_end_matches('/'));
            let res = http
                .post(&url)
                .bearer_auth(api_key.trim())
                .json(&serde_json::json!({
                    "model": model,
                    "messages": [{"role": "user", "content": prompt}]
                }))
                .timeout(Duration::from_secs(30))
                .send()
                .await;
            if let Ok(r) = res {
                if let Ok(v) = r.json::<Value>().await {
                    if let Some(ans) = v
                        .pointer("/choices/0/message/content")
                        .and_then(|s| s.as_str())
                    {
                        edit_or_chunk_plain(&status, ctx.client, chat, None, ans).await;
                        return;
                    }
                }
            }
        }
    }

    // 2. Optional Naze AI API if NAZE_API_KEY is set
    if let Ok(naze_key) = std::env::var("NAZE_API_KEY") {
        if !naze_key.trim().is_empty() {
            if let Ok(r) = http
                .get("https://api.naze.biz.id/ai/chat2")
                .query(&[("query", prompt.as_str()), ("apikey", naze_key.trim())])
                .timeout(Duration::from_secs(20))
                .send()
                .await
            {
                if let Ok(v) = r.json::<Value>().await {
                    if let Some(ans) = v
                        .get("result")
                        .and_then(|r| r.as_str().or_else(|| r.get("text").and_then(|t| t.as_str())))
                    {
                        edit_or_chunk_plain(&status, ctx.client, chat, None, ans).await;
                        return;
                    }
                }
            }
        }
    }

    // 3. Zero-config public Pollinations text fallback
    if let Ok(r) = http
        .post("https://text.pollinations.ai/")
        .json(&serde_json::json!({
            "messages": [{"role": "user", "content": prompt}],
            "model": "openai"
        }))
        .timeout(Duration::from_secs(25))
        .send()
        .await
    {
        if r.status().is_success() {
            if let Ok(ans) = r.text().await {
                if !ans.trim().is_empty() {
                    edit_or_chunk_plain(&status, ctx.client, chat, None, ans.trim()).await;
                    return;
                }
            }
        }
    }

    let _ = status
        .edit(InputMessage::new().html(
            "❌ Semua endpoint AI gagal merespons. Setel <code>OPENAI_API_KEY</code> atau <code>NAZE_API_KEY</code> di <code>.env</code>.",
        ))
        .await;
}

// ==================== SPAMBOT (.limit) & SANGMATA (.sg) ====================

pub async fn cmd_limit(ctx: &CommandContext<'_>) {
    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("🔍 <code>Mengecek status limit ke @SpamBot...</code>"))
        .await
    else {
        return;
    };

    let Ok(Some(bot_peer)) = ctx.client.resolve_username("SpamBot").await else {
        let _ = status.edit(InputMessage::new().html("❌ Tidak dapat menemukan @SpamBot.")).await;
        return;
    };
    let Ok(Some(bot_ref)) = bot_peer.to_ref().await else {
        let _ = status.edit(InputMessage::new().html("❌ Tidak dapat membuka dialog @SpamBot.")).await;
        return;
    };

    let sent_id = ctx
        .client
        .send_message(bot_ref, InputMessage::new().text("/start"))
        .await
        .map(|m| m.id())
        .unwrap_or(0);

    // Poll up to 6s specifically for a fresh incoming reply (`!outgoing && id > sent_id`)
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(750)).await;
        let mut msgs = ctx.client.iter_messages(bot_ref).limit(4);
        while let Ok(Some(reply_msg)) = msgs.next().await {
            if !reply_msg.outgoing() && reply_msg.id() > sent_id && !reply_msg.text().is_empty() {
                let _ = status
                    .edit(InputMessage::new().html(format!(
                        "🛡️ <b>Status @SpamBot:</b>\n\n{}",
                        escape_html(reply_msg.text())
                    )))
                    .await;
                return;
            }
        }
    }
    let _ = status
        .edit(InputMessage::new().html("⚠️ Tidak ada respons baru dari @SpamBot (timeout)."))
        .await;
}

pub async fn cmd_sangmata(ctx: &CommandContext<'_>) {
    let target_uid = if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.sender_id().map(|p| p.bare_id_unchecked().to_string())
    } else if let Some(arg) = ctx.cmd.args.first() {
        if arg.parse::<i64>().is_ok() {
            Some(arg.clone())
        } else {
            ctx.client
                .resolve_username(arg.trim_start_matches('@'))
                .await
                .ok()
                .flatten()
                .map(|p| p.id().bare_id_unchecked().to_string())
        }
    } else {
        None
    };

    let Some(uid_str) = target_uid else {
        ctx.reply_html("Usage: balas ke pesan user atau <code>.sg &lt;user_id/@username&gt;</code>")
            .await;
        return;
    };

    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("🔎 <code>Mencari riwayat nama di SangMata...</code>"))
        .await
    else {
        return;
    };

    let mut bot_ref_opt = None;
    for uname in ["SangMata_beta_bot", "SangMataInfo_bot"] {
        if let Ok(Some(peer)) = ctx.client.resolve_username(uname).await {
            if let Ok(Some(pref)) = peer.to_ref().await {
                bot_ref_opt = Some(pref);
                break;
            }
        }
    }
    let Some(bot_ref) = bot_ref_opt else {
        let _ = status
            .edit(InputMessage::new().html("❌ Tidak dapat menghubungi bot SangMata."))
            .await;
        return;
    };

    let sent_id = ctx
        .client
        .send_message(bot_ref, InputMessage::new().text(&uid_str))
        .await
        .map(|m| m.id())
        .unwrap_or(0);

    // Poll up to 8s specifically for fresh replies (`id > sent_id`) so stale history is NEVER returned!
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut msgs = ctx.client.iter_messages(bot_ref).limit(5);
        while let Ok(Some(m)) = msgs.next().await {
            if !m.outgoing() && m.id() > sent_id && !m.text().is_empty() {
                let _ = status.edit(InputMessage::new().text(m.text())).await;
                return;
            }
        }
    }
    let _ = status
        .edit(InputMessage::new().html("ℹ️ Tidak ada catatan riwayat nama baru untuk user ini."))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_safe_math_expressions() {
        assert!((eval_math_expr("2 + 3 * 4").unwrap() - 14.0).abs() < 1e-9);
        assert!((eval_math_expr("(2 + 3) * 4").unwrap() - 20.0).abs() < 1e-9);
        assert!((eval_math_expr("2 ^ 10").unwrap() - 1024.0).abs() < 1e-9);
        assert!((eval_math_expr("-5 + 12.5").unwrap() - 7.5).abs() < 1e-9);
        assert!(eval_math_expr("10 / 0").is_err());
        assert!(eval_math_expr("std::process::exit(1)").is_err());
    }

    #[test]
    fn converts_unicode_fonts() {
        let sc = to_smallcaps("Cilik v2");
        assert!(sc.contains("ᴄɪʟɪᴋ"));
        let bold = map_unicode_font("AB1", 0x1D400, 0x1D41A, Some(0x1D7CE));
        assert_eq!(bold, "𝐀𝐁𝟏");
    }

    #[test]
    fn parses_relative_and_repeating_reminders() {
        let now = Utc::now();
        let (times, _) = parse_reminder_schedule("5mx3", now).unwrap();
        assert_eq!(times.len(), 3);
        assert_eq!((times[0] - now).num_seconds(), 300);
        assert_eq!((times[2] - now).num_seconds(), 900);

        let (clock, _) = parse_reminder_schedule("23:30", now).unwrap();
        assert_eq!(clock.len(), 1);
        assert!(clock[0] > now);
    }
}

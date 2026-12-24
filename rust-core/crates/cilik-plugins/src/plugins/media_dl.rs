use crate::plugins::{escape_html, CommandContext};
use grammers_client::media::Attribute;
use grammers_client::message::InputMessage;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const MAX_VIDEO_DL_BYTES: usize = 150 * 1024 * 1024; // 150 MiB
const MAX_IMAGE_DL_BYTES: usize = 25 * 1024 * 1024; // 25 MiB
const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
const ANDROID_VR_UA: &str = "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";
const IOS_YT_UA: &str = "com.google.ios.youtube/19.45.4 (iPhone16,2; U; CPU iOS 18_1_0 like Mac OS X;)";

#[derive(Debug, Clone)]
pub struct ImageSearchItem {
    /// Guaranteed Telegram-compatible JPEG URL (`image/jpeg`, <= 5MB, CDN-backed) for inline `photo_url`.
    pub photo_url: String,
    /// Fast JPEG thumbnail URL for inline `thumbnail_url`.
    pub thumb_url: String,
    /// Original full-res source URL (used first by `.pic`, falling back to `photo_url`).
    pub full_url: String,
}

#[derive(Debug, Clone)]
pub struct YouTubeSearchItem {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub duration: String,
    pub thumbnail: String,
}

#[derive(Debug, Clone)]
pub struct YouTubeStreamInfo {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub duration_secs: u64,
    pub thumbnail: String,
    pub video_url: Option<String>,
    pub audio_url: Option<String>,
    pub user_agent: String,
}

/// Extract an 11-character YouTube video ID from any standard YouTube URL format.
pub fn extract_youtube_video_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.len() == 11
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None; // Plain 11-char word should still be treated as search query, not ID
    }
    let low = trimmed.to_ascii_lowercase();
    if !low.contains("youtube.com") && !low.contains("youtu.be") {
        return None;
    }

    let take_id = |s: &str| -> Option<String> {
        let id: String = s
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if id.len() == 11 {
            Some(id)
        } else {
            None
        }
    };

    for marker in ["v=", "youtu.be/", "/shorts/", "/live/", "/embed/"] {
        if let Some(pos) = low.find(marker) {
            let after = &trimmed[pos + marker.len()..];
            if let Some(id) = take_id(after) {
                return Some(id);
            }
        }
    }
    None
}

/// Parse high-res direct image URLs (`murl`) from Bing Images search HTML.
pub fn extract_bing_image_urls(html: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for (prefix, end_delim) in [
        ("murl&quot;:&quot;", "&quot;"),
        ("\"murl\":\"", "\""),
    ] {
        let mut rest = html;
        while let Some(pos) = rest.find(prefix) {
            let after = &rest[pos + prefix.len()..];
            let Some(end) = after.find(end_delim) else {
                break;
            };
            let raw = after[..end]
                .replace("&amp;", "&")
                .replace("\\/", "/")
                .replace("\\u0026", "&");
            let low = raw.to_ascii_lowercase();
            let valid = raw.starts_with("https://")
                && raw.len() <= 450
                && !low.contains(".svg")
                && !low.contains(".gif")
                && !low.contains("data:image")
                && (low.contains(".jpg")
                    || low.contains(".jpeg")
                    || low.contains(".png")
                    || low.contains(".webp")
                    || low.contains("pinimg.com")
                    || low.contains("bing.net")
                    || low.contains("unsplash.com"));
            if valid && !out.contains(&raw) {
                out.push(raw);
                if out.len() >= limit {
                    return out;
                }
            }
            rest = &after[end + end_delim.len()..];
        }
    }
    out
}

/// Upgrade a Bing thumbnail URL (`https://ts1.mm.bing.net/th?id=OIP...&pid=15.1`) to HD JPEG (`w=1080`).
pub fn upgrade_bing_turl_hd(turl: &str) -> String {
    let base = turl.split("&pid=").next().unwrap_or(turl);
    let base = base.split("&w=").next().unwrap_or(base);
    if base.contains('?') {
        format!("{base}&w=1080&h=1080&rs=1&pid=ImgDetMain")
    } else {
        format!("{base}?w=1080&h=1080&rs=1&pid=ImgDetMain")
    }
}

/// Extract guaranteed-JPEG `(photo_url, thumb_url, full_url)` items from Bing Images HTML.
pub fn extract_bing_image_items(html: &str, limit: usize) -> Vec<ImageSearchItem> {
    let mut out = Vec::new();
    let mut seen_thumbs = Vec::new();

    for (t_prefix, end_delim) in [
        ("turl&quot;:&quot;", "&quot;"),
        ("\"turl\":\"", "\""),
    ] {
        let mut rest = html;
        while let Some(pos) = rest.find(t_prefix) {
            // Check slightly before `turl` for the paired `murl` in the same Bing JSON card
            let lookback_start = pos.saturating_sub(600);
            let before = &rest[lookback_start..pos];
            let paired_murl = ["murl&quot;:&quot;", "\"murl\":\""]
                .iter()
                .find_map(|mp| {
                    let idx = before.rfind(mp)?;
                    let slice = &before[idx + mp.len()..];
                    let end = slice.find(end_delim)?;
                    let u = slice[..end]
                        .replace("&amp;", "&")
                        .replace("\\/", "/")
                        .replace("\\u0026", "&");
                    if u.starts_with("https://") && u.len() <= 450 {
                        Some(u)
                    } else {
                        None
                    }
                });

            let after = &rest[pos + t_prefix.len()..];
            let Some(end) = after.find(end_delim) else {
                break;
            };
            let turl = after[..end]
                .replace("&amp;", "&")
                .replace("\\/", "/")
                .replace("\\u0026", "&");
            if turl.starts_with("https://")
                && turl.contains("bing.net/th")
                && !seen_thumbs.iter().any(|s| s == &turl)
            {
                seen_thumbs.push(turl.clone());
                let hd_url = upgrade_bing_turl_hd(&turl);
                let full_url = paired_murl.unwrap_or_else(|| hd_url.clone());
                out.push(ImageSearchItem {
                    photo_url: hd_url,
                    thumb_url: turl,
                    full_url,
                });
                if out.len() >= limit {
                    return out;
                }
            }
            rest = &after[end + end_delim.len()..];
        }
    }

    // Fallback: if Bing HTML only returned `murl` without `turl`, keep strict JPEG URLs
    if out.is_empty() {
        for murl in extract_bing_image_urls(html, limit) {
            let low = murl.to_ascii_lowercase();
            if low.contains(".jpg") || low.contains(".jpeg") || low.contains("pinimg.com") {
                out.push(ImageSearchItem {
                    photo_url: murl.clone(),
                    thumb_url: murl.clone(),
                    full_url: murl,
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
    }
    out
}

/// Search images returning guaranteed Telegram-compatible JPEG URLs + thumbnails.
/// Waterfall: Bing Images Async (HD Bing CDN JPEG) → Bing Search HTML → Openverse JSON API → Wikimedia Commons.
pub async fn search_image_items(
    http: &reqwest::Client,
    query: &str,
    limit: usize,
) -> Vec<ImageSearchItem> {
    let clean_q = query.trim();
    if clean_q.is_empty() {
        return Vec::new();
    }

    // 1. Primary: Bing Images Async (lightweight, fast, includes Microsoft Edge CDN JPEG `turl`)
    for (url, params) in [
        (
            "https://www.bing.com/images/async",
            vec![("q", clean_q), ("first", "1"), ("count", "30"), ("mmasync", "1")],
        ),
        (
            "https://www.bing.com/images/search",
            vec![("q", clean_q), ("form", "HDRSC2"), ("first", "1")],
        ),
    ] {
        if let Ok(resp) = http
            .get(url)
            .query(&params)
            .header("User-Agent", CHROME_UA)
            .header("Accept-Language", "en-US,en;q=0.9,id;q=0.8")
            .timeout(Duration::from_secs(12))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(html) = resp.text().await {
                    let items = extract_bing_image_items(&html, limit);
                    if !items.is_empty() {
                        return items;
                    }
                }
            }
        }
    }

    // 2. Fallback: Openverse Official Public JSON API (never blocks datacenter VPS IPs!)
    if let Ok(resp) = http
        .get("https://api.openverse.org/v1/images/")
        .query(&[("q", clean_q), ("page_size", "20")])
        .header("User-Agent", "RiaaUserbot/2.0 (https://t.me/riaa_userbot)")
        .timeout(Duration::from_secs(12))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                let mut out = Vec::new();
                if let Some(arr) = val.get("results").and_then(|v| v.as_array()) {
                    for item in arr {
                        let Some(img) = item.get("url").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let low = img.to_ascii_lowercase();
                        if !img.starts_with("https://")
                            || (!low.ends_with(".jpg") && !low.ends_with(".jpeg"))
                        {
                            continue;
                        }
                        let thumb = item
                            .get("thumbnail")
                            .and_then(|v| v.as_str())
                            .filter(|s| s.starts_with("https://"))
                            .unwrap_or(img);
                        out.push(ImageSearchItem {
                            photo_url: img.to_string(),
                            thumb_url: thumb.to_string(),
                            full_url: img.to_string(),
                        });
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        }
    }

    // 3. Fallback: Wikimedia Commons API (free, zero API key)
    if let Ok(resp) = http
        .get("https://commons.wikimedia.org/w/api.php")
        .query(&[
            ("action", "query"),
            ("generator", "search"),
            ("gsrsearch", clean_q),
            ("gsrnamespace", "6"),
            ("gsrlimit", "15"),
            ("prop", "imageinfo"),
            ("iiprop", "url"),
            ("format", "json"),
        ])
        .header("User-Agent", "RiaaUserbot/2.0 (https://t.me/riaa_userbot)")
        .timeout(Duration::from_secs(12))
        .send()
        .await
    {
        if let Ok(val) = resp.json::<Value>().await {
            let mut out = Vec::new();
            if let Some(pages) = val.pointer("/query/pages").and_then(|v| v.as_object()) {
                for page in pages.values() {
                    if let Some(u) = page.pointer("/imageinfo/0/url").and_then(|v| v.as_str()) {
                        let low = u.to_ascii_lowercase();
                        if u.starts_with("https://")
                            && (low.ends_with(".jpg") || low.ends_with(".jpeg"))
                        {
                            out.push(ImageSearchItem {
                                photo_url: u.to_string(),
                                thumb_url: u.to_string(),
                                full_url: u.to_string(),
                            });
                            if out.len() >= limit {
                                break;
                            }
                        }
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }

    Vec::new()
}

/// Search images directly via Bing Images (zero API key!) with Openverse & Wikimedia Commons fallback.
pub async fn search_images(http: &reqwest::Client, query: &str, limit: usize) -> Vec<String> {
    search_image_items(http, query, limit)
        .await
        .into_iter()
        .map(|it| it.full_url)
        .collect()
}

/// Extract balanced JSON object `{...}` starting at the first `{` of `slice`.
fn extract_balanced_json_object(slice: &str) -> Option<&str> {
    if !slice.starts_with('{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in slice.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&slice[..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Parse `videoRenderer` entries directly from YouTube search HTML (`ytInitialData`).
pub fn parse_youtube_search_html(html: &str, limit: usize) -> Vec<YouTubeSearchItem> {
    const MARKER: &str = "\"videoRenderer\":";
    let mut out = Vec::new();
    let mut seen = Vec::new();
    let mut rest = html;

    while let Some(pos) = rest.find(MARKER) {
        let after = &rest[pos + MARKER.len()..];
        if let Some(obj_str) = extract_balanced_json_object(after) {
            if let Ok(v) = serde_json::from_str::<Value>(obj_str) {
                if let Some(vid_id) = v.get("videoId").and_then(|x| x.as_str()) {
                    if vid_id.len() == 11 && !seen.iter().any(|s| s == vid_id) {
                        seen.push(vid_id.to_string());
                        let title = v
                            .pointer("/title/runs/0/text")
                            .or_else(|| v.pointer("/title/simpleText"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("YouTube Video")
                            .to_string();
                        let channel = v
                            .pointer("/ownerText/runs/0/text")
                            .or_else(|| v.pointer("/longBylineText/runs/0/text"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("YouTube")
                            .to_string();
                        let duration = v
                            .pointer("/lengthText/simpleText")
                            .and_then(|x| x.as_str())
                            .unwrap_or("LIVE")
                            .to_string();
                        let thumbnail = format!("https://i.ytimg.com/vi/{vid_id}/hqdefault.jpg");
                        out.push(YouTubeSearchItem {
                            video_id: vid_id.to_string(),
                            title,
                            channel,
                            duration,
                            thumbnail,
                        });
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
            }
            rest = &after[obj_str.len()..];
        } else {
            rest = after;
        }
    }
    out
}

/// Search YouTube directly (supports both direct YouTube links and free-text search queries; zero API key!).
pub async fn search_youtube(
    http: &reqwest::Client,
    query: &str,
    limit: usize,
) -> Vec<YouTubeSearchItem> {
    let clean = query.trim();
    if clean.is_empty() {
        return Vec::new();
    }

    // 1. Direct YouTube URL → resolve metadata cleanly via oEmbed (instant!)
    if let Some(vid_id) = extract_youtube_video_id(clean) {
        let watch_url = format!("https://www.youtube.com/watch?v={vid_id}");
        let mut title = format!("YouTube Video ({vid_id})");
        let mut channel = "YouTube".to_string();
        let mut duration = String::new();
        if let Ok(resp) = http
            .get("https://www.youtube.com/oembed")
            .query(&[("url", watch_url.as_str()), ("format", "json")])
            .header("User-Agent", CHROME_UA)
            .timeout(Duration::from_secs(10))
            .send()
            .await
        {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(t) = val.get("title").and_then(|v| v.as_str()) {
                    title = t.to_string();
                }
                if let Some(a) = val.get("author_name").and_then(|v| v.as_str()) {
                    channel = a.to_string();
                }
            }
        }
        if let Ok(info) = resolve_youtube_streams(http, &vid_id).await {
            if !info.title.is_empty() {
                title = info.title;
            }
            if !info.channel.is_empty() {
                channel = info.channel;
            }
            if info.duration_secs > 0 {
                let mins = info.duration_secs / 60;
                let secs = info.duration_secs % 60;
                duration = format!("{mins}:{secs:02}");
            }
        }
        return vec![YouTubeSearchItem {
            thumbnail: format!("https://i.ytimg.com/vi/{vid_id}/hqdefault.jpg"),
            video_id: vid_id,
            title,
            channel,
            duration: if duration.is_empty() { "-".to_string() } else { duration },
        }];
    }

    // 2. Keyword search via direct YouTube HTML results
    if let Ok(resp) = http
        .get("https://www.youtube.com/results")
        .query(&[("search_query", clean)])
        .header("User-Agent", CHROME_UA)
        .header("Accept-Language", "en-US,en;q=0.9")
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(html) = resp.text().await {
                return parse_youtube_search_html(&html, limit);
            }
        }
    }

    Vec::new()
}

/// Resolve downloadable video/audio streams for a YouTube `video_id`.
/// VPS-proof 3-tier HTTP waterfall:
/// 1. Open-source Piped Proxy APIs (proxied MP4/audio — bypasses VPS datacenter YouTube bot-check!)
/// 2. Dynamic public Invidious instances (`api.invidious.io/instances.json?sort_by=health`)
/// 3. Direct YouTube InnerTube (`ANDROID_VR` → `IOS`)
pub async fn resolve_youtube_streams(
    http: &reqwest::Client,
    video_id: &str,
) -> anyhow::Result<YouTubeStreamInfo> {
    // Tier 1: Piped Proxy APIs (returns proxied streams downloadable from ANY VPS datacenter IP!)
    let mut piped_bases: Vec<String> = Vec::new();
    if let Ok(custom) = std::env::var("PIPED_API_URL") {
        let c = custom.trim().trim_end_matches('/').to_string();
        if !c.is_empty() {
            piped_bases.push(c);
        }
    }
    for base in [
        "https://api.piped.private.coffee",
        "https://pipedapi.reallyaweso.me",
        "https://pipedapi.kavin.rocks",
    ] {
        piped_bases.push(base.to_string());
    }

    for base in piped_bases {
        let Ok(resp) = http
            .get(format!("{base}/streams/{video_id}"))
            .header("User-Agent", CHROME_UA)
            .timeout(Duration::from_secs(12))
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(val) = resp.json::<Value>().await else {
            continue;
        };
        if val.get("error").is_some() {
            continue;
        }
        let title = val
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("YouTube Video")
            .to_string();
        let channel = val
            .get("uploader")
            .and_then(|v| v.as_str())
            .unwrap_or("YouTube")
            .to_string();
        let duration_secs = val.get("duration").and_then(|v| v.as_u64()).unwrap_or(0);
        let thumbnail = val
            .get("thumbnailUrl")
            .and_then(|v| v.as_str())
            .filter(|s| s.starts_with("http"))
            .map(String::from)
            .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg"));

        // Prefer muxed `video/mp4` (`videoOnly == false`) <= 720p so Telegram plays audio+video cleanly
        let mut best_video: Option<(u64, String)> = None;
        if let Some(streams) = val.get("videoStreams").and_then(|v| v.as_array()) {
            for s in streams {
                let video_only = s.get("videoOnly").and_then(|v| v.as_bool()).unwrap_or(true);
                if video_only {
                    continue;
                }
                let mime = s
                    .get("mimeType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !mime.contains("video/mp4") {
                    continue;
                }
                let Some(url) = s.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !url.starts_with("http") {
                    continue;
                }
                let height = s.get("height").and_then(|v| v.as_u64()).unwrap_or(360);
                // Prefer <= 720p and prefer Piped proxy over LBRY if equal
                let proxy_bonus = if url.contains("proxy") || url.contains("googlevideo") {
                    10_000
                } else {
                    0
                };
                let score = proxy_bonus + height.min(720);
                if best_video.as_ref().map(|(b, _)| score > *b).unwrap_or(true) {
                    best_video = Some((score, url.to_string()));
                }
            }
        }

        let mut best_audio: Option<(u64, String)> = None;
        if let Some(streams) = val.get("audioStreams").and_then(|v| v.as_array()) {
            for s in streams {
                let Some(url) = s.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !url.starts_with("http") {
                    continue;
                }
                let mime = s
                    .get("mimeType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let mp4_bonus = if mime.contains("mp4") || mime.contains("m4a") {
                    1_000_000
                } else {
                    0
                };
                let br = s.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0);
                let score = mp4_bonus + br;
                if best_audio.as_ref().map(|(b, _)| score > *b).unwrap_or(true) {
                    best_audio = Some((score, url.to_string()));
                }
            }
        }

        if best_video.is_some() || best_audio.is_some() {
            return Ok(YouTubeStreamInfo {
                video_id: video_id.to_string(),
                title,
                channel,
                duration_secs,
                thumbnail,
                video_url: best_video.map(|(_, u)| u),
                audio_url: best_audio.map(|(_, u)| u),
                user_agent: CHROME_UA.to_string(),
            });
        }
    }

    // Tier 2: Dynamic Invidious public API instances (auto-discovered by health)
    if let Ok(resp) = http
        .get("https://api.invidious.io/instances.json?sort_by=health")
        .header("User-Agent", CHROME_UA)
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        if let Ok(list) = resp.json::<Value>().await {
            if let Some(arr) = list.as_array() {
                let mut inv_bases = Vec::new();
                for entry in arr {
                    if let Some(pair) = entry.as_array() {
                        if let Some(meta) = pair.get(1) {
                            let api_ok = meta.get("api").and_then(|v| v.as_bool()).unwrap_or(false);
                            if api_ok {
                                if let Some(uri) = meta.get("uri").and_then(|v| v.as_str()) {
                                    if uri.starts_with("https://") {
                                        inv_bases.push(uri.trim_end_matches('/').to_string());
                                        if inv_bases.len() >= 3 {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                for base in inv_bases {
                    let Ok(vresp) = http
                        .get(format!("{base}/api/v1/videos/{video_id}?local=true"))
                        .header("User-Agent", CHROME_UA)
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await
                    else {
                        continue;
                    };
                    if !vresp.status().is_success() {
                        continue;
                    }
                    let Ok(val) = vresp.json::<Value>().await else {
                        continue;
                    };
                    let title = val
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("YouTube Video")
                        .to_string();
                    let channel = val
                        .get("author")
                        .and_then(|v| v.as_str())
                        .unwrap_or("YouTube")
                        .to_string();
                    let duration_secs = val
                        .get("lengthSeconds")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let thumbnail = format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg");

                    let mut best_vid: Option<String> = None;
                    if let Some(fmts) = val.get("formatStreams").and_then(|v| v.as_array()) {
                        for f in fmts {
                            let container = f.get("container").and_then(|v| v.as_str()).unwrap_or("");
                            if container == "mp4" {
                                if let Some(u) = f.get("url").and_then(|v| v.as_str()) {
                                    let resolved = if u.starts_with('/') {
                                        format!("{base}{u}")
                                    } else {
                                        u.to_string()
                                    };
                                    best_vid = Some(resolved);
                                    break;
                                }
                            }
                        }
                    }
                    let mut best_aud: Option<String> = None;
                    if let Some(afmts) = val.get("adaptiveFormats").and_then(|v| v.as_array()) {
                        for f in afmts {
                            let mime = f.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            if mime.starts_with("audio/mp4") {
                                if let Some(u) = f.get("url").and_then(|v| v.as_str()) {
                                    let resolved = if u.starts_with('/') {
                                        format!("{base}{u}")
                                    } else {
                                        u.to_string()
                                    };
                                    best_aud = Some(resolved);
                                    break;
                                }
                            }
                        }
                    }
                    if best_vid.is_some() || best_aud.is_some() {
                        return Ok(YouTubeStreamInfo {
                            video_id: video_id.to_string(),
                            title,
                            channel,
                            duration_secs,
                            thumbnail,
                            video_url: best_vid,
                            audio_url: best_aud,
                            user_agent: CHROME_UA.to_string(),
                        });
                    }
                }
            }
        }
    }

    // Tier 3: Direct YouTube InnerTube (`ANDROID_VR` → `IOS`)
    let clients = [
        (
            ANDROID_VR_UA,
            serde_json::json!({
                "videoId": video_id,
                "context": {
                    "client": {
                        "clientName": "ANDROID_VR",
                        "clientVersion": "1.60.19",
                        "androidSdkVersion": 32,
                        "hl": "en",
                        "gl": "US"
                    }
                }
            }),
        ),
        (
            IOS_YT_UA,
            serde_json::json!({
                "videoId": video_id,
                "context": {
                    "client": {
                        "clientName": "IOS",
                        "clientVersion": "19.45.4",
                        "deviceMake": "Apple",
                        "deviceModel": "iPhone16,2",
                        "hl": "en",
                        "gl": "US"
                    }
                }
            }),
        ),
    ];

    let mut last_reason = String::from("Tidak dapat mengambil stream YouTube");
    for (ua, body) in clients {
        let Ok(resp) = http
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .header("User-Agent", ua)
            .header("Content-Type", "application/json")
            .json(&body)
            .timeout(Duration::from_secs(15))
            .send()
            .await
        else {
            continue;
        };
        let Ok(val) = resp.json::<Value>().await else {
            continue;
        };
        let status = val
            .pointer("/playabilityStatus/status")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if status != "OK" {
            if let Some(reason) = val.pointer("/playabilityStatus/reason").and_then(|v| v.as_str()) {
                last_reason = reason.to_string();
            }
            continue;
        }

        let title = val
            .pointer("/videoDetails/title")
            .and_then(|v| v.as_str())
            .unwrap_or("YouTube Video")
            .to_string();
        let channel = val
            .pointer("/videoDetails/author")
            .and_then(|v| v.as_str())
            .unwrap_or("YouTube")
            .to_string();
        let duration_secs = val
            .pointer("/videoDetails/lengthSeconds")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let thumbnail = format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg");

        let mut best_video: Option<(u64, String)> = None;
        if let Some(formats) = val.pointer("/streamingData/formats").and_then(|v| v.as_array()) {
            for f in formats {
                let Some(url) = f.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                let mime = f.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
                if !mime.contains("video/mp4") {
                    continue;
                }
                let score = f.get("height").and_then(|v| v.as_u64()).unwrap_or(360);
                if best_video.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                    best_video = Some((score, url.to_string()));
                }
            }
        }

        let mut best_audio: Option<(u64, String)> = None;
        if let Some(adaptive) = val
            .pointer("/streamingData/adaptiveFormats")
            .and_then(|v| v.as_array())
        {
            for f in adaptive {
                let Some(url) = f.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                let mime = f.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
                if !mime.starts_with("audio/mp4") && !mime.starts_with("audio/webm") {
                    continue;
                }
                let mp4_bonus = if mime.starts_with("audio/mp4") { 1_000_000 } else { 0 };
                let br = f.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0);
                let score = mp4_bonus + br;
                if best_audio.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                    best_audio = Some((score, url.to_string()));
                }
            }
        }

        if best_video.is_some() || best_audio.is_some() {
            return Ok(YouTubeStreamInfo {
                video_id: video_id.to_string(),
                title,
                channel,
                duration_secs,
                thumbnail,
                video_url: best_video.map(|(_, u)| u),
                audio_url: best_audio.map(|(_, u)| u),
                user_agent: ua.to_string(),
            });
        }
    }

    anyhow::bail!("{last_reason}")
}

fn find_local_cli(candidates: &[&str]) -> Option<String> {
    for c in candidates {
        if c.contains('/') || c.contains('\\') {
            if std::path::Path::new(c).exists() {
                return Some((*c).to_string());
            }
        } else {
            return Some((*c).to_string());
        }
    }
    None
}

fn find_yt_dlp_binary() -> Option<String> {
    find_local_cli(&[
        "/opt/cilik-v2/vc-sidecar/.venv/bin/yt-dlp",
        "/usr/local/bin/yt-dlp",
        "/usr/bin/yt-dlp",
        "yt-dlp",
    ])
}

fn find_gallery_dl_binary() -> Option<String> {
    find_local_cli(&[
        "/opt/cilik-v2/vc-sidecar/.venv/bin/gallery-dl",
        "/usr/local/bin/gallery-dl",
        "/usr/bin/gallery-dl",
        "gallery-dl",
    ])
}

fn find_cookies_file() -> Option<String> {
    for env_k in ["YT_COOKIES_FILE", "COOKIES_FILE"] {
        if let Ok(p) = std::env::var(env_k) {
            let trimmed = p.trim();
            if !trimmed.is_empty() && std::path::Path::new(trimmed).exists() {
                return Some(trimmed.to_string());
            }
        }
    }
    for default_p in ["/opt/cilik-v2/cookies.txt", "./cookies.txt"] {
        if std::path::Path::new(default_p).exists() {
            return Some(default_p.to_string());
        }
    }
    None
}

/// Download any supported URL via local `yt-dlp` into a temporary directory.
/// Supports 1,800+ platforms (YouTube, TikTok, Instagram, IG Stories, Facebook, Twitter/X, Reddit, Pinterest, SoundCloud, etc.).
pub async fn download_via_yt_dlp(
    url: &str,
    audio_only: bool,
    max_mb: usize,
) -> anyhow::Result<(tempfile::TempDir, Vec<std::path::PathBuf>)> {
    let bin = find_yt_dlp_binary().ok_or_else(|| anyhow::anyhow!("yt-dlp tidak tersedia"))?;
    let dir = tempfile::Builder::new().prefix("cilik_ytdlp_").tempdir()?;
    let out_tpl = dir
        .path()
        .join("%(title).60B.%(ext)s")
        .to_string_lossy()
        .to_string();

    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args([
        "--no-playlist",
        "--no-warnings",
        "--concurrent-fragments",
        "8",
        "--max-filesize",
        &format!("{max_mb}M"),
        "-o",
        &out_tpl,
    ]);
    if let Some(cookies) = find_cookies_file() {
        cmd.args(["--cookies", &cookies]);
    }
    if audio_only {
        cmd.args([
            "-x",
            "--audio-format",
            "mp3",
            "--audio-quality",
            "192K",
        ]);
    } else {
        cmd.args([
            "-f",
            "bv*[ext=mp4][height<=720]+ba[ext=m4a]/b[ext=mp4][height<=720]/b[ext=mp4]/b",
            "--merge-output-format",
            "mp4",
        ]);
    }
    cmd.arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let out = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("yt-dlp timeout (>120 detik)"))??;

    let mut files = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(dir.path()).await {
        while let Ok(Some(ent)) = rd.next_entry().await {
            let p = ent.path();
            if p.is_file() {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if !name.ends_with(".part") && !name.ends_with(".ytdl") {
                    files.push(p);
                }
            }
        }
    }
    if files.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first_err = stderr
            .lines()
            .find(|l| l.contains("ERROR:"))
            .unwrap_or("yt-dlp gagal mengunduh");
        anyhow::bail!("{}", first_err.trim());
    }
    files.sort();
    Ok((dir, files))
}

/// Download photo/video galleries via local `gallery-dl` (great for Instagram Posts/Carousels/Stories, Pinterest, Twitter!).
async fn download_via_gallery_dl(
    url: &str,
) -> anyhow::Result<(tempfile::TempDir, Vec<std::path::PathBuf>)> {
    let bin =
        find_gallery_dl_binary().ok_or_else(|| anyhow::anyhow!("gallery-dl tidak tersedia"))?;
    let dir = tempfile::Builder::new().prefix("cilik_gdl_").tempdir()?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args([
        "--no-mtime",
        "--range",
        "1-10",
        "-D",
        dir.path().to_str().unwrap_or("."),
    ]);
    if let Some(cookies) = find_cookies_file() {
        cmd.args(["--cookies", &cookies]);
    }
    cmd.arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let _ = tokio::time::timeout(Duration::from_secs(90), cmd.output()).await??;
    let mut files = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(dir.path()).await {
        while let Ok(Some(ent)) = rd.next_entry().await {
            let p = ent.path();
            if p.is_file() {
                files.push(p);
            }
        }
    }
    if files.is_empty() {
        anyhow::bail!("gallery-dl tidak menemukan media");
    }
    files.sort();
    Ok((dir, files))
}

/// Extract TikTok HD video, photo slideshow, or audio via TikWM public API (zero API key!).
async fn extract_tiktok_tikwm(http: &reqwest::Client, url: &str) -> ExtractedMedia {
    let mut out = ExtractedMedia::default();
    let Ok(resp) = http
        .get("https://www.tikwm.com/api/")
        .query(&[("url", url), ("hd", "1")])
        .header("User-Agent", CHROME_UA)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        return out;
    };
    let Ok(val) = resp.json::<Value>().await else {
        return out;
    };
    if val.get("code").and_then(|v| v.as_i64()) != Some(0) {
        return out;
    }
    let Some(data) = val.get("data") else {
        return out;
    };
    if let Some(t) = data.get("title").and_then(|v| v.as_str()) {
        out.title = t.to_string();
    }
    // TikTok Photo Slideshow (`images` array)
    if let Some(imgs) = data.get("images").and_then(|v| v.as_array()) {
        for img in imgs.iter().take(10) {
            if let Some(u) = img.as_str() {
                if u.starts_with("http") {
                    out.images.push(u.to_string());
                }
            }
        }
    }
    // TikTok Video (HD no-watermark → standard no-watermark)
    if out.images.is_empty() {
        if let Some(v) = data
            .get("hdplay")
            .or_else(|| data.get("play"))
            .and_then(|v| v.as_str())
            .filter(|s| s.starts_with("http"))
        {
            out.videos.push(v.to_string());
        }
    }
    if let Some(m) = data
        .get("music")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("http"))
    {
        out.audios.push(m.to_string());
    }
    out
}

/// Extract Twitter/X videos and photos via open-source FxTwitter / VxTwitter APIs.
async fn extract_twitter_media(http: &reqwest::Client, url: &str) -> ExtractedMedia {
    let mut out = ExtractedMedia::default();
    let Some(pos) = url.find("/status/") else {
        return out;
    };
    let after = &url[pos + "/status/".len()..];
    let status_id: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if status_id.is_empty() {
        return out;
    }

    for api_url in [
        format!("https://api.fxtwitter.com/i/status/{status_id}"),
        format!("https://api.vxtwitter.com/i/status/{status_id}"),
    ] {
        let Ok(resp) = http
            .get(&api_url)
            .header("User-Agent", "RiaaUserbot/2.0 (https://t.me/riaa_userbot)")
            .timeout(Duration::from_secs(15))
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(val) = resp.json::<Value>().await else {
            continue;
        };
        if let Some(text) = val
            .pointer("/tweet/text")
            .or_else(|| val.get("text"))
            .and_then(|v| v.as_str())
        {
            out.title = text.chars().take(160).collect();
        }
        // FxTwitter format
        if let Some(vids) = val.pointer("/tweet/media/videos").and_then(|v| v.as_array()) {
            for v in vids {
                if let Some(u) = v.get("url").and_then(|x| x.as_str()) {
                    out.videos.push(u.to_string());
                }
            }
        }
        if let Some(photos) = val.pointer("/tweet/media/photos").and_then(|v| v.as_array()) {
            for p in photos {
                if let Some(u) = p.get("url").and_then(|x| x.as_str()) {
                    out.images.push(u.to_string());
                }
            }
        }
        // VxTwitter format
        if out.videos.is_empty() && out.images.is_empty() {
            if let Some(ext) = val.get("media_extended").and_then(|v| v.as_array()) {
                for m in ext {
                    let typ = m.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(u) = m.get("url").and_then(|v| v.as_str()) {
                        if typ == "video" || typ == "gif" {
                            out.videos.push(u.to_string());
                        } else if typ == "image" {
                            out.images.push(u.to_string());
                        }
                    }
                }
            }
        }
        if !out.videos.is_empty() || !out.images.is_empty() {
            return out;
        }
    }
    out
}

/// Extract public Instagram Post/Reel/Carousel video & photo URLs from `/embed/captioned/`.
async fn extract_instagram_embed(http: &reqwest::Client, url: &str) -> ExtractedMedia {
    let mut out = ExtractedMedia::default();
    let clean = url.split('?').next().unwrap_or(url).trim_end_matches('/');
    let mut shortcode: Option<(&str, &str)> = None;
    for kind in ["/reel/", "/reels/", "/p/", "/tv/"] {
        if let Some(idx) = clean.find(kind) {
            let code = clean[idx + kind.len()..].split('/').next().unwrap_or("");
            if !code.is_empty() {
                let norm_kind = if kind == "/reels/" { "reel" } else { kind.trim_matches('/') };
                shortcode = Some((norm_kind, code));
                break;
            }
        }
    }
    let Some((kind, code)) = shortcode else {
        return out;
    };

    let embed_url = format!("https://www.instagram.com/{kind}/{code}/embed/captioned/");
    let Ok(resp) = http
        .get(&embed_url)
        .header("User-Agent", CHROME_UA)
        .header("Accept-Language", "en-US,en;q=0.9")
        .timeout(Duration::from_secs(15))
        .send()
        .await
    else {
        return out;
    };
    if !resp.status().is_success() {
        return out;
    }
    let Ok(html) = resp.text().await else {
        return out;
    };

    // Unescape JSON-in-HTML strings (`\"`, `\/`, `\u0026`)
    let norm = html
        .replace("\\\"", "\"")
        .replace("\\/", "/")
        .replace("\\u0026", "&")
        .replace("&amp;", "&");

    for marker in ["\"video_url\":\"", "\"videoUrl\":\""] {
        let mut rest = norm.as_str();
        while let Some(pos) = rest.find(marker) {
            let after = &rest[pos + marker.len()..];
            let Some(end) = after.find('"') else { break };
            let u = &after[..end];
            if u.starts_with("https://") && !out.videos.iter().any(|x| x == u) {
                out.videos.push(u.to_string());
            }
            rest = &after[end + 1..];
        }
    }

    if out.videos.is_empty() {
        for marker in ["\"display_url\":\"", "class=\"EmbeddedMediaImage\" src=\""] {
            let mut rest = norm.as_str();
            while let Some(pos) = rest.find(marker) {
                let after = &rest[pos + marker.len()..];
                let Some(end) = after.find('"') else { break };
                let u = &after[..end];
                if u.starts_with("https://")
                    && !u.contains("s150x150")
                    && !u.contains("profile_pic")
                    && !out.images.iter().any(|x| x == u)
                {
                    out.images.push(u.to_string());
                    if out.images.len() >= 10 {
                        break;
                    }
                }
                rest = &after[end + 1..];
            }
        }
    }
    out
}

/// Extract Facebook public video/photo URLs directly from page HTML (handles `fb.watch`, `/share/`, Reels, Watch).
async fn extract_facebook_html(http: &reqwest::Client, url: &str) -> ExtractedMedia {
    let mut out = ExtractedMedia::default();
    let Ok(resp) = http
        .get(url)
        .header("User-Agent", CHROME_UA)
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "en-US,en;q=0.9")
        .timeout(Duration::from_secs(15))
        .send()
        .await
    else {
        return out;
    };
    if !resp.status().is_success() {
        return out;
    }
    let Ok(html) = resp.text().await else {
        return out;
    };
    let norm = html
        .replace("\\/", "/")
        .replace("\\u0025", "%")
        .replace("\\u0026", "&")
        .replace("&amp;", "&");

    for marker in [
        "\"browser_native_hd_url\":\"",
        "\"playable_url_quality_hd\":\"",
        "\"hd_src\":\"",
        "\"browser_native_sd_url\":\"",
        "\"playable_url\":\"",
        "\"sd_src\":\"",
    ] {
        if let Some(pos) = norm.find(marker) {
            let after = &norm[pos + marker.len()..];
            if let Some(end) = after.find('"') {
                let u = &after[..end];
                if u.starts_with("https://") {
                    out.videos.push(u.to_string());
                    break;
                }
            }
        }
    }
    if out.videos.is_empty() {
        out = extract_opengraph_media_from_html(&norm);
    }
    out
}

/// Generic OpenGraph (`og:video` / `og:image`) fallback for arbitrary photo/video web pages.
fn extract_opengraph_media_from_html(html: &str) -> ExtractedMedia {
    let mut out = ExtractedMedia::default();
    let find_meta = |prop: &str| -> Option<String> {
        let needle = format!("property=\"{prop}\"");
        let pos = html.find(&needle)?;
        let window = &html[pos..html.len().min(pos + 600)];
        let cpos = window.find("content=\"")?;
        let after = &window[cpos + 9..];
        let end = after.find('"')?;
        let u = after[..end].replace("&amp;", "&");
        if u.starts_with("https://") {
            Some(u)
        } else {
            None
        }
    };
    if let Some(v) = find_meta("og:video:secure_url").or_else(|| find_meta("og:video")) {
        let low = v.to_ascii_lowercase();
        if low.contains(".mp4") || low.contains("video") {
            out.videos.push(v);
        }
    }
    if out.videos.is_empty() {
        if let Some(img) = find_meta("og:image") {
            out.images.push(img);
        }
    }
    out
}

/// Optional self-hosted Cobalt instance (`COBALT_API_URL` env var) — supports 25+ platforms if admin runs one.
async fn extract_via_custom_cobalt(http: &reqwest::Client, url: &str) -> ExtractedMedia {
    let mut out = ExtractedMedia::default();
    let Ok(base) = std::env::var("COBALT_API_URL") else {
        return out;
    };
    let clean_base = base.trim().trim_end_matches('/');
    if clean_base.is_empty() {
        return out;
    }
    let Ok(resp) = http
        .post(format!("{clean_base}/"))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({ "url": url, "videoQuality": "720" }))
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        return out;
    };
    let Ok(val) = resp.json::<Value>().await else {
        return out;
    };
    match val.get("status").and_then(|v| v.as_str()).unwrap_or("") {
        "tunnel" | "redirect" => {
            if let Some(u) = val.get("url").and_then(|v| v.as_str()) {
                let low = u.to_ascii_lowercase();
                if low.contains(".jpg") || low.contains(".png") || low.contains(".webp") {
                    out.images.push(u.to_string());
                } else {
                    out.videos.push(u.to_string());
                }
            }
        }
        "picker" => {
            if let Some(items) = val.get("picker").and_then(|v| v.as_array()) {
                for it in items.iter().take(10) {
                    let typ = it.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(u) = it.get("url").and_then(|v| v.as_str()) {
                        if typ == "photo" {
                            out.images.push(u.to_string());
                        } else {
                            out.videos.push(u.to_string());
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

#[derive(Debug, Default)]
pub struct ExtractedMedia {
    pub videos: Vec<String>,
    pub images: Vec<String>,
    pub audios: Vec<String>,
    pub title: String,
}

/// Recursively extract video/image/audio URLs from Naze downloader JSON payloads.
pub fn extract_media_urls(val: &Value) -> ExtractedMedia {
    let mut out = ExtractedMedia::default();
    let mut cur = val;
    for _ in 0..4 {
        if let Some(inner) = cur.get("result").or_else(|| cur.get("data")) {
            cur = inner;
        } else {
            break;
        }
    }

    if let Some(t) = cur
        .get("title")
        .or_else(|| cur.get("caption"))
        .or_else(|| cur.get("desc"))
        .and_then(|v| v.as_str())
    {
        out.title = t.to_string();
    }

    if let Some(medias) = cur.get("medias").and_then(|v| v.as_array()) {
        let mut best_video: Option<String> = None;
        for m in medias {
            if let Some(url) = m.get("url").and_then(|v| v.as_str()) {
                let mtype = m
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let ext = m
                    .get("ext")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let qual = m
                    .get("quality")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if mtype == "video" || matches!(ext.as_str(), "mp4" | "mkv" | "mov") {
                    if best_video.is_none() || (!qual.contains("watermark") && qual.contains("hd")) {
                        best_video = Some(url.to_string());
                    }
                } else if matches!(mtype.as_str(), "image" | "photo")
                    || matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp")
                {
                    out.images.push(url.to_string());
                } else if mtype == "audio" || matches!(ext.as_str(), "mp3" | "ogg" | "opus") {
                    out.audios.push(url.to_string());
                }
            }
        }
        if let Some(v) = best_video {
            out.videos.push(v);
        }
    }

    if out.videos.is_empty() && out.images.is_empty() && out.audios.is_empty() {
        let mut all = Vec::new();
        collect_urls_recursive(cur, 0, &mut all);
        for url in all {
            let low = url.to_ascii_lowercase();
            if low.contains(".mp4") || low.contains("video") {
                if !out.videos.contains(&url) {
                    out.videos.push(url);
                }
            } else if low.contains(".mp3") || low.contains(".m4a") || low.contains("audio") {
                if !out.audios.contains(&url) {
                    out.audios.push(url);
                }
            } else if low.contains(".jpg")
                || low.contains(".jpeg")
                || low.contains(".png")
                || low.contains(".webp")
            {
                if !out.images.contains(&url) {
                    out.images.push(url);
                }
            }
        }
    }
    out
}

fn collect_urls_recursive(val: &Value, depth: usize, acc: &mut Vec<String>) {
    if depth > 5 {
        return;
    }
    match val {
        Value::String(s) if s.starts_with("http://") || s.starts_with("https://") => {
            acc.push(s.clone());
        }
        Value::Array(arr) => {
            for item in arr {
                collect_urls_recursive(item, depth + 1, acc);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if k == "thumbnail" || k == "thumb" || k == "avatar" {
                    continue;
                }
                collect_urls_recursive(v, depth + 1, acc);
            }
        }
        _ => {}
    }
}

/// Stream remote media directly to disk with a strict maximum byte cap (prevents OOM on 4 GB VPS!).
pub async fn download_url_to_temp_with_ua(
    http: &reqwest::Client,
    url: &str,
    ext: &str,
    max_bytes: usize,
    custom_ua: Option<&str>,
) -> anyhow::Result<tempfile::NamedTempFile> {
    let mut req = http.get(url).timeout(Duration::from_secs(180));
    if let Some(ua) = custom_ua {
        req = req.header("User-Agent", ua);
    }
    if url.contains("tiktok") {
        req = req.header("Referer", "https://www.tiktok.com/");
    } else if url.contains("instagram") {
        req = req.header("Referer", "https://www.instagram.com/");
    } else if url.contains("youtube") || url.contains("googlevideo") {
        if custom_ua.is_none() {
            req = req.header("Referer", "https://www.youtube.com/");
        }
    }
    let mut resp = req.send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status());
    }
    if let Some(cl) = resp.content_length() {
        if cl as usize > max_bytes {
            anyhow::bail!(
                "Ukuran file terlalu besar ({:.1} MB, maks {} MB)",
                cl as f64 / (1024.0 * 1024.0),
                max_bytes / (1024 * 1024)
            );
        }
    }

    let tmp = tempfile::Builder::new()
        .suffix(&format!(".{ext}"))
        .tempfile()?;
    let mut f = tokio::fs::File::create(tmp.path()).await?;
    let mut total = 0usize;
    while let Some(chunk) = resp.chunk().await? {
        total = total.saturating_add(chunk.len());
        if total > max_bytes {
            anyhow::bail!(
                "Ukuran file melebihi batas maksimum ({} MB)",
                max_bytes / (1024 * 1024)
            );
        }
        f.write_all(&chunk).await?;
    }
    f.flush().await?;
    if total < 1024 {
        anyhow::bail!("File terlalu kecil/rusak ({total} bytes)");
    }
    Ok(tmp)
}

pub async fn transcode_file_to_mp3(input: &Path) -> anyhow::Result<tempfile::NamedTempFile> {
    let out = tempfile::Builder::new().suffix(".mp3").tempfile()?;
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-i",
        input.to_str().unwrap_or(""),
        "-vn",
        "-c:a",
        "libmp3lame",
        "-b:a",
        "192k",
        out.path().to_str().unwrap_or(""),
    ])
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(90), cmd.status())
        .await
        .map_err(|_| anyhow::anyhow!("Konversi audio timeout (>90 detik)"))??;
    if !status.success() {
        anyhow::bail!("ffmpeg mp3 conversion failed");
    }
    Ok(out)
}

async fn transcode_audio_to_mp3(
    ctx: &CommandContext<'_>,
    input: &Path,
) -> anyhow::Result<tempfile::NamedTempFile> {
    let _permit = ctx.mgr.guard().acquire_ffmpeg().await?;
    transcode_file_to_mp3(input).await
}

/// Helper to upload local downloaded media files (video/photo/audio) to Telegram cleanly.
async fn upload_local_files_to_chat(
    ctx: &CommandContext<'_>,
    chat: grammers_session::types::PeerRef,
    files: &[std::path::PathBuf],
    caption_html: &str,
) -> usize {
    let mut sent = 0usize;
    for path in files.iter().take(10) {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let Ok(uploaded) = ctx.upload_file_fast(path).await else {
            continue;
        };
        let cap = if sent == 0 { caption_html } else { "" };
        let msg = if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") {
            let mut m = InputMessage::new().photo(uploaded);
            if !cap.is_empty() {
                m = m.html(cap);
            }
            m
        } else if matches!(ext.as_str(), "mp3" | "m4a" | "ogg" | "opus" | "flac") {
            let mut m = InputMessage::new().document(uploaded).attribute(Attribute::Audio {
                duration: Duration::from_secs(0),
                title: path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(String::from),
                performer: None,
            });
            if !cap.is_empty() {
                m = m.html(cap);
            }
            m
        } else {
            let mut m = InputMessage::new().document(uploaded).attribute(Attribute::Video {
                round_message: false,
                supports_streaming: true,
                duration: Duration::from_secs(0),
                w: 0,
                h: 0,
            });
            if !cap.is_empty() {
                m = m.html(cap);
            }
            m
        };
        if ctx.client.send_message(chat, msg).await.is_ok() {
            sent += 1;
        }
    }
    sent
}

/// `.dl <url>` — Universal flexible media downloader:
/// TikTok (video/slideshow/story/audio), Instagram (post/reel/carousel/photo/story),
/// YouTube, Twitter/X (video/photo), Facebook (watch/reel/share), Pinterest, Reddit, Threads, and 1,800+ sites.
pub async fn cmd_dl(ctx: &CommandContext<'_>) {
    if !ctx.require_api_quota().await {
        return;
    }
    let url = if let Some(u) = ctx.cmd.args.first().cloned() {
        u
    } else if let Some(rep) = ctx.msg.get_reply().await.ok().flatten() {
        rep.text()
            .split_whitespace()
            .find(|w| w.starts_with("http://") || w.starts_with("https://"))
            .map(String::from)
            .unwrap_or_default()
    } else {
        String::new()
    };
    if url.is_empty() {
        ctx.reply_html(
            "Usage: <code>.dl &lt;link TikTok/IG/Story/FB/Twitter/YT/dll&gt;</code> (atau balas ke pesan berisi link).",
        )
        .await;
        return;
    }
    if extract_youtube_video_id(&url).is_some() {
        cmd_youtube(ctx, false).await;
        return;
    }
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };

    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("⬇️ <code>Mengambil media...</code>"))
        .await
    else {
        return;
    };

    let http = ctx.mgr.http();
    let low = url.to_ascii_lowercase();
    let mut extracted = ExtractedMedia::default();

    // 0. Direct media URL (`.mp4`, `.jpg`, `.png`, `.webp`, `.gif`, `.mp3`, etc.)
    let path_only = low.split('?').next().unwrap_or(&low);
    if path_only.ends_with(".mp4") || path_only.ends_with(".mov") || path_only.ends_with(".webm") {
        extracted.videos.push(url.clone());
    } else if path_only.ends_with(".jpg")
        || path_only.ends_with(".jpeg")
        || path_only.ends_with(".png")
        || path_only.ends_with(".webp")
    {
        extracted.images.push(url.clone());
    } else if path_only.ends_with(".mp3") || path_only.ends_with(".m4a") || path_only.ends_with(".ogg") {
        extracted.audios.push(url.clone());
    }

    // 1. Optional self-hosted Cobalt instance (`COBALT_API_URL`) if configured in `.env`
    if extracted.videos.is_empty() && extracted.images.is_empty() && extracted.audios.is_empty() {
        extracted = extract_via_custom_cobalt(http, &url).await;
    }

    // 2. Platform-specific zero-key direct extractors
    if extracted.videos.is_empty() && extracted.images.is_empty() && extracted.audios.is_empty() {
        if low.contains("tiktok.com") {
            extracted = extract_tiktok_tikwm(http, &url).await;
        } else if low.contains("twitter.com")
            || low.contains("x.com")
            || low.contains("fxtwitter.com")
            || low.contains("vxtwitter.com")
        {
            extracted = extract_twitter_media(http, &url).await;
        } else if low.contains("instagram.com") || low.contains("instagr.am") {
            extracted = extract_instagram_embed(http, &url).await;
        } else if low.contains("facebook.com") || low.contains("fb.watch") || low.contains("fb.com") {
            extracted = extract_facebook_html(http, &url).await;
        }
    }

    // 3. Try sending extracted direct URLs first (fast!)
    if !extracted.videos.is_empty() {
        let _ = status
            .edit(InputMessage::new().html("📤 <code>Mengunduh &amp; mengunggah video...</code>"))
            .await;
        let mut sent = 0usize;
        for vid_url in extracted.videos.iter().take(5) {
            if let Ok(tmp) =
                download_url_to_temp_with_ua(http, vid_url, "mp4", MAX_VIDEO_DL_BYTES, Some(CHROME_UA))
                    .await
            {
                if let Ok(uploaded) = ctx.upload_file_fast(tmp.path()).await {
                    let cap = if sent == 0 {
                        if extracted.title.is_empty() {
                            String::new()
                        } else {
                            format!("🎬 <b>{}</b>", escape_html(&extracted.title))
                        }
                    } else {
                        String::new()
                    };
                    let mut m = InputMessage::new().document(uploaded).attribute(Attribute::Video {
                        round_message: false,
                        supports_streaming: true,
                        duration: Duration::from_secs(0),
                        w: 0,
                        h: 0,
                    });
                    if !cap.is_empty() {
                        m = m.html(cap);
                    }
                    if ctx.client.send_message(chat, m).await.is_ok() {
                        sent += 1;
                    }
                }
            }
        }
        if sent > 0 {
            let _ = status.delete().await;
            return;
        }
    }

    if !extracted.images.is_empty() {
        let _ = status
            .edit(InputMessage::new().html("📤 <code>Mengunggah gambar...</code>"))
            .await;
        let mut sent = 0usize;
        for img_url in extracted.images.iter().take(10) {
            if let Ok(tmp) =
                download_url_to_temp_with_ua(http, img_url, "jpg", MAX_IMAGE_DL_BYTES, Some(CHROME_UA))
                    .await
            {
                if let Ok(uploaded) = ctx.upload_file_fast(tmp.path()).await {
                    let mut m = InputMessage::new().photo(uploaded);
                    if sent == 0 && !extracted.title.is_empty() {
                        m = m.html(format!("🖼️ <b>{}</b>", escape_html(&extracted.title)));
                    }
                    if ctx.client.send_message(chat, m).await.is_ok() {
                        sent += 1;
                    }
                }
            }
        }
        if sent > 0 {
            let _ = status.delete().await;
            return;
        }
    }

    // 4. Universal local `yt-dlp` fallback (handles IG Reels/Stories, Facebook Reels/Watch, TikTok, Twitter, Reddit, Pinterest, SoundCloud, 1,800+ sites!)
    let _ = status
        .edit(InputMessage::new().html("⚙️ <code>Mengunduh via extractor universal...</code>"))
        .await;
    if let Ok((_dir, files)) = download_via_yt_dlp(&url, false, 145).await {
        let sent = upload_local_files_to_chat(ctx, chat, &files, "").await;
        if sent > 0 {
            let _ = status.delete().await;
            return;
        }
    }

    // 5. Photo gallery / IG Story / IG Carousel / Pinterest fallback via `gallery-dl`
    if let Ok((_dir, files)) = download_via_gallery_dl(&url).await {
        let sent = upload_local_files_to_chat(ctx, chat, &files, "").await;
        if sent > 0 {
            let _ = status.delete().await;
            return;
        }
    }

    // 6. Audio fallback (e.g. TikTok audio-only)
    if let Some(aud_url) = extracted.audios.first() {
        if let Ok(tmp) =
            download_url_to_temp_with_ua(http, aud_url, "mp3", MAX_VIDEO_DL_BYTES, Some(CHROME_UA))
                .await
        {
            if let Ok(uploaded) = ctx.upload_file_fast(tmp.path()).await {
                if ctx
                    .client
                    .send_message(chat, InputMessage::new().document(uploaded))
                    .await
                    .is_ok()
                {
                    let _ = status.delete().await;
                    return;
                }
            }
        }
    }

    // 7. Generic OpenGraph (`og:video` / `og:image`) fallback for arbitrary websites
    if let Ok(resp) = http
        .get(&url)
        .header("User-Agent", CHROME_UA)
        .timeout(Duration::from_secs(12))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(html) = resp.text().await {
                let og = extract_opengraph_media_from_html(&html);
                if let Some(img_url) = og.images.first() {
                    if let Ok(tmp) = download_url_to_temp_with_ua(
                        http,
                        img_url,
                        "jpg",
                        MAX_IMAGE_DL_BYTES,
                        Some(CHROME_UA),
                    )
                    .await
                    {
                        if let Ok(uploaded) = ctx.upload_file_fast(tmp.path()).await {
                            if ctx
                                .client
                                .send_message(chat, InputMessage::new().photo(uploaded))
                                .await
                                .is_ok()
                            {
                                let _ = status.delete().await;
                                return;
                            }
                        }
                    }
                }
            }
        }
    }

    let hint = if low.contains("instagram.com/stories") {
        "\n💡 <i>Catatan: IG Story memerlukan <code>yt-dlp</code>/<code>gallery-dl</code> &amp; file <code>/opt/cilik-v2/cookies.txt</code> karena Instagram mewajibkan login untuk melihat Story.</i>"
    } else {
        ""
    };
    let _ = status
        .edit(InputMessage::new().html(format!(
            "❌ Tidak dapat mengunduh media dari tautan tersebut.{hint}"
        )))
        .await;
}

/// `.pic <query>` — Search & send images directly (Bing Images + Wikimedia fallback; zero external API key).
pub async fn cmd_pic(ctx: &CommandContext<'_>) {
    if !ctx.require_api_quota().await {
        return;
    }
    if ctx.cmd.args_raw.is_empty() {
        ctx.reply_html("Usage: <code>.pic lion digital art</code>").await;
        return;
    }
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };
    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("🔎 <code>Mencari gambar...</code>"))
        .await
    else {
        return;
    };

    let http = ctx.mgr.http();
    let imgs = search_image_items(http, ctx.cmd.args_raw.trim(), 12).await;
    if imgs.is_empty() {
        let _ = status
            .edit(InputMessage::new().html("⚠️ Gambar tidak ditemukan."))
            .await;
        return;
    }

    let mut sent = 0usize;
    for item in imgs {
        if sent >= 3 {
            break;
        }
        // Try full-res source first, fall back to Microsoft Bing HD JPEG CDN if hotlink-blocked!
        let tmp_res = match download_url_to_temp_with_ua(
            http,
            &item.full_url,
            "jpg",
            MAX_IMAGE_DL_BYTES,
            Some(CHROME_UA),
        )
        .await
        {
            Ok(t) => Ok(t),
            Err(_) if item.photo_url != item.full_url => {
                download_url_to_temp_with_ua(
                    http,
                    &item.photo_url,
                    "jpg",
                    MAX_IMAGE_DL_BYTES,
                    Some(CHROME_UA),
                )
                .await
            }
            Err(e) => Err(e),
        };
        if let Ok(tmp) = tmp_res {
            if let Ok(uploaded) = ctx.upload_file_fast(tmp.path()).await {
                if ctx
                    .client
                    .send_message(chat, InputMessage::new().photo(uploaded))
                    .await
                    .is_ok()
                {
                    sent += 1;
                }
            }
        }
    }
    if sent > 0 {
        let _ = status.delete().await;
    } else {
        let _ = status
            .edit(InputMessage::new().html("❌ Semua gambar gagal diunduh dari server sumber."))
            .await;
    }
}

/// `.vid` / `.video <query>` & `.song` / `.lagu <query>` — Direct YouTube Search + InnerTube Downloader.
pub async fn cmd_youtube(ctx: &CommandContext<'_>, audio_only: bool) {
    if !ctx.require_api_quota().await {
        return;
    }
    if ctx.cmd.args_raw.is_empty() {
        let cmd = if audio_only { ".song" } else { ".vid" };
        ctx.reply_html(format!(
            "Usage: <code>{cmd} &lt;judul lagu/video atau link YouTube&gt;</code>"
        ))
        .await;
        return;
    }
    let Some(chat) = ctx.current_peer_ref().await else {
        return;
    };

    let Ok(status) = ctx
        .msg
        .reply(InputMessage::new().html("🔎 <code>Mencari di YouTube...</code>"))
        .await
    else {
        return;
    };

    let http = ctx.mgr.http();
    let query = ctx.cmd.args_raw.trim();

    let (vid_id, title_fallback) = if let Some(id) = extract_youtube_video_id(query) {
        (id, "YouTube Media".to_string())
    } else {
        let items = search_youtube(http, query, 3).await;
        let Some(first) = items.into_iter().next() else {
            let _ = status
                .edit(InputMessage::new().html("⚠️ Video YouTube tidak ditemukan."))
                .await;
            return;
        };
        (first.video_id, first.title)
    };

    let yt_link = format!("https://youtu.be/{vid_id}");
    let _ = status
        .edit(InputMessage::new().html("⬇️ <code>Mengunduh media YouTube...</code>"))
        .await;

    let mut last_err = String::new();
    if let Ok(stream) = resolve_youtube_streams(http, &vid_id).await {
        let title = if stream.title.is_empty() {
            title_fallback.clone()
        } else {
            stream.title
        };
        let safe_title = escape_html(&title);
        let safe_link = escape_html(&yt_link);

        if audio_only {
            if let Some(dl_url) = stream.audio_url.or(stream.video_url) {
                match download_url_to_temp_with_ua(
                    http,
                    &dl_url,
                    "mp4",
                    MAX_VIDEO_DL_BYTES,
                    Some(&stream.user_agent),
                )
                .await
                {
                    Ok(raw_tmp) => match transcode_audio_to_mp3(ctx, raw_tmp.path()).await {
                        Ok(mp3_tmp) => {
                            if let Ok(uploaded) = ctx.upload_file_fast(mp3_tmp.path()).await {
                                if ctx
                                    .client
                                    .send_message(
                                        chat,
                                        InputMessage::new()
                                            .html(format!(
                                                "🎵 <b>{safe_title}</b>\n🔗 <a href=\"{safe_link}\">YouTube</a>"
                                            ))
                                            .document(uploaded)
                                            .attribute(Attribute::Audio {
                                                duration: Duration::from_secs(stream.duration_secs),
                                                title: Some(title),
                                                performer: Some(stream.channel),
                                            }),
                                    )
                                    .await
                                    .is_ok()
                                {
                                    let _ = status.delete().await;
                                    return;
                                }
                            }
                        }
                        Err(e) => last_err = e.to_string(),
                    },
                    Err(e) => last_err = e.to_string(),
                }
            }
        } else if let Some(vid_url) = stream.video_url {
            match download_url_to_temp_with_ua(
                http,
                &vid_url,
                "mp4",
                MAX_VIDEO_DL_BYTES,
                Some(&stream.user_agent),
            )
            .await
            {
                Ok(tmp) => {
                    if let Ok(uploaded) = ctx.upload_file_fast(tmp.path()).await {
                        if ctx
                            .client
                            .send_message(
                                chat,
                                InputMessage::new()
                                    .html(format!(
                                        "🎬 <b>{safe_title}</b>\n🔗 <a href=\"{safe_link}\">YouTube</a>"
                                    ))
                                    .document(uploaded)
                                    .attribute(Attribute::Video {
                                        round_message: false,
                                        supports_streaming: true,
                                        duration: Duration::from_secs(stream.duration_secs),
                                        w: 0,
                                        h: 0,
                                    }),
                            )
                            .await
                            .is_ok()
                        {
                            let _ = status.delete().await;
                            return;
                        }
                    }
                }
                Err(e) => last_err = e.to_string(),
            }
        }
    }

    // Automatic fallback to local `yt-dlp` (supports `--cookies /opt/cilik-v2/cookies.txt` if present)
    match download_via_yt_dlp(&yt_link, audio_only, 145).await {
        Ok((_dir, files)) => {
            let cap = format!(
                "{} <b>{}</b>\n🔗 <a href=\"{}\">YouTube</a>",
                if audio_only { "🎵" } else { "🎬" },
                escape_html(&title_fallback),
                escape_html(&yt_link)
            );
            let sent = upload_local_files_to_chat(ctx, chat, &files, &cap).await;
            if sent > 0 {
                let _ = status.delete().await;
                return;
            }
        }
        Err(e) => {
            if last_err.is_empty() {
                last_err = e.to_string();
            }
        }
    }

    let detail = if last_err.is_empty() {
        String::new()
    } else {
        format!("\n<code>{}</code>", escape_html(&last_err))
    };
    let _ = status
        .edit(InputMessage::new().html(format!(
            "❌ Gagal mengunduh media YouTube.{detail}"
        )))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_youtube_video_ids_and_bing_image_urls() {
        assert_eq!(
            extract_youtube_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("https://youtu.be/sF80I-TQiW0?si=abc"),
            Some("sF80I-TQiW0".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("https://youtube.com/shorts/CLeZyIID9Bo"),
            Some("CLeZyIID9Bo".to_string())
        );
        assert_eq!(extract_youtube_video_id("lofi chill beats"), None);

        let bing_html = r#"foo murl&quot;:&quot;https://i.pinimg.com/736x/ab/cd.jpg&quot;,&quot;turl&quot;:&quot;https://ts1.mm.bing.net/th?id=OIP.abc123&amp;pid=15.1&quot; bar murl&quot;:&quot;https://example.com/icon.svg&quot; baz"#;
        let urls = extract_bing_image_urls(bing_html, 5);
        assert_eq!(urls, vec!["https://i.pinimg.com/736x/ab/cd.jpg"]);
        let items = extract_bing_image_items(bing_html, 5);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].photo_url,
            "https://ts1.mm.bing.net/th?id=OIP.abc123&w=1080&h=1080&rs=1&pid=ImgDetMain"
        );
        assert_eq!(
            items[0].thumb_url,
            "https://ts1.mm.bing.net/th?id=OIP.abc123&pid=15.1"
        );
        assert_eq!(items[0].full_url, "https://i.pinimg.com/736x/ab/cd.jpg");

        let yt_html = r#"prefix "videoRenderer":{"videoId":"sF80I-TQiW0","title":{"runs":[{"text":"Lofi Hip Hop"}]},"ownerText":{"runs":[{"text":"Lofi Girl"}]},"lengthText":{"simpleText":"1:02:03"}} suffix"#;
        let vids = parse_youtube_search_html(yt_html, 5);
        assert_eq!(vids.len(), 1);
        assert_eq!(vids[0].video_id, "sF80I-TQiW0");
        assert_eq!(vids[0].title, "Lofi Hip Hop");
        assert_eq!(vids[0].channel, "Lofi Girl");
        assert_eq!(vids[0].duration, "1:02:03");
    }

    #[test]
    fn extracts_best_video_from_naze_medias() {
        let sample = serde_json::json!({
            "success": true,
            "result": {
                "title": "Demo Clip",
                "medias": [
                    { "type": "video", "ext": "mp4", "quality": "watermark", "url": "https://cdn.example/wm.mp4" },
                    { "type": "video", "ext": "mp4", "quality": "hd", "url": "https://cdn.example/hd.mp4" },
                    { "type": "audio", "ext": "mp3", "url": "https://cdn.example/sound.mp3" }
                ]
            }
        });
        let extracted = extract_media_urls(&sample);
        assert_eq!(extracted.title, "Demo Clip");
        assert_eq!(extracted.videos, vec!["https://cdn.example/hd.mp4"]);
        assert_eq!(extracted.audios, vec!["https://cdn.example/sound.mp3"]);
    }
}

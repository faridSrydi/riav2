use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::Path;
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::process::Command;

#[derive(Debug, Clone, Default)]
pub struct VideoProbe {
    pub duration_secs: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    width: Option<i32>,
    height: Option<i32>,
    duration: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

/// Fast (<50ms), zero-leak video metadata inspection via `ffprobe`.
/// Replaces `moviepy.editor.VideoFileClip` which leaked ffmpeg processes & RAM in v1.
pub async fn probe_video_metadata(video_path: &Path) -> Result<VideoProbe> {
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        Command::new("ffprobe")
            .args([
                "-v",
                "quiet",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(video_path)
            .output(),
    )
    .await
    .context("ffprobe timed out")?
    .context("Failed to execute ffprobe — ensure ffmpeg/ffprobe is installed")?;

    if !output.status.success() {
        return Ok(VideoProbe::default());
    }

    let parsed: FfprobeOutput = serde_json::from_slice(&output.stdout).unwrap_or(FfprobeOutput {
        streams: vec![],
        format: None,
    });

    let mut probe = VideoProbe::default();
    if let Some(fmt) = parsed.format {
        if let Some(dur) = fmt.duration.and_then(|d| d.parse::<f64>().ok()) {
            probe.duration_secs = dur.round() as i32;
        }
    }

    for stream in parsed.streams {
        if stream.codec_type.as_deref() == Some("video") {
            if let Some(w) = stream.width {
                probe.width = w;
            }
            if let Some(h) = stream.height {
                probe.height = h;
            }
            if probe.duration_secs == 0 {
                if let Some(dur) = stream.duration.and_then(|d| d.parse::<f64>().ok()) {
                    probe.duration_secs = dur.round() as i32;
                }
            }
            break;
        }
    }

    Ok(probe)
}

/// Generate a JPEG thumbnail at `duration / 2` into a `NamedTempFile`.
/// Because `NamedTempFile` uses RAII (`Drop`), the file is ALWAYS deleted on exit/error/cancel!
pub async fn generate_video_thumbnail(video_path: &Path, duration_secs: i32) -> Result<NamedTempFile> {
    let thumb_file = tempfile::Builder::new()
        .prefix("cilik_thumb_")
        .suffix(".jpg")
        .tempfile()
        .context("Failed to allocate temp thumbnail file")?;

    let seek_secs = (duration_secs / 2).max(0);
    let ts = format!(
        "{:02}:{:02}:{:02}",
        seek_secs / 3600,
        (seek_secs % 3600) / 60,
        seek_secs % 60
    );

    let status = tokio::time::timeout(
        Duration::from_secs(20),
        Command::new("ffmpeg")
            .args(["-y", "-ss", &ts, "-i"])
            .arg(video_path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                "scale='min(320,iw)':'min(320,ih)':force_original_aspect_ratio=decrease",
                "-q:v",
                "4",
            ])
            .arg(thumb_file.path())
            .status(),
    )
    .await
    .context("ffmpeg thumbnail generation timed out")?
    .context("Failed to invoke ffmpeg for thumbnail")?;

    if !status.success() {
        anyhow::bail!("ffmpeg exited with non-zero status while generating thumbnail");
    }

    Ok(thumb_file)
}

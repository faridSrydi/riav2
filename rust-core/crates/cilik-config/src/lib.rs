use anyhow::{anyhow, Context, Result};
use std::collections::HashSet;
use std::env;
use std::path::PathBuf;

/// Strongly-typed application configuration loaded strictly from environment variables.
/// No hardcoded production credentials are ever stored in source code.
#[derive(Debug, Clone)]
pub struct AppConfig {
    // Telegram API & Bot
    pub api_id: i32,
    pub api_hash: String,
    pub bot_token: String,
    pub username_bot: String,

    // Access Control & Groups
    pub owner_id: i64,
    pub admins: HashSet<i64>,
    pub seller_groups: HashSet<i64>,
    pub logs_maker_ubot: i64,
    pub logs_database_ubot: i64,
    pub blacklist_chat: HashSet<i64>,

    // Storage
    pub mongo_uri: String,
    pub redis_url: String,

    // Web Dashboard & Mini App
    pub web_host: String,
    pub web_port: u16,
    pub web_username: String,
    pub web_password: String,
    pub jwt_secret_key: String,
    pub web_app_url: String,
    pub cookie_secure: bool,
    pub cloudflared_token: Option<String>,
    pub auto_cloudflared: bool,

    // Hybrid Voice Chat Sidecar (ntgcalls-only)
    pub vc_sidecar_url: String,
    pub vc_sidecar_token: String,

    // Performance & Safety Controls
    pub copy_max_concurrent: usize,
    pub copy_max_file_mb: u64,
    pub copy_chunk_timeout_secs: u64,
    pub ffmpeg_max_concurrent: usize,
    pub daily_api_quota_small: u32,
    pub daily_api_quota_pro: u32,
    pub stagger_clients_per_sec: usize,
    pub instance_lock_ttl_secs: u64,
    pub resources_dir: PathBuf,
}

impl AppConfig {
    /// Load configuration from `.env` (if present) and process environment.
    /// Fails fast on missing required secrets.
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let api_id: i32 = required_env("API_ID")?
            .parse()
            .context("API_ID must be a valid 32-bit integer")?;
        let api_hash = required_env("API_HASH")?;
        if api_hash.len() != 32 || !api_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(anyhow!("API_HASH must be a 32-character hex string"));
        }

        let bot_token = required_env("BOT_TOKEN")?;
        let username_bot = optional_env("USERNAME_BOT", "riaa_userbot");

        let owner_id: i64 = required_env("OWNER_ID")?
            .parse()
            .context("OWNER_ID must be a valid 64-bit integer")?;

        let mut admins = parse_id_set(&optional_env("ADMINS", ""));
        admins.insert(owner_id);

        let seller_groups = parse_id_set(&optional_env("SELLER_GROUP", ""));
        let logs_maker_ubot = optional_env("LOGS_MAKER_UBOT", "0").parse().unwrap_or(0);
        let logs_database_ubot = optional_env("LOGS_DATABASE_UBOT", "0").parse().unwrap_or(0);
        let blacklist_chat = parse_id_set(&optional_env("BLACKLIST_CHAT", ""));

        let mongo_uri = required_env("MONGO_URI")?;
        let redis_url = optional_env("REDIS_URL", "redis://127.0.0.1:6379/1");

        let web_host = optional_env("WEB_HOST", "0.0.0.0");
        let web_port: u16 = optional_env("WEB_PORT", "8001")
            .parse()
            .context("WEB_PORT must be a valid u16")?;
        let web_username = required_env("WEB_USERNAME")?;
        let web_password = required_env("WEB_PASSWORD")?;
        let jwt_secret_key = required_env("JWT_SECRET_KEY")?;
        if jwt_secret_key.len() < 16 {
            return Err(anyhow!("JWT_SECRET_KEY must be at least 16 characters"));
        }

        let web_app_url = optional_env("WEB_APP_URL", "https://yourdomain.com");
        let cookie_secure = parse_bool(&optional_env("COOKIE_SECURE", "true"));
        let cloudflared_token = env::var("CLOUDFLARED_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let auto_cloudflared = parse_bool(&optional_env("AUTO_CLOUDFLARED", "true"));

        let vc_sidecar_url = optional_env("VC_SIDECAR_URL", "http://127.0.0.1:9002");
        let vc_sidecar_token = required_env("VC_SIDECAR_TOKEN")?;

        let copy_max_concurrent: usize = optional_env("COPY_MAX_CONCURRENT", "8")
            .parse()
            .unwrap_or(8)
            .max(1);
        let copy_max_file_mb: u64 = optional_env("COPY_MAX_FILE_MB", "4096")
            .parse()
            .unwrap_or(4096)
            .max(10);
        let copy_chunk_timeout_secs: u64 = optional_env("COPY_CHUNK_TIMEOUT_SECS", "75")
            .parse()
            .unwrap_or(75)
            .max(15);
        let ffmpeg_max_concurrent: usize = optional_env("FFMPEG_MAX_CONCURRENT", "3")
            .parse()
            .unwrap_or(3)
            .max(1);
        let daily_api_quota_small: u32 = optional_env("DAILY_API_QUOTA_SMALL", "25")
            .parse()
            .unwrap_or(25)
            .max(1);
        let daily_api_quota_pro: u32 = optional_env("DAILY_API_QUOTA_PRO", "150")
            .parse()
            .unwrap_or(150)
            .max(1);
        let stagger_clients_per_sec: usize = optional_env("STAGGER_CLIENTS_PER_SEC", "8")
            .parse()
            .unwrap_or(8)
            .max(1);
        let instance_lock_ttl_secs: u64 = optional_env("INSTANCE_LOCK_TTL_SECS", "20")
            .parse()
            .unwrap_or(20)
            .max(10);
        let resources_dir = PathBuf::from(optional_env("RESOURCES_DIR", "./resources"));

        Ok(Self {
            api_id,
            api_hash,
            bot_token,
            username_bot,
            owner_id,
            admins,
            seller_groups,
            logs_maker_ubot,
            logs_database_ubot,
            blacklist_chat,
            mongo_uri,
            redis_url,
            web_host,
            web_port,
            web_username,
            web_password,
            jwt_secret_key,
            web_app_url,
            cookie_secure,
            cloudflared_token,
            auto_cloudflared,
            vc_sidecar_url,
            vc_sidecar_token,
            copy_max_concurrent,
            copy_max_file_mb,
            copy_chunk_timeout_secs,
            ffmpeg_max_concurrent,
            daily_api_quota_small,
            daily_api_quota_pro,
            stagger_clients_per_sec,
            instance_lock_ttl_secs,
            resources_dir,
        })
    }

    pub fn is_admin(&self, user_id: i64) -> bool {
        user_id == self.owner_id || self.admins.contains(&user_id)
    }

    pub fn is_seller_group(&self, chat_id: i64) -> bool {
        self.seller_groups.contains(&chat_id)
    }
}

fn required_env(key: &str) -> Result<String> {
    let val = env::var(key).with_context(|| format!("Missing required env var: {key}"))?;
    let trimmed = val.trim().to_string();
    if trimmed.is_empty() {
        return Err(anyhow!("Required env var {key} cannot be empty"));
    }
    Ok(trimmed)
}

fn optional_env(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn parse_id_set(raw: &str) -> HashSet<i64> {
    raw.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<i64>().ok())
        .collect()
}

fn parse_bool(raw: &str) -> bool {
    matches!(raw.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_space_and_comma_separated_ids() {
        let ids = parse_id_set("-10012345, -10067890  966484443");
        assert!(ids.contains(&-10012345));
        assert!(ids.contains(&-10067890));
        assert!(ids.contains(&966484443));
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn parses_booleans() {
        assert!(parse_bool("true"));
        assert!(parse_bool("1"));
        assert!(parse_bool("YES"));
        assert!(!parse_bool("false"));
        assert!(!parse_bool("0"));
    }
}

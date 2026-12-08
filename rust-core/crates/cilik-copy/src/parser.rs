use anyhow::{anyhow, Result};
use regex::Regex;
use std::sync::OnceLock;

/// Parsed Telegram content link for `.copy`, `.copyme`, `.mcopy`, and `.scopy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramLink {
    PrivateMessage {
        channel_id: i64,
        topic_id: Option<i32>,
        message_id: i32,
    },
    PublicMessage {
        username: String,
        topic_id: Option<i32>,
        message_id: i32,
    },
    Story {
        username: String,
        story_id: i32,
    },
}

impl TelegramLink {
    /// Parse any standard `t.me` / `telegram.me` URL (with or without query params like `?single`).
    pub fn parse(raw: &str) -> Result<Self> {
        let cleaned = raw
            .trim()
            .split('?')
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("")
            .trim_end_matches('/');

        static RE_STORY: OnceLock<Regex> = OnceLock::new();
        static RE_PRIVATE_TOPIC: OnceLock<Regex> = OnceLock::new();
        static RE_PRIVATE: OnceLock<Regex> = OnceLock::new();
        static RE_PUBLIC_TOPIC: OnceLock<Regex> = OnceLock::new();
        static RE_PUBLIC: OnceLock<Regex> = OnceLock::new();

        let re_story = RE_STORY.get_or_init(|| {
            Regex::new(r"^(?:https?://)?(?:t\.me|telegram\.me)/([A-Za-z0-9_]{3,})/s/(\d+)$").unwrap()
        });
        if let Some(caps) = re_story.captures(cleaned) {
            return Ok(Self::Story {
                username: caps[1].to_string(),
                story_id: caps[2].parse()?,
            });
        }

        let re_priv_topic = RE_PRIVATE_TOPIC.get_or_init(|| {
            Regex::new(r"^(?:https?://)?(?:t\.me|telegram\.me)/c/(\d+)/(\d+)/(\d+)$").unwrap()
        });
        if let Some(caps) = re_priv_topic.captures(cleaned) {
            let channel_id: i64 = caps[1].parse()?;
            return Ok(Self::PrivateMessage {
                channel_id,
                topic_id: Some(caps[2].parse()?),
                message_id: caps[3].parse()?,
            });
        }

        let re_priv = RE_PRIVATE.get_or_init(|| {
            Regex::new(r"^(?:https?://)?(?:t\.me|telegram\.me)/c/(\d+)/(\d+)$").unwrap()
        });
        if let Some(caps) = re_priv.captures(cleaned) {
            let channel_id: i64 = caps[1].parse()?;
            return Ok(Self::PrivateMessage {
                channel_id,
                topic_id: None,
                message_id: caps[2].parse()?,
            });
        }

        let re_pub_topic = RE_PUBLIC_TOPIC.get_or_init(|| {
            Regex::new(r"^(?:https?://)?(?:t\.me|telegram\.me)/([A-Za-z0-9_]{3,})/(\d+)/(\d+)$")
                .unwrap()
        });
        if let Some(caps) = re_pub_topic.captures(cleaned) {
            return Ok(Self::PublicMessage {
                username: caps[1].to_string(),
                topic_id: Some(caps[2].parse()?),
                message_id: caps[3].parse()?,
            });
        }

        let re_pub = RE_PUBLIC.get_or_init(|| {
            Regex::new(r"^(?:https?://)?(?:t\.me|telegram\.me)/([A-Za-z0-9_]{3,})/(\d+)$").unwrap()
        });
        if let Some(caps) = re_pub.captures(cleaned) {
            return Ok(Self::PublicMessage {
                username: caps[1].to_string(),
                topic_id: None,
                message_id: caps[2].parse()?,
            });
        }

        Err(anyhow!("Format link Telegram tidak valid: {raw}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_telegram_link_variants() {
        assert_eq!(
            TelegramLink::parse("https://t.me/c/1988265302/123?single").unwrap(),
            TelegramLink::PrivateMessage {
                channel_id: 1988265302,
                topic_id: None,
                message_id: 123,
            }
        );

        assert_eq!(
            TelegramLink::parse("https://t.me/c/1988265302/55/999").unwrap(),
            TelegramLink::PrivateMessage {
                channel_id: 1988265302,
                topic_id: Some(55),
                message_id: 999,
            }
        );

        assert_eq!(
            TelegramLink::parse("t.me/ciliksmallbot/66").unwrap(),
            TelegramLink::PublicMessage {
                username: "ciliksmallbot".to_string(),
                topic_id: None,
                message_id: 66,
            }
        );

        assert_eq!(
            TelegramLink::parse("https://t.me/ciliksmallbot/10/77?comment=2").unwrap(),
            TelegramLink::PublicMessage {
                username: "ciliksmallbot".to_string(),
                topic_id: Some(10),
                message_id: 77,
            }
        );

        assert_eq!(
            TelegramLink::parse("https://t.me/johndoe/s/42").unwrap(),
            TelegramLink::Story {
                username: "johndoe".to_string(),
                story_id: 42,
            }
        );

        assert_eq!(
            TelegramLink::parse("https://t.me/c/3709241257/7313?single&thread=7308").unwrap(),
            TelegramLink::PrivateMessage {
                channel_id: 3709241257,
                topic_id: None,
                message_id: 7313,
            }
        );

        assert_eq!(
            TelegramLink::parse("https://t.me/c/3892824394/13/20983?single").unwrap(),
            TelegramLink::PrivateMessage {
                channel_id: 3892824394,
                topic_id: Some(13),
                message_id: 20983,
            }
        );

        assert!(TelegramLink::parse("https://example.com/foo").is_err());
    }
}

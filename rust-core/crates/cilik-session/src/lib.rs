pub mod kurigram;

pub use kurigram::{
    decode_kurigram_session, encode_kurigram_session, telegram_dc_options, DecodedKurigramSession,
    SessionDecodeError,
};

use anyhow::{Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use grammers_session::storages::MemorySession;
use grammers_session::SessionData;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Portable, stateless session snapshot stored in MongoDB (`ubotdb.grammers_session`)
/// so any fresh VPS can immediately boot 200+ clients with zero local disk files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableSessionSnapshot {
    pub home_dc: i32,
    pub dc_id: u8,
    pub api_id: u32,
    pub test_mode: bool,
    pub auth_key_b64: String,
    pub user_id: u64,
    pub is_bot: bool,
}

impl PortableSessionSnapshot {
    pub fn from_kurigram(decoded: &DecodedKurigramSession) -> Self {
        Self {
            home_dc: decoded.dc_id as i32,
            dc_id: decoded.dc_id,
            api_id: decoded.api_id,
            test_mode: decoded.test_mode,
            auth_key_b64: URL_SAFE_NO_PAD.encode(decoded.auth_key),
            user_id: decoded.user_id,
            is_bot: decoded.is_bot,
        }
    }

    pub fn to_base64_json(&self) -> Result<String> {
        let json = serde_json::to_vec(self)?;
        Ok(URL_SAFE_NO_PAD.encode(json))
    }

    pub fn from_base64_json(raw: &str) -> Result<Self> {
        let bytes = URL_SAFE_NO_PAD
            .decode(raw.trim())
            .context("Invalid base64 portable session snapshot")?;
        let snap: Self = serde_json::from_slice(&bytes)?;
        Ok(snap)
    }

    pub fn to_decoded(&self) -> Result<DecodedKurigramSession> {
        let key_bytes = URL_SAFE_NO_PAD
            .decode(&self.auth_key_b64)
            .context("Invalid auth_key_b64")?;
        let auth_key: [u8; 256] = key_bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("auth_key must be exactly 256 bytes"))?;
        Ok(DecodedKurigramSession {
            dc_id: self.dc_id,
            api_id: self.api_id,
            test_mode: self.test_mode,
            auth_key,
            user_id: self.user_id,
            is_bot: self.is_bot,
        })
    }
}

/// Convert a decoded Kurigram/Pyrogram session into a ready-to-connect `grammers_session::SessionData`.
pub fn build_session_data(decoded: &DecodedKurigramSession) -> SessionData {
    let mut data = SessionData::default();
    data.home_dc = decoded.dc_id as i32;
    data.dc_options = telegram_dc_options(decoded.test_mode, decoded.dc_id, decoded.auth_key);
    data
}

/// Build an in-memory `grammers` session seeded with the migrated Kurigram `auth_key`.
pub fn memory_session_from_kurigram_string(session_string: &str) -> Result<(Arc<MemorySession>, DecodedKurigramSession)> {
    let decoded = decode_kurigram_session(session_string)
        .context("Failed to decode Kurigram/Pyrogram session_string")?;
    let data = build_session_data(&decoded);
    let session = Arc::new(MemorySession::from(data));
    Ok((session, decoded))
}

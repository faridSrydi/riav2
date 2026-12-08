pub mod kurigram;

pub use kurigram::{
    decode_kurigram_session, encode_kurigram_session, telegram_dc_options, DecodedKurigramSession,
    SessionDecodeError,
};

use anyhow::{Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use grammers_session::storages::MemorySessionError;
use grammers_session::types::{
    ChannelState, DcOption, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState,
};
use grammers_session::{BoxFuture, Session, SessionData};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard};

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

/// Drop-in replacement for `grammers_session::storages::MemorySession` that properly resolves
/// `PeerId::self_user()` (matching `SqliteSession`).
///
/// Upstream `MemorySession::peer(PeerId::self_user())` returns `None`, which prevents
/// `UpdatesReceiver` from calling `updates.getState()` on startup (breaking Saved Messages /
/// short updates) and causes `send_message(PeerId::self_user())` to panic on `UpdateShortSentMessage`.
#[derive(Default)]
pub struct CilikMemorySession(Mutex<SessionData>);

impl From<SessionData> for CilikMemorySession {
    fn from(session_data: SessionData) -> Self {
        Self(Mutex::new(session_data))
    }
}

impl CilikMemorySession {
    fn data(&self) -> Result<MutexGuard<'_, SessionData>, MemorySessionError> {
        self.0.lock().map_err(|_| MemorySessionError::Poisoned)
    }
}

impl Session for CilikMemorySession {
    type Error = MemorySessionError;

    fn home_dc_id(&self) -> Result<i32, MemorySessionError> {
        Ok(self.data()?.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), MemorySessionError>> {
        Box::pin(async move {
            self.data()?.home_dc = dc_id;
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, MemorySessionError> {
        Ok(self.data()?.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), MemorySessionError>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.data()?
                .dc_options
                .insert(dc_option.id, dc_option.clone());
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, MemorySessionError>> {
        Box::pin(async move {
            let data = self.data()?;
            if let Some(info) = data.peer_infos.get(&peer) {
                return Ok(Some(info.clone()));
            }
            if peer == PeerId::self_user() {
                if let Some(self_info) = data
                    .peer_infos
                    .values()
                    .find(|p| matches!(p, PeerInfo::User { is_self: Some(true), .. }))
                {
                    return Ok(Some(self_info.clone()));
                }
            }
            Ok(None)
        })
    }

    fn peer_ref(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerRef>, MemorySessionError>> {
        Box::pin(async move {
            Ok(self
                .peer(peer)
                .await?
                .and_then(|info| info.auth().map(|auth| PeerRef { id: info.id(), auth })))
        })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), MemorySessionError>> {
        Box::pin(async move {
            self.data()?
                .peer_infos
                .entry(peer.id())
                .or_insert_with(|| peer.clone())
                .extend_info(&peer);
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, MemorySessionError>> {
        Box::pin(async move { Ok(self.data()?.updates_state.clone()) })
    }

    fn set_update_state(
        &self,
        update: UpdateState,
    ) -> BoxFuture<'_, Result<(), MemorySessionError>> {
        Box::pin(async move {
            let mut data = self.data()?;

            match update {
                UpdateState::All(updates_state) => {
                    data.updates_state = updates_state;
                }
                UpdateState::Primary { pts, date, seq } => {
                    data.updates_state.pts = pts;
                    data.updates_state.date = date;
                    data.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => {
                    data.updates_state.qts = qts;
                }
                UpdateState::Channel { id, pts } => {
                    data.updates_state.channels.retain(|c| c.id != id);
                    data.updates_state.channels.push(ChannelState { id, pts });
                }
            }

            Ok(())
        })
    }
}

/// Convert a decoded Kurigram/Pyrogram session into a ready-to-connect `grammers_session::SessionData`.
pub fn build_session_data(decoded: &DecodedKurigramSession) -> SessionData {
    let mut data = SessionData::default();
    data.home_dc = decoded.dc_id as i32;
    data.dc_options = telegram_dc_options(decoded.test_mode, decoded.dc_id, decoded.auth_key);
    if decoded.user_id > 0 {
        if let Some(uid) = i64::try_from(decoded.user_id).ok().filter(|&v| v > 0) {
            if let Some(pid) = PeerId::user(uid) {
                data.peer_infos.insert(
                    pid,
                    PeerInfo::User {
                        id: uid,
                        auth: None,
                        bot: Some(decoded.is_bot),
                        is_self: Some(true),
                    },
                );
            }
        }
    }
    data
}

/// Build an in-memory `grammers` session seeded with the migrated Kurigram `auth_key`.
pub fn memory_session_from_kurigram_string(
    session_string: &str,
) -> Result<(Arc<CilikMemorySession>, DecodedKurigramSession)> {
    let decoded = decode_kurigram_session(session_string)
        .context("Failed to decode Kurigram/Pyrogram session_string")?;
    let data = build_session_data(&decoded);
    let session = Arc::new(CilikMemorySession::from(data));
    Ok((session, decoded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_session::types::PeerAuth;
    use std::future::Future;
    use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

    fn block_on_ready<F: Future>(fut: F) -> F::Output {
        fn noop(_: *const ()) {}
        fn clone(p: *const ()) -> RawWaker {
            RawWaker::new(p, &VTABLE)
        }
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(fut);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("expected immediately ready future"),
        }
    }

    #[test]
    fn self_user_lookup_resolves_cached_self_peer() {
        block_on_ready(async {
            let sess = CilikMemorySession::default();
            sess.cache_peer(PeerInfo::User {
                id: 777000,
                auth: Some(PeerAuth::from_hash(123456789)),
                bot: Some(false),
                is_self: Some(true),
            })
            .await
            .unwrap();

            let self_peer = sess.peer(PeerId::self_user()).await.unwrap();
            assert!(matches!(
                self_peer,
                Some(PeerInfo::User {
                    id: 777000,
                    is_self: Some(true),
                    ..
                })
            ));

            let self_ref = sess.peer_ref(PeerId::self_user()).await.unwrap().unwrap();
            assert_eq!(self_ref.id, PeerId::user(777000).unwrap());
            assert_eq!(self_ref.auth.hash(), 123456789);
        });
    }
}

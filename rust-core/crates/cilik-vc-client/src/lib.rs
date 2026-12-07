use anyhow::{anyhow, Context, Result};
use grammers_client::Client;
use grammers_session::types::{PeerKind, PeerRef};
use grammers_tl_types as tl;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;
use tracing::info;

/// Rust IPC bridge to the standalone Python `ntgcalls` WebRTC sidecar.
/// Rust retains 100% ownership of the Telegram MTProto session — Python ONLY handles WebRTC media.
#[derive(Clone)]
pub struct VcSidecarClient {
    http: reqwest::Client,
    base_url: String,
    token: String,
}

#[derive(Serialize)]
struct CreateCallPayload<'a> {
    user_id: i64,
    chat_id: i64,
    media_path: &'a str,
}

#[derive(Deserialize)]
struct CreateCallResponse {
    ok: bool,
    join_params_json: String,
}

#[derive(Serialize)]
struct ConnectCallPayload<'a> {
    user_id: i64,
    chat_id: i64,
    sfu_params_json: &'a str,
}

#[derive(Serialize)]
struct LeaveCallPayload {
    user_id: i64,
    chat_id: i64,
}

#[derive(Debug, Deserialize)]
pub struct SidecarHealth {
    pub ok: bool,
    pub active_engines: usize,
    pub active_calls: usize,
}

impl VcSidecarClient {
    pub fn new(base_url: String, token: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .context("Failed to construct VC sidecar HTTP client")?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
        })
    }

    pub async fn health(&self) -> Result<SidecarHealth> {
        let resp = self
            .http
            .get(format!("{}/v1/health", self.base_url))
            .header("X-VC-Token", &self.token)
            .send()
            .await
            .context("VC sidecar unreachable")?
            .error_for_status()?;
        Ok(resp.json().await?)
    }

    /// Fetch the active `InputGroupCall` for a supergroup/channel or basic group.
    pub async fn resolve_group_call(
        &self,
        client: &Client,
        peer: PeerRef,
    ) -> Result<Option<tl::enums::InputGroupCall>> {
        match peer.id.kind() {
            PeerKind::Channel => {
                let tl::enums::messages::ChatFull::Full(full) = client
                    .invoke(&tl::functions::channels::GetFullChannel {
                        channel: peer.into(),
                    })
                    .await
                    .context("channels.GetFullChannel failed")?;
                match full.full_chat {
                    tl::enums::ChatFull::ChannelFull(cf) => Ok(cf.call),
                    _ => Ok(None),
                }
            }
            PeerKind::Chat => {
                let tl::enums::messages::ChatFull::Full(full) = client
                    .invoke(&tl::functions::messages::GetFullChat {
                        chat_id: peer.id.bare_id_unchecked(),
                    })
                    .await
                    .context("messages.GetFullChat failed")?;
                match full.full_chat {
                    tl::enums::ChatFull::Full(cf) => Ok(cf.call),
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }

    /// Pure MTProto: `.startvc` — start a new Group Voice Chat.
    pub async fn start_group_call(
        &self,
        client: &Client,
        peer: tl::enums::InputPeer,
        title: Option<String>,
    ) -> Result<()> {
        let random_id: i32 = rand::rng().random();
        let req = tl::functions::phone::CreateGroupCall {
            rtmp_stream: false,
            peer,
            random_id,
            title,
            schedule_date: None,
        };
        client.invoke(&req).await.context("phone.CreateGroupCall failed")?;
        Ok(())
    }

    /// Pure MTProto: `.stopvc` — end an active Group Voice Chat.
    pub async fn stop_group_call(
        &self,
        client: &Client,
        call: tl::enums::InputGroupCall,
    ) -> Result<()> {
        let req = tl::functions::phone::DiscardGroupCall { call };
        client.invoke(&req).await.context("phone.DiscardGroupCall failed")?;
        Ok(())
    }

    /// Pure MTProto: `.vctitle` — rename an active Group Voice Chat.
    pub async fn edit_group_call_title(
        &self,
        client: &Client,
        call: tl::enums::InputGroupCall,
        title: String,
    ) -> Result<()> {
        let req = tl::functions::phone::EditGroupCallTitle { call, title };
        client.invoke(&req).await.context("phone.EditGroupCallTitle failed")?;
        Ok(())
    }

    /// Hybrid `.joinvc` / `.runyek` / `.gbut`:
    /// 1) Ask Python `ntgcalls` sidecar for local WebRTC join JSON
    /// 2) Send `phone.JoinGroupCall` from Rust MTProto (zero AUTH_KEY_DUPLICATED)
    /// 3) Extract SFU transport JSON from Telegram Updates and feed back to `ntgcalls`
    pub async fn join_voice_chat(
        &self,
        client: &Client,
        user_id: i64,
        chat_id: i64,
        call: tl::enums::InputGroupCall,
        join_as: tl::enums::InputPeer,
        media_path: &Path,
    ) -> Result<()> {
        // Resolve relative RESOURCES_DIR (e.g. `./resources/cilikvc.mp3`) to an absolute path
        // because `cilik-vc.service` runs in `/opt/cilik-v2/vc-sidecar` while `cilik-server` runs in `/opt/cilik-v2`!
        let abs_media = std::fs::canonicalize(media_path).unwrap_or_else(|_| {
            if media_path.is_relative() {
                std::env::current_dir()
                    .map(|cwd| cwd.join(media_path))
                    .unwrap_or_else(|_| media_path.to_path_buf())
            } else {
                media_path.to_path_buf()
            }
        });
        let media_str = abs_media
            .to_str()
            .ok_or_else(|| anyhow!("Invalid UTF-8 media path"))?;

        // Step 1: Request local WebRTC parameters from sidecar
        let resp = self
            .http
            .post(format!("{}/v1/calls/create", self.base_url))
            .header("X-VC-Token", &self.token)
            .json(&CreateCallPayload {
                user_id,
                chat_id,
                media_path: media_str,
            })
            .send()
            .await
            .context("Failed calling VC sidecar /v1/calls/create")?;
        let resp = ensure_sidecar_ok(resp, "/v1/calls/create").await?;
        let create_resp: CreateCallResponse = resp.json().await?;

        if !create_resp.ok {
            return Err(anyhow!("VC sidecar failed to create call parameters"));
        }

        // Step 2: Invoke Telegram phone.JoinGroupCall on Rust's MTProto connection
        let updates = match client
            .invoke(&tl::functions::phone::JoinGroupCall {
                muted: false,
                video_stopped: true,
                call,
                join_as,
                invite_hash: None,
                public_key: None,
                block: None,
                params: tl::enums::DataJson::Json(tl::types::DataJson {
                    data: create_resp.join_params_json,
                }),
            })
            .await
        {
            Ok(u) => u,
            Err(e) => {
                let _ = self.cleanup_sidecar_call(user_id, chat_id).await;
                return Err(anyhow!("phone.JoinGroupCall failed: {e}"));
            }
        };

        // Step 3: Extract Telegram's SFU JSON payload from Updates
        let Some(sfu_json) = extract_group_call_params(&updates) else {
            let _ = self.cleanup_sidecar_call(user_id, chat_id).await;
            return Err(anyhow!("Telegram did not return group call transport params"));
        };

        // Step 4: Connect WebRTC stream in sidecar
        let connect_resp = self
            .http
            .post(format!("{}/v1/calls/connect", self.base_url))
            .header("X-VC-Token", &self.token)
            .json(&ConnectCallPayload {
                user_id,
                chat_id,
                sfu_params_json: &sfu_json,
            })
            .send()
            .await
            .context("Failed calling VC sidecar /v1/calls/connect")?;
        if let Err(e) = ensure_sidecar_ok(connect_resp, "/v1/calls/connect").await {
            let _ = self.cleanup_sidecar_call(user_id, chat_id).await;
            return Err(e);
        }

        info!(user_id, chat_id, "Hybrid Voice Chat connected successfully");
        Ok(())
    }

    async fn cleanup_sidecar_call(&self, user_id: i64, chat_id: i64) {
        let _ = self
            .http
            .post(format!("{}/v1/calls/leave", self.base_url))
            .header("X-VC-Token", &self.token)
            .json(&LeaveCallPayload { user_id, chat_id })
            .send()
            .await;
    }

    /// Hybrid `.leavevc` / `.turun`: stop WebRTC stream + invoke `phone.LeaveGroupCall`.
    pub async fn leave_voice_chat(
        &self,
        client: &Client,
        user_id: i64,
        chat_id: i64,
        call: Option<tl::enums::InputGroupCall>,
    ) -> Result<()> {
        let _ = self
            .http
            .post(format!("{}/v1/calls/leave", self.base_url))
            .header("X-VC-Token", &self.token)
            .json(&LeaveCallPayload { user_id, chat_id })
            .send()
            .await;

        if let Some(group_call) = call {
            let _ = client
                .invoke(&tl::functions::phone::LeaveGroupCall {
                    call: group_call,
                    source: 0,
                })
                .await;
        }
        Ok(())
    }

    /// Activate CilikAI voice assistant loop inside the isolated `vc-sidecar`.
    pub async fn start_cilikai(&self, user_id: i64, chat_id: i64) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/v1/calls/cilikai/start", self.base_url))
            .header("X-VC-Token", &self.token)
            .json(&LeaveCallPayload { user_id, chat_id })
            .send()
            .await
            .context("Failed calling VC sidecar /v1/calls/cilikai/start")?;
        ensure_sidecar_ok(resp, "/v1/calls/cilikai/start").await?;
        Ok(())
    }

    /// Stop CilikAI voice assistant loop inside `vc-sidecar`.
    pub async fn stop_cilikai(&self, user_id: i64, chat_id: i64) -> Result<()> {
        let _ = self
            .http
            .post(format!("{}/v1/calls/cilikai/stop", self.base_url))
            .header("X-VC-Token", &self.token)
            .json(&LeaveCallPayload { user_id, chat_id })
            .send()
            .await;
        Ok(())
    }

    /// Ask CilikAI a question directly and play the AI voice response into the active VC.
    pub async fn ask_cilikai(&self, user_id: i64, chat_id: i64, query: &str) -> Result<String> {
        let resp = self
            .http
            .post(format!("{}/v1/calls/cilikai/ask", self.base_url))
            .header("X-VC-Token", &self.token)
            .json(&serde_json::json!({
                "user_id": user_id,
                "chat_id": chat_id,
                "query": query
            }))
            .send()
            .await
            .context("Failed calling VC sidecar /v1/calls/cilikai/ask")?;
        let resp = ensure_sidecar_ok(resp, "/v1/calls/cilikai/ask").await?;
        let val: serde_json::Value = resp.json().await?;
        Ok(val
            .get("answer")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string())
    }
}

async fn ensure_sidecar_ok(resp: reqwest::Response, endpoint: &str) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("detail").and_then(|d| d.as_str()).map(String::from))
        .unwrap_or_else(|| body.trim().to_string());
    if detail.is_empty() {
        Err(anyhow!("VC sidecar rejected {endpoint} (HTTP {status})"))
    } else {
        Err(anyhow!("VC sidecar rejected {endpoint} (HTTP {status}): {detail}"))
    }
}

/// Extract `UpdateGroupCallConnection.params.data` JSON from Telegram `Updates`.
fn extract_group_call_params(updates: &tl::enums::Updates) -> Option<String> {
    let list = match updates {
        tl::enums::Updates::Updates(u) => &u.updates,
        tl::enums::Updates::Combined(u) => &u.updates,
        _ => return None,
    };

    for upd in list {
        if let tl::enums::Update::GroupCallConnection(conn) = upd {
            let tl::enums::DataJson::Json(json) = &conn.params;
            return Some(json.data.clone());
        }
    }
    None
}

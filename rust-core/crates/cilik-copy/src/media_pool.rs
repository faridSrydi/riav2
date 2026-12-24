use anyhow::{anyhow, Result};
use dashmap::DashMap;
use grammers_client::Client;
use grammers_mtproto::{mtp, transport};
use grammers_mtsender::{
    connect as connect_new_auth, InvocationError, RpcError, Sender, ServerAddr,
};
use grammers_session::storages::{erase, ErasedSession};
use grammers_session::types::{DcOption, PeerRef};
use grammers_session::Session;
use grammers_tl_types as tl;
use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Maximum idle time to keep a warm dedicated media socket before closing it.
/// Because each socket has a live background `sender.step()` loop answering pings & server Fin/Rst,
/// warm sockets stay healthy across consecutive `.copy` / `.mcopy` commands.
const MAX_IDLE_SOCKET_AGE: Duration = Duration::from_secs(45);
/// Maximum cached warm sockets per DC per active userbot.
const MAX_IDLE_SOCKETS_PER_DC: usize = 6;
/// Handshake timeout when establishing a new TCP + MTProto `InitConnection` media socket.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

pub type GetFileCall = tl::functions::InvokeWithoutUpdates<tl::functions::upload::GetFile>;
pub type SaveBigPartCall =
    tl::functions::InvokeWithoutUpdates<tl::functions::upload::SaveBigFilePart>;
pub type SaveSmallPartCall =
    tl::functions::InvokeWithoutUpdates<tl::functions::upload::SaveFilePart>;
type ExportAuthCall = tl::functions::InvokeWithoutUpdates<tl::functions::auth::ExportAuthorization>;
type ImportAuthCall = tl::functions::InvokeWithoutUpdates<tl::functions::auth::ImportAuthorization>;

enum MediaDriverCmd {
    GetFile {
        req: GetFileCall,
        tx: oneshot::Sender<std::result::Result<tl::enums::upload::File, InvocationError>>,
    },
    SaveBigPart {
        req: Arc<SaveBigPartCall>,
        tx: oneshot::Sender<std::result::Result<bool, InvocationError>>,
    },
    SaveSmallPart {
        req: Arc<SaveSmallPartCall>,
        tx: oneshot::Sender<std::result::Result<bool, InvocationError>>,
    },
    ExportAuth {
        req: ExportAuthCall,
        tx: oneshot::Sender<
            std::result::Result<tl::enums::auth::ExportedAuthorization, InvocationError>,
        >,
    },
    ImportAuth {
        req: ImportAuthCall,
        tx: oneshot::Sender<std::result::Result<tl::enums::auth::Authorization, InvocationError>>,
    },
}

/// A dedicated single-stream MTProto TCP socket built specifically for high-throughput media chunks
/// (100% matching Pyrogram's `Session(is_media=True)` architecture in Rust):
/// - Initialized with `InvokeWithoutUpdates` + `compression_threshold(None)`:
///   * Zero wasted CPU gzipping incompressible 512 KiB video chunks.
///   * Telegram's server never routes incoming chat `Updates` to this socket.
/// - Continuously driven by its own background `sender.step()` task while idle so keepalive pings,
///   server salts, and server disconnects are handled in real time.
/// - Strictly 1 in-flight chunk per socket: on any timeout or I/O error, `disconnect()` aborts the
///   driver task and closes the OS TCP socket immediately (0 zombie queued chunks possible).
pub struct DedicatedMediaSocket {
    dc_id: i32,
    cmd_tx: mpsc::UnboundedSender<MediaDriverCmd>,
    driver_task: JoinHandle<()>,
}

impl DedicatedMediaSocket {
    pub fn dc_id(&self) -> i32 {
        self.dc_id
    }

    pub fn is_alive(&self) -> bool {
        !self.cmd_tx.is_closed() && !self.driver_task.is_finished()
    }

    pub async fn get_file(
        &mut self,
        query: tl::functions::upload::GetFile,
    ) -> std::result::Result<tl::enums::upload::File, InvocationError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(MediaDriverCmd::GetFile {
                req: tl::functions::InvokeWithoutUpdates { query },
                tx,
            })
            .map_err(|_| InvocationError::Dropped("media socket driver closed"))?;
        rx.await
            .map_err(|_| InvocationError::Dropped("media socket driver exited"))?
    }

    pub async fn save_big_part(
        &mut self,
        req: Arc<SaveBigPartCall>,
    ) -> std::result::Result<bool, InvocationError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(MediaDriverCmd::SaveBigPart { req, tx })
            .map_err(|_| InvocationError::Dropped("media socket driver closed"))?;
        rx.await
            .map_err(|_| InvocationError::Dropped("media socket driver exited"))?
    }

    pub async fn save_small_part(
        &mut self,
        req: Arc<SaveSmallPartCall>,
    ) -> std::result::Result<bool, InvocationError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(MediaDriverCmd::SaveSmallPart { req, tx })
            .map_err(|_| InvocationError::Dropped("media socket driver closed"))?;
        rx.await
            .map_err(|_| InvocationError::Dropped("media socket driver exited"))?
    }

    pub async fn export_auth(
        &mut self,
        dc_id: i32,
    ) -> std::result::Result<tl::enums::auth::ExportedAuthorization, InvocationError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(MediaDriverCmd::ExportAuth {
                req: tl::functions::InvokeWithoutUpdates {
                    query: tl::functions::auth::ExportAuthorization { dc_id },
                },
                tx,
            })
            .map_err(|_| InvocationError::Dropped("media socket driver closed"))?;
        rx.await
            .map_err(|_| InvocationError::Dropped("media socket driver exited"))?
    }

    pub async fn import_auth(
        &mut self,
        id: i64,
        bytes: Vec<u8>,
    ) -> std::result::Result<tl::enums::auth::Authorization, InvocationError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(MediaDriverCmd::ImportAuth {
                req: tl::functions::InvokeWithoutUpdates {
                    query: tl::functions::auth::ImportAuthorization { id, bytes },
                },
                tx,
            })
            .map_err(|_| InvocationError::Dropped("media socket driver closed"))?;
        rx.await
            .map_err(|_| InvocationError::Dropped("media socket driver exited"))?
    }

    /// Hard-close this media socket immediately (aborts the background `Sender` task, dropping `TcpStream`).
    pub async fn disconnect(self) {
        self.driver_task.abort();
    }
}

impl Drop for DedicatedMediaSocket {
    fn drop(&mut self) {
        self.driver_task.abort();
    }
}

struct IdleSocket {
    socket: DedicatedMediaSocket,
    parked_at: Instant,
}

/// Per-userbot media connection pool, per-user concurrency guard, & cross-DC authorization manager.
#[derive(Clone)]
pub struct MediaClientContext {
    user_id: i64,
    session: Arc<ErasedSession>,
    api_id: i32,
    /// Limits each single user account to at most 2 heavy multi-socket transfers at once (queuing the
    /// rest in order) so back-to-back `.copy` commands never trigger Telegram `429 Too Many Connections`.
    user_transfer_sem: Arc< tokio::sync::Semaphore >,
    dc_auth_locks: Arc<DashMap<i32, Arc<Mutex<()>>>>,
    authorized_dcs: Arc<Mutex<HashSet<i32>>>,
    idle_sockets: Arc<DashMap<i32, Arc<Mutex<Vec<IdleSocket>>>>>,
    channel_peer_cache: Arc<DashMap<i64, PeerRef>>,
    closed: CancellationToken,
}

impl MediaClientContext {
    pub fn new<S>(user_id: i64, session: Arc<S>, api_id: i32) -> Self
    where
        S: Session + Sized,
        S::Error: std::error::Error + Send + Sync + 'static,
    {
        let erased = erase(session);
        let home_dc = erased.home_dc_id().unwrap_or(5);
        let mut initial_auth = HashSet::new();
        if home_dc > 0 {
            initial_auth.insert(home_dc);
        }
        Self {
            user_id,
            session: erased,
            api_id,
            user_transfer_sem: Arc::new(tokio::sync::Semaphore::new(2)),
            dc_auth_locks: Arc::new(DashMap::new()),
            authorized_dcs: Arc::new(Mutex::new(initial_auth)),
            idle_sockets: Arc::new(DashMap::new()),
            channel_peer_cache: Arc::new(DashMap::new()),
            closed: CancellationToken::new(),
        }
    }

    pub fn cached_channel_peer(&self, channel_id: i64) -> Option<PeerRef> {
        self.channel_peer_cache.get(&channel_id).map(|e| *e.value())
    }

    pub fn cache_channel_peer(&self, channel_id: i64, peer_ref: PeerRef) {
        self.channel_peer_cache.insert(channel_id, peer_ref);
    }

    pub fn invalidate_channel_peer(&self, channel_id: i64) {
        self.channel_peer_cache.remove(&channel_id);
    }

    pub fn user_id(&self) -> i64 {
        self.user_id
    }

    pub fn home_dc_id(&self) -> i32 {
        self.session.home_dc_id().unwrap_or(5).max(1)
    }

    pub fn user_semaphore(&self) -> Arc<tokio::sync::Semaphore> {
        Arc::clone(&self.user_transfer_sem)
    }

    /// Close and drain all pooled idle media sockets when a userbot client shuts down.
    pub async fn shutdown(&self) {
        self.closed.cancel();
        let buckets: Vec<Arc<Mutex<Vec<IdleSocket>>>> = self
            .idle_sockets
            .iter()
            .map(|e| Arc::clone(e.value()))
            .collect();
        self.idle_sockets.clear();
        for bucket in buckets {
            let mut list = bucket.lock().await;
            for item in list.drain(..) {
                item.socket.disconnect().await;
            }
        }
    }

    fn dc_lock(&self, dc_id: i32) -> Arc<Mutex<()>> {
        self.dc_auth_locks
            .entry(dc_id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn idle_bucket(&self, dc_id: i32) -> Arc<Mutex<Vec<IdleSocket>>> {
        self.idle_sockets
            .entry(dc_id)
            .or_insert_with(|| Arc::new(Mutex::new(Vec::new())))
            .clone()
    }

    /// Return a healthy, completely idle `DedicatedMediaSocket` to the warm pool for reuse.
    pub async fn checkin_clean_socket(&self, socket: DedicatedMediaSocket) {
        if self.closed.is_cancelled() || !socket.is_alive() {
            socket.disconnect().await;
            return;
        }
        let dc_id = socket.dc_id;
        let bucket = self.idle_bucket(dc_id);
        let mut list = bucket.lock().await;

        let mut expired: Vec<DedicatedMediaSocket> = Vec::new();
        let mut fresh: Vec<IdleSocket> = Vec::with_capacity(list.len() + 1);
        for item in list.drain(..) {
            if item.parked_at.elapsed() <= MAX_IDLE_SOCKET_AGE && item.socket.is_alive() {
                fresh.push(item);
            } else {
                expired.push(item.socket);
            }
        }

        if fresh.len() < MAX_IDLE_SOCKETS_PER_DC {
            fresh.push(IdleSocket {
                socket,
                parked_at: Instant::now(),
            });
            *list = fresh;
        } else {
            *list = fresh;
            drop(list);
            socket.disconnect().await;
            for old in expired {
                old.disconnect().await;
            }
            return;
        }
        drop(list);

        for old in expired {
            old.disconnect().await;
        }
    }

    /// Obtain a live, `InvokeWithoutUpdates`-initialized, no-gzip `DedicatedMediaSocket` for `requested_dc`.
    pub async fn checkout_socket(
        &self,
        client: &Client,
        requested_dc: i32,
        cancel: &CancellationToken,
    ) -> Result<DedicatedMediaSocket> {
        if self.closed.is_cancelled() || cancel.is_cancelled() {
            return Err(anyhow!("Dibatalkan."));
        }
        let home_dc = self.home_dc_id();
        let target_dc = if requested_dc > 0 {
            requested_dc
        } else {
            home_dc
        };

        // 1. Pop a live warm socket from the idle pool if available
        let bucket = self.idle_bucket(target_dc);
        let mut warm: Option<DedicatedMediaSocket> = None;
        let mut stale: Vec<DedicatedMediaSocket> = Vec::new();
        {
            let mut list = bucket.lock().await;
            while let Some(item) = list.pop() {
                if item.parked_at.elapsed() <= MAX_IDLE_SOCKET_AGE && item.socket.is_alive() {
                    warm = Some(item.socket);
                    break;
                } else {
                    stale.push(item.socket);
                }
            }
        }
        for old in stale {
            old.disconnect().await;
        }

        let mut sock = match warm {
            Some(s) => s,
            None => self.open_fresh_socket(target_dc, cancel).await?,
        };

        // 2. Ensure foreign DC has user authorization imported onto its `auth_key`
        if target_dc != home_dc {
            if let Err(e) = self
                .ensure_foreign_dc_authorized(client, target_dc, &mut sock, false, cancel)
                .await
            {
                sock.disconnect().await;
                return Err(e);
            }
        }

        Ok(sock)
    }

    /// Force a fresh `ExportAuthorization` + `ImportAuthorization` onto `target_dc` when Telegram
    /// reports `401 AUTH_KEY_UNREGISTERED` on a foreign media datacenter.
    pub async fn reauthorize_foreign_dc(
        &self,
        client: &Client,
        target_dc: i32,
        sock: &mut DedicatedMediaSocket,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let home_dc = self.home_dc_id();
        if target_dc <= 0 || target_dc == home_dc {
            return Ok(());
        }
        self.ensure_foreign_dc_authorized(client, target_dc, sock, true, cancel)
            .await
    }

    /// Wipe a stale/corrupted foreign DC `auth_key` (never touches `home_dc`) so the next socket
    /// checkout performs a fresh DH key exchange + authorization import.
    pub async fn invalidate_foreign_dc_key(&self, target_dc: i32) {
        let home_dc = self.home_dc_id();
        if target_dc <= 0 || target_dc == home_dc {
            return;
        }
        self.authorized_dcs.lock().await.remove(&target_dc);
        if let Some(bucket) = self.idle_sockets.get(&target_dc).map(|e| Arc::clone(e.value())) {
            let mut list = bucket.lock().await;
            for item in list.drain(..) {
                item.socket.disconnect().await;
            }
        }
        if let Ok(mut dc_opt) = self.resolve_dc_option(target_dc) {
            dc_opt.auth_key = None;
            let _ = self.session.set_dc_option(&dc_opt).await;
        }
    }

    async fn open_fresh_socket(
        &self,
        target_dc: i32,
        cancel: &CancellationToken,
    ) -> Result<DedicatedMediaSocket> {
        let mut dc_opt = self.resolve_dc_option(target_dc)?;

        if dc_opt.auth_key.is_none() {
            let lock = self.dc_lock(target_dc);
            let _guard = tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                g = lock.lock() => g,
            };
            dc_opt = self.resolve_dc_option(target_dc)?;
            if dc_opt.auth_key.is_none() {
                let fresh_key = self.generate_and_store_dc_key(&mut dc_opt, cancel).await?;
                dc_opt.auth_key = Some(fresh_key);
                self.authorized_dcs.lock().await.remove(&target_dc);
            }
        }

        let auth_key = dc_opt
            .auth_key
            .ok_or_else(|| anyhow!("Missing auth_key for DC {target_dc}"))?;
        let addr = ServerAddr::Tcp {
            address: dc_opt.ipv4.into(),
        };

        match self
            .connect_encrypted_no_gzip(target_dc, addr.clone(), auth_key, cancel)
            .await
        {
            Ok(sock) => Ok(sock),
            Err(ConnectOutcomeErr::AuthKey404) => {
                warn!(
                    user_id = self.user_id,
                    target_dc,
                    "DC returned transport 404 on media socket — regenerating auth_key"
                );
                let lock = self.dc_lock(target_dc);
                let _guard = tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                    g = lock.lock() => g,
                };
                self.authorized_dcs.lock().await.remove(&target_dc);
                let mut refreshed_opt = self.resolve_dc_option(target_dc)?;
                let fresh_key = if refreshed_opt.auth_key != Some(auth_key)
                    && refreshed_opt.auth_key.is_some()
                {
                    refreshed_opt.auth_key.unwrap()
                } else {
                    self.generate_and_store_dc_key(&mut refreshed_opt, cancel)
                        .await?
                };
                self.connect_encrypted_no_gzip(target_dc, addr, fresh_key, cancel)
                    .await
                    .map_err(|e| e.into_anyhow())
            }
            Err(e) => Err(e.into_anyhow()),
        }
    }

    async fn generate_and_store_dc_key(
        &self,
        dc_opt: &mut DcOption,
        cancel: &CancellationToken,
    ) -> Result<[u8; 256]> {
        let addr = ServerAddr::Tcp {
            address: dc_opt.ipv4.into(),
        };
        info!(
            user_id = self.user_id,
            dc_id = dc_opt.id,
            "Generating permanent MTProto media auth_key for foreign DC"
        );
        let gen_fut = tokio::time::timeout(
            CONNECT_TIMEOUT,
            connect_new_auth(transport::Full::new(), addr),
        );
        let mut temp_sender = tokio::select! {
            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
            res = gen_fut => res
                .map_err(|_| anyhow!("Timeout membuat auth_key ke DC {}", dc_opt.id))?
                .map_err(|e| anyhow!("Gagal membuat auth_key ke DC {}: {e}", dc_opt.id))?,
        };
        let key = temp_sender.auth_key();
        let _ = temp_sender.disconnect().await;
        dc_opt.auth_key = Some(key);
        self.session
            .set_dc_option(dc_opt)
            .await
            .map_err(|e| anyhow!("Gagal menyimpan dc_option DC {}: {e}", dc_opt.id))?;
        Ok(key)
    }

    async fn connect_encrypted_no_gzip(
        &self,
        dc_id: i32,
        addr: ServerAddr,
        auth_key: [u8; 256],
        cancel: &CancellationToken,
    ) -> std::result::Result<DedicatedMediaSocket, ConnectOutcomeErr> {
        let mtp = mtp::Encrypted::build()
            .compression_threshold(None)
            .finish(auth_key);

        let tcp_fut = tokio::time::timeout(
            CONNECT_TIMEOUT,
            Sender::connect(transport::Full::new(), mtp, addr),
        );
        let mut sender = tokio::select! {
            _ = cancel.cancelled() => return Err(ConnectOutcomeErr::Other(anyhow!("Dibatalkan."))),
            res = tcp_fut => match res {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => return Err(ConnectOutcomeErr::Other(anyhow!("Gagal koneksi TCP ke DC {dc_id}: {e}"))),
                Err(_) => return Err(ConnectOutcomeErr::Other(anyhow!("Timeout koneksi TCP ke DC {dc_id}"))),
            }
        };

        // Initialize as a dedicated no-updates media session (`InvokeWithoutUpdates`, identical to Pyrogram `is_media=True`)
        let init_req = tl::functions::InvokeWithLayer {
            layer: tl::LAYER,
            query: tl::functions::InitConnection {
                api_id: self.api_id,
                device_model: "Cilik Media Engine".to_string(),
                system_version: "Linux 64-bit".to_string(),
                app_version: "2.1.0".to_string(),
                system_lang_code: "en".to_string(),
                lang_pack: String::new(),
                lang_code: "en".to_string(),
                proxy: None,
                params: None,
                query: tl::functions::InvokeWithoutUpdates {
                    query: tl::functions::help::GetConfig {},
                },
            },
        };

        let init_fut = tokio::time::timeout(CONNECT_TIMEOUT, sender.invoke(&init_req));
        let init_res = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = sender.disconnect().await;
                return Err(ConnectOutcomeErr::Other(anyhow!("Dibatalkan.")));
            }
            r = init_fut => r,
        };

        match init_res {
            Ok(Ok(_config)) => {
                let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<MediaDriverCmd>();
                let driver_task = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            step = sender.step() => {
                                if step.is_err() {
                                    break;
                                }
                            }
                            maybe_cmd = cmd_rx.recv() => {
                                match maybe_cmd {
                                    Some(MediaDriverCmd::GetFile { req, tx }) => {
                                        let r = sender.invoke(&req).await;
                                        let failed_io = is_fatal_socket_err(&r);
                                        let _ = tx.send(r);
                                        if failed_io {
                                            break;
                                        }
                                    }
                                    Some(MediaDriverCmd::SaveBigPart { req, tx }) => {
                                        let r = sender.invoke(&*req).await;
                                        let failed_io = is_fatal_socket_err(&r);
                                        let _ = tx.send(r);
                                        if failed_io {
                                            break;
                                        }
                                    }
                                    Some(MediaDriverCmd::SaveSmallPart { req, tx }) => {
                                        let r = sender.invoke(&*req).await;
                                        let failed_io = is_fatal_socket_err(&r);
                                        let _ = tx.send(r);
                                        if failed_io {
                                            break;
                                        }
                                    }
                                    Some(MediaDriverCmd::ExportAuth { req, tx }) => {
                                        let r = sender.invoke(&req).await;
                                        let failed_io = is_fatal_socket_err(&r);
                                        let _ = tx.send(r);
                                        if failed_io {
                                            break;
                                        }
                                    }
                                    Some(MediaDriverCmd::ImportAuth { req, tx }) => {
                                        let r = sender.invoke(&req).await;
                                        let failed_io = is_fatal_socket_err(&r);
                                        let _ = tx.send(r);
                                        if failed_io {
                                            break;
                                        }
                                    }
                                    None => {
                                        let _ = sender.disconnect().await;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                });
                Ok(DedicatedMediaSocket {
                    dc_id,
                    cmd_tx,
                    driver_task,
                })
            }
            Ok(Err(InvocationError::Transport(transport::Error::BadStatus { status: 404 }))) => {
                let _ = sender.disconnect().await;
                Err(ConnectOutcomeErr::AuthKey404)
            }
            Ok(Err(e)) => {
                let _ = sender.disconnect().await;
                Err(ConnectOutcomeErr::Other(anyhow!(
                    "InitConnection ke DC {dc_id} gagal: {e}"
                )))
            }
            Err(_) => {
                let _ = sender.disconnect().await;
                Err(ConnectOutcomeErr::Other(anyhow!(
                    "Timeout InitConnection ke DC {dc_id}"
                )))
            }
        }
    }

    async fn ensure_foreign_dc_authorized(
        &self,
        client: &Client,
        target_dc: i32,
        target_sock: &mut DedicatedMediaSocket,
        force_reimport: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if !force_reimport && self.authorized_dcs.lock().await.contains(&target_dc) {
            return Ok(());
        }

        let lock = self.dc_lock(target_dc);
        let _guard = tokio::select! {
            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
            g = lock.lock() => g,
        };

        if force_reimport {
            self.authorized_dcs.lock().await.remove(&target_dc);
        } else if self.authorized_dcs.lock().await.contains(&target_dc) {
            return Ok(());
        }

        let exported = match self.export_auth_from_home_dc(client, target_dc, cancel).await {
            Ok(Some(exp)) => exp,
            Ok(None) => {
                self.authorized_dcs.lock().await.insert(target_dc);
                return Ok(());
            }
            Err(e) => return Err(e),
        };

        let import_res = tokio::select! {
            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
            r = tokio::time::timeout(
                CONNECT_TIMEOUT,
                target_sock.import_auth(exported.id, exported.bytes),
            ) => r,
        };

        match import_res {
            Ok(Ok(_)) => {
                self.authorized_dcs.lock().await.insert(target_dc);
                debug!(
                    user_id = self.user_id,
                    target_dc,
                    "Imported cross-DC media authorization onto dedicated socket pool"
                );
                Ok(())
            }
            Ok(Err(e)) => Err(anyhow!(
                "auth.importAuthorization(dc={target_dc}) gagal: {e}"
            )),
            Err(_) => Err(anyhow!(
                "Timeout auth.importAuthorization pada DC {target_dc}"
            )),
        }
    }

    async fn export_auth_from_home_dc(
        &self,
        client: &Client,
        target_dc: i32,
        cancel: &CancellationToken,
    ) -> Result<Option<tl::types::auth::ExportedAuthorization>> {
        let home_dc = self.home_dc_id();

        for attempt in 0..4usize {
            if cancel.is_cancelled() {
                return Err(anyhow!("Dibatalkan."));
            }

            let mut warm_home: Option<DedicatedMediaSocket> = None;
            {
                let bucket = self.idle_bucket(home_dc);
                let mut list = bucket.lock().await;
                while let Some(item) = list.pop() {
                    if item.parked_at.elapsed() <= MAX_IDLE_SOCKET_AGE && item.socket.is_alive() {
                        warm_home = Some(item.socket);
                        break;
                    } else {
                        item.socket.disconnect().await;
                    }
                }
            }
            let home_sock_res = match warm_home {
                Some(s) => Ok(s),
                None => self.open_fresh_socket(home_dc, cancel).await,
            };

            let res = if let Ok(mut home_sock) = home_sock_res {
                let r =
                    tokio::time::timeout(CONNECT_TIMEOUT, home_sock.export_auth(target_dc)).await;
                if matches!(r, Ok(Ok(_)) | Ok(Err(InvocationError::Rpc(_)))) {
                    self.checkin_clean_socket(home_sock).await;
                } else {
                    home_sock.disconnect().await;
                }
                r
            } else {
                let req = tl::functions::auth::ExportAuthorization { dc_id: target_dc };
                tokio::time::timeout(CONNECT_TIMEOUT, client.invoke(&req)).await
            };

            match res {
                Ok(Ok(tl::enums::auth::ExportedAuthorization::Authorization(auth))) => {
                    return Ok(Some(auth));
                }
                Ok(Err(InvocationError::Rpc(RpcError {
                    ref name, value, ..
                }))) => {
                    if name == "DC_ID_INVALID" || name == "USER_MIGRATE" {
                        return Ok(None);
                    }
                    if (name == "FLOOD_WAIT" || name == "FLOOD_PREMIUM_WAIT") && attempt < 3 {
                        let secs = value.unwrap_or(3).min(120) as u64 + 1;
                        warn!(
                            user_id = self.user_id,
                            target_dc,
                            wait_secs = secs,
                            "FloodWait on auth.exportAuthorization, sleeping"
                        );
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                            _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
                        }
                        continue;
                    }
                    return Err(anyhow!(
                        "auth.exportAuthorization(dc={target_dc}) ditolak: {name} ({value:?})"
                    ));
                }
                Ok(Err(e)) => {
                    if attempt + 1 >= 4 {
                        return Err(anyhow!(
                            "auth.exportAuthorization(dc={target_dc}) gagal: {e}"
                        ));
                    }
                }
                Err(_) => {
                    if attempt + 1 >= 4 {
                        return Err(anyhow!(
                            "Timeout auth.exportAuthorization(dc={target_dc})"
                        ));
                    }
                }
            }

            tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                _ = tokio::time::sleep(Duration::from_millis(600 * (attempt as u64 + 1))) => {}
            }
        }
        Err(anyhow!("auth.exportAuthorization(dc={target_dc}) gagal."))
    }

    fn resolve_dc_option(&self, dc_id: i32) -> Result<DcOption> {
        if let Ok(Some(opt)) = self.session.dc_option(dc_id) {
            if opt.ipv4.port() > 0 {
                return Ok(opt);
            }
        }
        fallback_prod_dc_option(dc_id)
            .ok_or_else(|| anyhow!("Datacenter Telegram tidak dikenal: DC {dc_id}"))
    }
}

fn is_fatal_socket_err<T>(res: &std::result::Result<T, InvocationError>) -> bool {
    matches!(
        res,
        Err(InvocationError::Io(_))
            | Err(InvocationError::Transport(_))
            | Err(InvocationError::Deserialize(_))
            | Err(InvocationError::Dropped(_))
    )
}

enum ConnectOutcomeErr {
    AuthKey404,
    Other(anyhow::Error),
}

impl ConnectOutcomeErr {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::AuthKey404 => anyhow!("Transport 404 (auth_key tidak terdaftar di DC)"),
            Self::Other(e) => e,
        }
    }
}

fn fallback_prod_dc_option(dc_id: i32) -> Option<DcOption> {
    let (v4, v6): (Ipv4Addr, Ipv6Addr) = match dc_id {
        1 => (
            Ipv4Addr::new(149, 154, 175, 53),
            "2001:b28:f23d:f001::a".parse().ok()?,
        ),
        2 => (
            Ipv4Addr::new(149, 154, 167, 51),
            "2001:67c:4e8:f002::a".parse().ok()?,
        ),
        3 => (
            Ipv4Addr::new(149, 154, 175, 100),
            "2001:b28:f23d:f003::a".parse().ok()?,
        ),
        4 => (
            Ipv4Addr::new(149, 154, 167, 91),
            "2001:67c:4e8:f004::a".parse().ok()?,
        ),
        5 => (
            Ipv4Addr::new(91, 108, 56, 130),
            "2001:b28:f23f:f005::a".parse().ok()?,
        ),
        _ => return None,
    };
    Some(DcOption {
        id: dc_id,
        ipv4: SocketAddrV4::new(v4, 443),
        ipv6: SocketAddrV6::new(v6, 443, 0, 0),
        auth_key: None,
    })
}

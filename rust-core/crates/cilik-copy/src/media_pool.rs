use anyhow::{anyhow, Result};
use dashmap::DashMap;
use grammers_client::Client;
use grammers_mtproto::{connection, mtp, transport, MsgId, MAX_REQUEST_SIZE};
use grammers_mtsender::{
    connect as connect_new_auth, InvocationError, RpcError, ServerAddr,
};
use grammers_session::storages::{erase, ErasedSession};
use grammers_session::types::{DcOption, PeerRef};
use grammers_session::Session;
use grammers_tl_types::{self as tl, Deserializable, RemoteCall, Serializable};
use std::collections::HashSet;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::task::AbortHandle;
use tokio::time::{sleep_until, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Maximum idle time to keep a warm dedicated media socket before closing it.
const MAX_IDLE_SOCKET_AGE: Duration = Duration::from_secs(50);
/// Maximum cached warm sockets per DC per active userbot (allows 6–8 warm sockets ready at 0ms).
const MAX_IDLE_SOCKETS_PER_DC: usize = 10;
/// Handshake timeout when establishing a new TCP + MTProto `InitConnection` media socket.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Kernel TCP socket send & receive buffer target (4 MiB -> saturates cross-continent BDP!).
const TURBO_TCP_BUFFER_BYTES: u32 = 4 * 1024 * 1024;
/// Maximum simultaneous pipelined MTProto requests queued on a single `DedicatedMediaSocket`.
const MAX_SOCKET_IN_FLIGHT: usize = 6;
/// Minimum spacing between brand-new cold TCP handshakes to the same DC IP per user (prevents SYN/429 burst).
const COLD_DIAL_STAGGER: Duration = Duration::from_millis(35);
/// Keepalive ping interval & server disconnect delay.
const PING_DELAY: Duration = Duration::from_secs(55);
const NO_PING_DISCONNECT: i32 = 75;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_PING_ID: AtomicI64 = AtomicI64::new(0);

fn next_ping_id() -> i64 {
    let cur = NEXT_PING_ID.load(Ordering::Relaxed);
    if cur == 0 {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as i64;
        let _ = NEXT_PING_ID.compare_exchange(0, seed.max(1), Ordering::SeqCst, Ordering::SeqCst);
    }
    NEXT_PING_ID.fetch_add(1, Ordering::Relaxed)
}

pub type GetFileCall = tl::functions::InvokeWithoutUpdates<tl::functions::upload::GetFile>;
pub type SaveBigPartCall =
    tl::functions::InvokeWithoutUpdates<tl::functions::upload::SaveBigFilePart>;
pub type SaveSmallPartCall =
    tl::functions::InvokeWithoutUpdates<tl::functions::upload::SaveFilePart>;

struct RawRpcCmd {
    body: Vec<u8>,
    tx: oneshot::Sender<std::result::Result<Vec<u8>, InvocationError>>,
}

#[derive(Clone, Copy, Debug)]
struct MsgIdPair {
    msg_id: MsgId,
    container_msg_id: MsgId,
}

#[derive(Clone, Copy, Debug)]
enum ReqWireState {
    NotSerialized,
    Serialized(MsgIdPair),
    Sent(MsgIdPair),
}

struct InFlightReq {
    body: Vec<u8>,
    constructor_id: u32,
    state: ReqWireState,
    tx: oneshot::Sender<std::result::Result<Vec<u8>, InvocationError>>,
}

/// Custom Full-Duplex Multiplexed MTProto Driver built directly over `TcpStream` (`TCP_NODELAY = true` +
/// 4 MiB OS buffers) and `grammers_mtproto::connection::State<transport::Full, mtp::Encrypted>`:
/// - Supports **true in-socket request pipelining** (multiple `GetFile` or `SaveBigFilePart` requests in
///   flight concurrently on one TCP connection, eliminating 200ms cross-continent RTT dead-air!).
/// - Packs concurrent requests into a single MTProto `msg_container` automatically.
/// - Purges cancelled `NotSerialized` requests before they ever hit the wire.
/// - Never panics on out-of-order/early `Serialized` responses.
struct TurboConnDriver {
    stream: TcpStream,
    state: connection::State<transport::Full, mtp::Encrypted>,
    requests: Vec<InFlightReq>,
    in_flight_gauge: Arc<AtomicUsize>,
    next_ping: Instant,
}

impl TurboConnDriver {
    fn new(
        stream: TcpStream,
        mtp: mtp::Encrypted,
        in_flight_gauge: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            stream,
            state: connection::State::new(transport::Full::new(), mtp),
            requests: Vec::with_capacity(MAX_SOCKET_IN_FLIGHT + 2),
            in_flight_gauge,
            next_ping: Instant::now() + PING_DELAY,
        }
    }

    fn update_gauge(&self) {
        self.in_flight_gauge
            .store(self.requests.len(), Ordering::Relaxed);
    }

    fn enqueue_cmd(&mut self, cmd: RawRpcCmd) {
        if cmd.body.len() < 4 || cmd.body.len() > MAX_REQUEST_SIZE {
            let _ = cmd
                .tx
                .send(Err(InvocationError::Dropped("invalid request body size")));
            return;
        }
        let cid = u32::from_le_bytes([cmd.body[0], cmd.body[1], cmd.body[2], cmd.body[3]]);
        self.requests.push(InFlightReq {
            body: cmd.body,
            constructor_id: cid,
            state: ReqWireState::NotSerialized,
            tx: cmd.tx,
        });
        self.update_gauge();
    }

    fn enqueue_keepalive_ping(&mut self) {
        let body = tl::functions::PingDelayDisconnect {
            ping_id: next_ping_id(),
            disconnect_delay: NO_PING_DISCONNECT,
        }
        .to_bytes();
        let (tx, _rx) = oneshot::channel();
        self.enqueue_cmd(RawRpcCmd { body, tx });
        self.next_ping = Instant::now() + PING_DELAY;
    }

    fn try_fill_write(&mut self) {
        // Drop any NotSerialized request whose caller already cancelled before wire serialization
        self.requests
            .retain(|r| !matches!(r.state, ReqWireState::NotSerialized) || !r.tx.is_closed());
        self.update_gauge();

        if !self.state.can_buffer_requests() {
            return;
        }

        for req in self
            .requests
            .iter_mut()
            .filter(|r| matches!(r.state, ReqWireState::NotSerialized))
        {
            if let Some(msg_id) = self.state.buffer_request(&req.body) {
                req.state = ReqWireState::Serialized(MsgIdPair {
                    msg_id,
                    container_msg_id: msg_id,
                });
            } else {
                break;
            }
        }

        if let Some(container_msg_id) = self.state.pack_outgoing_buffer() {
            for req in self.requests.iter_mut() {
                if let ReqWireState::Serialized(ref mut pair) = req.state {
                    pair.container_msg_id = container_msg_id;
                }
            }
        }
    }

    fn on_net_write(&mut self, n: usize) -> std::result::Result<(), InvocationError> {
        if n == 0 {
            return Err(InvocationError::Io(io::Error::new(
                io::ErrorKind::WriteZero,
                "TCP socket write returned 0 bytes",
            )));
        }
        if self.state.handle_net_write(n) {
            for req in self.requests.iter_mut() {
                if let ReqWireState::Serialized(pair) = req.state {
                    req.state = ReqWireState::Sent(pair);
                }
            }
        }
        Ok(())
    }

    fn on_net_read(&mut self, n: usize) -> std::result::Result<(), InvocationError> {
        self.state.handle_net_read(n).map_err(InvocationError::Io)?;
        while let Some(unpacked) = self.state.unpack_next() {
            let events = unpacked.map_err(InvocationError::Deserialize)?;
            self.process_mtp_events(events)?;
        }
        self.update_gauge();
        Ok(())
    }

    fn pop_matching_request(&mut self, msg_id: MsgId) -> Option<InFlightReq> {
        for i in 0..self.requests.len() {
            match self.requests[i].state {
                ReqWireState::Sent(pair) | ReqWireState::Serialized(pair)
                    if pair.msg_id == msg_id =>
                {
                    return Some(self.requests.swap_remove(i));
                }
                _ => {}
            }
        }
        None
    }

    fn process_mtp_events(
        &mut self,
        events: Vec<mtp::Deserialization>,
    ) -> std::result::Result<(), InvocationError> {
        for ev in events {
            match ev {
                mtp::Deserialization::RpcResult(res) => {
                    if let Some(req) = self.pop_matching_request(res.msg_id) {
                        let _ = req.tx.send(Ok(res.body));
                    }
                }
                mtp::Deserialization::RpcError(err) => {
                    if let Some(req) = self.pop_matching_request(err.msg_id) {
                        let rpc_err =
                            RpcError::from(err.error).with_caused_by(req.constructor_id);
                        let _ = req.tx.send(Err(InvocationError::Rpc(rpc_err)));
                    }
                }
                mtp::Deserialization::BadMessage(bad) => {
                    let mut fatal = false;
                    for i in (0..self.requests.len()).rev() {
                        let matched = match self.requests[i].state {
                            ReqWireState::Sent(pair) | ReqWireState::Serialized(pair) => {
                                pair.msg_id == bad.msg_id || pair.container_msg_id == bad.msg_id
                            }
                            ReqWireState::NotSerialized => false,
                        };
                        if matched {
                            if bad.retryable() {
                                self.requests[i].state = ReqWireState::NotSerialized;
                            } else {
                                if bad.fatal() {
                                    fatal = true;
                                }
                                let req = self.requests.swap_remove(i);
                                let _ = req.tx.send(Err(InvocationError::Dropped(
                                    "non-retryable MTProto bad_msg",
                                )));
                            }
                        }
                    }
                    if fatal {
                        return Err(InvocationError::Dropped("fatal MTProto bad_msg"));
                    }
                }
                mtp::Deserialization::Failure(fail) => {
                    if let Some(req) = self.pop_matching_request(fail.msg_id) {
                        let _ = req.tx.send(Err(InvocationError::from(fail.error)));
                    }
                }
                mtp::Deserialization::OwnUpdate { .. } | mtp::Deserialization::Update(_) => {}
            }
        }
        Ok(())
    }

    fn fail_all(&mut self, err_msg: &str) {
        for req in self.requests.drain(..) {
            let _ = req.tx.send(Err(InvocationError::Io(io::Error::new(
                io::ErrorKind::ConnectionReset,
                err_msg.to_string(),
            ))));
        }
        self.update_gauge();
    }

    async fn invoke_oneshot<R: RemoteCall>(
        &mut self,
        request: &R,
    ) -> std::result::Result<R::Return, InvocationError> {
        let body = request.to_bytes();
        let (tx, mut rx) = oneshot::channel();
        self.enqueue_cmd(RawRpcCmd { body, tx });

        loop {
            self.try_fill_write();
            if let Ok(done) = rx.try_recv() {
                let raw = done?;
                return R::Return::from_bytes(&raw).map_err(InvocationError::from);
            }

            let ping_at = self.next_ping;
            enum OneEvent {
                Read(io::Result<usize>),
                Write(io::Result<usize>),
                Ping,
            }
            let ev = {
                let (mut reader, mut writer) = self.stream.split();
                let (read_buf, write_buf) = self.state.io_buffers();
                let has_write = !write_buf.is_empty();
                tokio::select! {
                    r = reader.read(read_buf) => OneEvent::Read(r),
                    w = writer.write(write_buf), if has_write => OneEvent::Write(w),
                    _ = sleep_until(ping_at) => OneEvent::Ping,
                }
            };

            match ev {
                OneEvent::Read(r) => {
                    let n = r.map_err(InvocationError::Io)?;
                    self.on_net_read(n)?;
                }
                OneEvent::Write(w) => {
                    let n = w.map_err(InvocationError::Io)?;
                    self.on_net_write(n)?;
                }
                OneEvent::Ping => {
                    self.enqueue_keepalive_ping();
                }
            }

            if let Ok(done) = rx.try_recv() {
                let raw = done?;
                return R::Return::from_bytes(&raw).map_err(InvocationError::from);
            }
        }
    }

    async fn run_multiplexed(mut self, mut cmd_rx: mpsc::UnboundedReceiver<RawRpcCmd>) {
        enum StepEvent {
            Read(io::Result<usize>),
            Write(io::Result<usize>),
            Ping,
            Cmd(Option<RawRpcCmd>),
        }

        loop {
            self.try_fill_write();
            let can_accept = self.requests.len() < MAX_SOCKET_IN_FLIGHT;
            let ping_at = self.next_ping;

            let event = {
                let (mut reader, mut writer) = self.stream.split();
                let (read_buf, write_buf) = self.state.io_buffers();
                let has_write = !write_buf.is_empty();

                tokio::select! {
                    r = reader.read(read_buf) => StepEvent::Read(r),
                    w = writer.write(write_buf), if has_write => StepEvent::Write(w),
                    _ = sleep_until(ping_at) => StepEvent::Ping,
                    cmd = cmd_rx.recv(), if can_accept => StepEvent::Cmd(cmd),
                }
            };

            match event {
                StepEvent::Read(r) => match r {
                    Ok(n) => {
                        if let Err(e) = self.on_net_read(n) {
                            self.fail_all(&e.to_string());
                            break;
                        }
                    }
                    Err(e) => {
                        self.fail_all(&e.to_string());
                        break;
                    }
                },
                StepEvent::Write(w) => match w {
                    Ok(n) => {
                        if let Err(e) = self.on_net_write(n) {
                            self.fail_all(&e.to_string());
                            break;
                        }
                    }
                    Err(e) => {
                        self.fail_all(&e.to_string());
                        break;
                    }
                },
                StepEvent::Ping => {
                    self.enqueue_keepalive_ping();
                }
                StepEvent::Cmd(Some(first)) => {
                    self.enqueue_cmd(first);
                    // Batch any simultaneously ready pipelined requests into ONE MTProto container!
                    while self.requests.len() < MAX_SOCKET_IN_FLIGHT {
                        match cmd_rx.try_recv() {
                            Ok(more) => self.enqueue_cmd(more),
                            Err(_) => break,
                        }
                    }
                }
                StepEvent::Cmd(None) => {
                    let _ = self.stream.shutdown().await;
                    self.fail_all("media socket closed");
                    break;
                }
            }
        }
    }
}

struct SocketLifeGuard {
    abort_handle: AbortHandle,
}

impl Drop for SocketLifeGuard {
    fn drop(&mut self) {
        self.abort_handle.abort();
    }
}

/// A cloneable, multiplexed, `TCP_NODELAY` + 4 MiB-window MTProto media socket supporting concurrent
/// pipelined requests (`upload.getFile` / `upload.saveBigFilePart`) on the same TCP connection.
#[derive(Clone)]
pub struct DedicatedMediaSocket {
    conn_id: u64,
    dc_id: i32,
    cmd_tx: mpsc::UnboundedSender<RawRpcCmd>,
    in_flight: Arc<AtomicUsize>,
    guard: Arc<SocketLifeGuard>,
}

impl DedicatedMediaSocket {
    pub fn conn_id(&self) -> u64 {
        self.conn_id
    }

    pub fn dc_id(&self) -> i32 {
        self.dc_id
    }

    pub fn is_alive(&self) -> bool {
        !self.cmd_tx.is_closed() && !self.guard.abort_handle.is_finished()
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    pub async fn invoke<R: RemoteCall>(
        &self,
        request: &R,
    ) -> std::result::Result<R::Return, InvocationError> {
        let body = request.to_bytes();
        let raw = self.invoke_raw_bytes(body).await?;
        R::Return::from_bytes(&raw).map_err(InvocationError::from)
    }

    pub async fn invoke_raw_bytes(
        &self,
        body: Vec<u8>,
    ) -> std::result::Result<Vec<u8>, InvocationError> {
        if body.len() > MAX_REQUEST_SIZE {
            return Err(InvocationError::Dropped("request body exceeds MTProto limit"));
        }
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(RawRpcCmd { body, tx })
            .map_err(|_| InvocationError::Dropped("media socket driver closed"))?;
        rx.await
            .map_err(|_| InvocationError::Dropped("media socket driver exited"))?
    }

    pub async fn get_file(
        &self,
        query: tl::functions::upload::GetFile,
    ) -> std::result::Result<tl::enums::upload::File, InvocationError> {
        self.invoke(&tl::functions::InvokeWithoutUpdates { query })
            .await
    }

    pub async fn save_big_part(
        &self,
        req: &SaveBigPartCall,
    ) -> std::result::Result<bool, InvocationError> {
        self.invoke(req).await
    }

    pub async fn save_small_part(
        &self,
        req: &SaveSmallPartCall,
    ) -> std::result::Result<bool, InvocationError> {
        self.invoke(req).await
    }

    pub async fn export_auth(
        &self,
        dc_id: i32,
    ) -> std::result::Result<tl::enums::auth::ExportedAuthorization, InvocationError> {
        self.invoke(&tl::functions::InvokeWithoutUpdates {
            query: tl::functions::auth::ExportAuthorization { dc_id },
        })
        .await
    }

    pub async fn import_auth(
        &self,
        id: i64,
        bytes: Vec<u8>,
    ) -> std::result::Result<tl::enums::auth::Authorization, InvocationError> {
        self.invoke(&tl::functions::InvokeWithoutUpdates {
            query: tl::functions::auth::ImportAuthorization { id, bytes },
        })
        .await
    }

    /// Hard-close this TCP socket immediately, failing & waking all in-flight pipelined tasks on it.
    pub fn kill(&self) {
        self.guard.abort_handle.abort();
    }

    pub async fn disconnect(self) {
        self.guard.abort_handle.abort();
    }
}

/// Shared pipelined socket slot allowing 2–3 sibling chunk workers to pipeline concurrently over
/// ONE `DedicatedMediaSocket`, while serializing reconnects and guaranteeing single-kill cleanup.
pub struct PipelinedSocketSlot {
    inner: Mutex<Option<DedicatedMediaSocket>>,
}

impl Default for PipelinedSocketSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl PipelinedSocketSlot {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    /// Obtain a live clone of this slot's `DedicatedMediaSocket` on `target_dc`, connecting or
    /// switching DCs under the slot mutex so sibling workers never race duplicate handshakes.
    pub async fn get_or_connect(
        &self,
        client: &Client,
        media_ctx: &MediaClientContext,
        target_dc: i32,
        cancel: &CancellationToken,
    ) -> Result<DedicatedMediaSocket> {
        let mut guard = tokio::select! {
            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
            g = self.inner.lock() => g,
        };

        if let Some(ref existing) = *guard {
            if existing.is_alive() && existing.dc_id() == target_dc {
                return Ok(existing.clone());
            }
            if let Some(old) = guard.take() {
                if old.is_alive() && old.in_flight_count() == 0 {
                    media_ctx.checkin_clean_socket(old).await;
                } else {
                    old.kill();
                }
            }
        }

        let fresh = media_ctx.checkout_socket(client, target_dc, cancel).await?;
        *guard = Some(fresh.clone());
        Ok(fresh)
    }

    /// Kill & evict the socket ONLY if its `conn_id` still matches the failing socket (idempotent
    /// when multiple pipelined workers on the same socket observe a disconnect simultaneously).
    pub async fn evict_and_kill(&self, failed_conn_id: u64) {
        let mut guard = self.inner.lock().await;
        if guard
            .as_ref()
            .is_some_and(|s| s.conn_id() == failed_conn_id)
        {
            if let Some(bad) = guard.take() {
                bad.kill();
            }
        }
    }

    /// Re-authorize a foreign DC on `failed_conn_id` under the slot mutex (so sibling workers wait cleanly).
    pub async fn reauthorize_if_matches(
        &self,
        client: &Client,
        media_ctx: &MediaClientContext,
        target_dc: i32,
        conn_id: u64,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut guard = tokio::select! {
            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
            g = self.inner.lock() => g,
        };
        if let Some(ref mut sock) = *guard {
            if sock.conn_id() == conn_id && sock.is_alive() {
                if let Err(e) = media_ctx
                    .reauthorize_foreign_dc(client, target_dc, sock, cancel)
                    .await
                {
                    if let Some(bad) = guard.take() {
                        bad.kill();
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Return the socket to the warm pool once all sibling workers on this slot have finished.
    pub async fn finish_and_park(&self, media_ctx: Option<&MediaClientContext>, cancelled: bool) {
        let mut guard = self.inner.lock().await;
        if let Some(sock) = guard.take() {
            if !cancelled && sock.is_alive() {
                if let Some(mc) = media_ctx {
                    mc.checkin_clean_socket(sock).await;
                    return;
                }
            }
            sock.kill();
        }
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
    user_transfer_sem: Arc<tokio::sync::Semaphore>,
    dc_auth_locks: Arc<DashMap<i32, Arc<Mutex<()>>>>,
    dc_dial_pacers: Arc<DashMap<i32, Arc<Mutex<Instant>>>>,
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
            dc_dial_pacers: Arc::new(DashMap::new()),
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
                item.socket.kill();
            }
        }
    }

    fn dc_lock(&self, dc_id: i32) -> Arc<Mutex<()>> {
        self.dc_auth_locks
            .entry(dc_id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn dc_pacer(&self, dc_id: i32) -> Arc<Mutex<Instant>> {
        self.dc_dial_pacers
            .entry(dc_id)
            .or_insert_with(|| Arc::new(Mutex::new(Instant::now() - COLD_DIAL_STAGGER)))
            .clone()
    }

    async fn pace_cold_dial(&self, dc_id: i32, cancel: &CancellationToken) -> Result<()> {
        let pacer = self.dc_pacer(dc_id);
        let mut next_allowed = tokio::select! {
            _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
            g = pacer.lock() => g,
        };
        let now = Instant::now();
        if *next_allowed > now {
            tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                _ = sleep_until(*next_allowed) => {}
            }
        }
        *next_allowed = Instant::now() + COLD_DIAL_STAGGER;
        Ok(())
    }

    fn idle_bucket(&self, dc_id: i32) -> Arc<Mutex<Vec<IdleSocket>>> {
        self.idle_sockets
            .entry(dc_id)
            .or_insert_with(|| Arc::new(Mutex::new(Vec::new())))
            .clone()
    }

    /// Return a healthy, idle `DedicatedMediaSocket` to the warm pool for instant 0ms reuse.
    pub async fn checkin_clean_socket(&self, socket: DedicatedMediaSocket) {
        if self.closed.is_cancelled() || !socket.is_alive() || socket.in_flight_count() > 0 {
            socket.kill();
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
            socket.kill();
            for old in expired {
                old.kill();
            }
            return;
        }
        drop(list);

        for old in expired {
            old.kill();
        }
    }

    /// Obtain a live `TCP_NODELAY` + 4 MiB-buffer + `InvokeWithoutUpdates` + No-Gzip `DedicatedMediaSocket`.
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

        // 1. Pop a live warm socket from the idle pool if available (0ms!)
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
            old.kill();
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
                sock.kill();
                return Err(e);
            }
        }

        Ok(sock)
    }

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

    pub async fn invalidate_foreign_dc_key(&self, target_dc: i32) {
        let home_dc = self.home_dc_id();
        if target_dc <= 0 || target_dc == home_dc {
            return;
        }
        self.authorized_dcs.lock().await.remove(&target_dc);
        if let Some(bucket) = self.idle_sockets.get(&target_dc).map(|e| Arc::clone(e.value())) {
            let mut list = bucket.lock().await;
            for item in list.drain(..) {
                item.socket.kill();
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
        let socket_addr: SocketAddr = dc_opt.ipv4.into();

        self.pace_cold_dial(target_dc, cancel).await?;

        for rate_retry in 0..3usize {
            match self
                .connect_turbo_encrypted(target_dc, socket_addr, auth_key, cancel)
                .await
            {
                Ok(sock) => return Ok(sock),
                Err(ConnectOutcomeErr::TooManyConnections429) if rate_retry < 2 => {
                    let wait_ms = 1200 * (rate_retry as u64 + 1);
                    warn!(
                        user_id = self.user_id,
                        target_dc,
                        wait_ms,
                        "Telegram transport 429 on media socket dial — backing off cleanly"
                    );
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(anyhow!("Dibatalkan.")),
                        _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                    }
                    continue;
                }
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
                    return self
                        .connect_turbo_encrypted(target_dc, socket_addr, fresh_key, cancel)
                        .await
                        .map_err(|e| e.into_anyhow());
                }
                Err(e) => return Err(e.into_anyhow()),
            }
        }
        Err(anyhow!("Gagal membuka koneksi media ke DC {target_dc} (429)."))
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

    async fn connect_turbo_encrypted(
        &self,
        dc_id: i32,
        addr: SocketAddr,
        auth_key: [u8; 256],
        cancel: &CancellationToken,
    ) -> std::result::Result<DedicatedMediaSocket, ConnectOutcomeErr> {
        let tcp_fut = tokio::time::timeout(CONNECT_TIMEOUT, dial_turbo_tcp_stream(addr));
        let stream = tokio::select! {
            _ = cancel.cancelled() => return Err(ConnectOutcomeErr::Other(anyhow!("Dibatalkan."))),
            res = tcp_fut => match res {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => return Err(ConnectOutcomeErr::Other(anyhow!("Gagal koneksi TCP ke DC {dc_id}: {e}"))),
                Err(_) => return Err(ConnectOutcomeErr::Other(anyhow!("Timeout koneksi TCP ke DC {dc_id}"))),
            }
        };

        let mtp = mtp::Encrypted::build()
            .compression_threshold(None)
            .finish(auth_key);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let mut driver = TurboConnDriver::new(stream, mtp, Arc::clone(&in_flight));

        // Synchronize `server_salt`, `time_offset`, & `InvokeWithoutUpdates` media mode before entering pool!
        let init_req = tl::functions::InvokeWithLayer {
            layer: tl::LAYER,
            query: tl::functions::InitConnection {
                api_id: self.api_id,
                device_model: "Cilik Turbo Media".to_string(),
                system_version: "Linux 64-bit".to_string(),
                app_version: "2.2.0".to_string(),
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

        let init_fut = tokio::time::timeout(CONNECT_TIMEOUT, driver.invoke_oneshot(&init_req));
        let init_res = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = driver.stream.shutdown().await;
                return Err(ConnectOutcomeErr::Other(anyhow!("Dibatalkan.")));
            }
            r = init_fut => r,
        };

        match init_res {
            Ok(Ok(_config)) => {
                let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<RawRpcCmd>();
                let join_handle = tokio::spawn(async move {
                    driver.run_multiplexed(cmd_rx).await;
                });
                let abort_handle = join_handle.abort_handle();
                Ok(DedicatedMediaSocket {
                    conn_id: NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed),
                    dc_id,
                    cmd_tx,
                    in_flight,
                    guard: Arc::new(SocketLifeGuard { abort_handle }),
                })
            }
            Ok(Err(InvocationError::Transport(transport::Error::BadStatus { status: 404 })))
            | Ok(Err(InvocationError::Deserialize(mtp::DeserializeError::Transport(
                transport::Error::BadStatus { status: 404 },
            )))) => {
                let _ = driver.stream.shutdown().await;
                Err(ConnectOutcomeErr::AuthKey404)
            }
            Ok(Err(InvocationError::Transport(transport::Error::BadStatus { status: 429 })))
            | Ok(Err(InvocationError::Deserialize(mtp::DeserializeError::Transport(
                transport::Error::BadStatus { status: 429 },
            )))) => {
                let _ = driver.stream.shutdown().await;
                Err(ConnectOutcomeErr::TooManyConnections429)
            }
            Ok(Err(e)) => {
                let _ = driver.stream.shutdown().await;
                Err(ConnectOutcomeErr::Other(anyhow!(
                    "InitConnection ke DC {dc_id} gagal: {e}"
                )))
            }
            Err(_) => {
                let _ = driver.stream.shutdown().await;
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
                    "Imported cross-DC media authorization onto Turbo socket pool"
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
                        item.socket.kill();
                    }
                }
            }
            let home_sock_res = match warm_home {
                Some(s) => Ok(s),
                None => self.open_fresh_socket(home_dc, cancel).await,
            };

            let res = if let Ok(home_sock) = home_sock_res {
                let r =
                    tokio::time::timeout(CONNECT_TIMEOUT, home_sock.export_auth(target_dc)).await;
                if matches!(r, Ok(Ok(_)) | Ok(Err(InvocationError::Rpc(_)))) {
                    self.checkin_clean_socket(home_sock).await;
                } else {
                    home_sock.kill();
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

/// Opens a `TcpStream` pre-configured with 4 MiB kernel send/receive windows, TCP keepalive, and
/// **`TCP_NODELAY = true`** (disabling Nagle's algorithm to eliminate 40ms Delayed-ACK stalls).
async fn dial_turbo_tcp_stream(addr: SocketAddr) -> io::Result<TcpStream> {
    let sock = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    let _ = sock.set_recv_buffer_size(TURBO_TCP_BUFFER_BYTES);
    let _ = sock.set_send_buffer_size(TURBO_TCP_BUFFER_BYTES);
    let _ = sock.set_keepalive(true);
    let stream = sock.connect(addr).await?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

enum ConnectOutcomeErr {
    AuthKey404,
    TooManyConnections429,
    Other(anyhow::Error),
}

impl ConnectOutcomeErr {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::AuthKey404 => anyhow!("Transport 404 (auth_key tidak terdaftar di DC)"),
            Self::TooManyConnections429 => {
                anyhow!("Transport 429 (terlalu banyak koneksi simultan ke DC)")
            }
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

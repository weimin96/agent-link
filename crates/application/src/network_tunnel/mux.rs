//! Multiplexed, bounded, half-close aware TCP streams. Every byte is protected
//! by the distinct authenticated Noise channel; the relay receives no targets.
use super::{
    http_proxy::{ProxyConnector, ProxyFrontend, ProxyStream},
    local_rules::{LocalProxyRules, ProxyBinding},
    scope::{ApprovedScope, Destination, Scope},
    socks::{self, LocalAuth, Reply},
    *,
};
use crate::direct_file_lane::FrameIo;
use agentlink_identity::NoiseChannel;
use std::{
    collections::{HashMap, HashSet},
    io,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot, Mutex, Semaphore},
    task::{AbortHandle, JoinSet},
    time::timeout,
};

const MAX_STREAMS: usize = 16;
const MAX_OPENS: usize = 65_536;

fn account_open(count: usize) -> Result<usize, DomainError> {
    if count < MAX_OPENS {
        Ok(count + 1)
    } else {
        Err(DomainError::new(
            ErrorCode::RateLimited,
            "network grant stream limit reached",
        ))
    }
}
const DATA_MAX: usize = 16 * 1024;
const WINDOW: usize = 4;
const WIRE_QUEUE: usize = 32;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
const PEER_DEADLINE: Duration = Duration::from_secs(65);

#[cfg_attr(test, derive(Debug))]
#[derive(PartialEq, Eq)]
enum Frame {
    Open(u32, Destination),
    Opened(u32, u8),
    Data(u32, Vec<u8>),
    Credit(u32),
    Fin(u32),
    Reset(u32),
    Heartbeat,
}
impl Frame {
    fn encode(&self) -> Result<Vec<u8>, DomainError> {
        let (kind, id, body) = match self {
            Self::Open(id, d) => (
                1,
                *id,
                serde_json::to_vec(d).map_err(|_| invalid("invalid target"))?,
            ),
            Self::Opened(id, code) => (2, *id, vec![*code]),
            Self::Data(id, data) => (3, *id, data.clone()),
            Self::Credit(id) => (4, *id, vec![]),
            Self::Fin(id) => (5, *id, vec![]),
            Self::Reset(id) => (6, *id, vec![]),
            Self::Heartbeat => return Ok(vec![7, 0, 0, 0, 0]),
        };
        if id == 0 || body.len() > DATA_MAX || (kind == 3 && body.is_empty()) {
            return Err(invalid("invalid network stream frame"));
        }
        let mut out = Vec::with_capacity(body.len() + 5);
        out.push(kind);
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }
    fn decode(raw: &[u8]) -> Result<Self, DomainError> {
        if raw.len() < 5 || raw.len() > DATA_MAX + 5 {
            return Err(invalid("invalid network stream frame"));
        }
        let id = u32::from_be_bytes(raw[1..5].try_into().map_err(|_| invalid("stream id"))?);
        if raw == [7, 0, 0, 0, 0] {
            return Ok(Self::Heartbeat);
        }
        if id == 0 {
            return Err(invalid("invalid stream id"));
        }
        let body = &raw[5..];
        match raw[0] {
            1 if body.len() <= 512 => Ok(Self::Open(
                id,
                serde_json::from_slice(body).map_err(|_| invalid("invalid target"))?,
            )),
            2 if body.len() == 1 && body[0] <= 8 => Ok(Self::Opened(id, body[0])),
            3 if !body.is_empty() => Ok(Self::Data(id, body.to_vec())),
            4 if body.is_empty() => Ok(Self::Credit(id)),
            5 if body.is_empty() => Ok(Self::Fin(id)),
            6 if body.is_empty() => Ok(Self::Reset(id)),
            _ => Err(invalid("invalid network stream frame")),
        }
    }
    fn id(&self) -> u32 {
        match self {
            Self::Open(id, _)
            | Self::Opened(id, _)
            | Self::Data(id, _)
            | Self::Credit(id)
            | Self::Fin(id)
            | Self::Reset(id) => *id,
            Self::Heartbeat => 0,
        }
    }
}
fn reply_code(code: u8) -> Reply {
    match code {
        0 => Reply::Succeeded,
        2 => Reply::NotAllowed,
        3 => Reply::NetworkUnreachable,
        4 => Reply::HostUnreachable,
        5 => Reply::ConnectionRefused,
        6 => Reply::TimedOut,
        7 => Reply::CommandNotSupported,
        8 => Reply::AddressTypeNotSupported,
        _ => Reply::GeneralFailure,
    }
}
type Live = Arc<dyn Fn() -> bool + Send + Sync>;
fn check(live: &Live) -> io::Result<()> {
    if live() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "network grant ended",
        ))
    }
}
async fn send(out: &mpsc::Sender<Frame>, frame: Frame, live: &Live) -> io::Result<()> {
    check(live)?;
    timeout(IO_TIMEOUT, out.send(frame))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "network write stalled"))?
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "network lane closed"))
}
struct Flow {
    permits: Semaphore,
    outstanding: AtomicU32,
    incoming: AtomicU32,
}
impl Flow {
    fn new() -> Self {
        Self {
            permits: Semaphore::new(WINDOW),
            outstanding: AtomicU32::new(0),
            incoming: AtomicU32::new(0),
        }
    }
    fn sent(&self) {
        self.outstanding.fetch_add(1, Ordering::AcqRel);
    }
    fn ack(&self) -> Result<(), DomainError> {
        self.outstanding
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_sub(1))
            .map_err(|_| invalid("network stream credit overflow"))?;
        self.permits.add_permits(1);
        Ok(())
    }
    fn admitted(&self) -> Result<(), DomainError> {
        self.incoming
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                (v < WINDOW as u32).then_some(v + 1)
            })
            .map_err(|_| invalid("network stream receive window exceeded"))?;
        Ok(())
    }
    fn delivered(&self) {
        self.incoming.fetch_sub(1, Ordering::AcqRel);
    }
}
struct Entry {
    input: mpsc::Sender<Frame>,
    credit: Arc<Flow>,
    task: AbortHandle,
    opened: Arc<AtomicBool>,
}
/// Browser-compatible proxy requests use an internal duplex stream, not a
/// second loopback listener. That keeps the actual data path tied to the grant,
/// even if the originally bound OS port is later recycled by another process.
struct ProxyOpen {
    target: Destination,
    socket: DuplexStream,
    accepted: oneshot::Sender<Reply>,
}
enum LocalSource {
    Socket(TcpListener),
    Proxy(Mutex<mpsc::Receiver<ProxyOpen>>),
}
enum LocalIncoming {
    Socket(TcpStream),
    Proxy(ProxyOpen),
}
struct MuxProxyConnector(mpsc::Sender<ProxyOpen>);
#[async_trait::async_trait]
impl ProxyConnector for MuxProxyConnector {
    async fn open(&self, target: Destination) -> io::Result<Box<dyn ProxyStream>> {
        let (client, socket) = tokio::io::duplex(DATA_MAX * WINDOW);
        let (accepted, receipt) = oneshot::channel();
        self.0
            .send(ProxyOpen {
                target,
                socket,
                accepted,
            })
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        match receipt.await.map_err(|_| io::ErrorKind::BrokenPipe)? {
            Reply::Succeeded => Ok(Box::new(client)),
            Reply::NotAllowed => Err(io::ErrorKind::PermissionDenied.into()),
            _ => Err(io::ErrorKind::ConnectionRefused.into()),
        }
    }
}
enum Role {
    Controller {
        source: LocalSource,
        scope: Scope,
        mode: NetworkMode,
        auth: Option<Arc<LocalAuth>>,
    },
    Target {
        scope: Arc<ApprovedScope>,
    },
}
pub(super) enum ControllerFrontend {
    Socket(TcpListener),
    Http(ProxyFrontend),
}
pub(super) struct ControllerEndpoint {
    pub frontend: ControllerFrontend,
    pub scope: Scope,
    pub mode: NetworkMode,
    pub auth: Option<Arc<LocalAuth>>,
    pub proxy_binding: ProxyBinding,
    pub local_rules: Option<LocalProxyRules>,
}
#[derive(Clone)]
struct StreamContext {
    out: mpsc::Sender<Frame>,
    live: Live,
    metrics: Arc<Metrics>,
}
async fn pump<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    (mut reader, mut writer): (R, W),
    id: u32,
    mut input: mpsc::Receiver<Frame>,
    credit: Arc<Flow>,
    ctx: StreamContext,
) -> io::Result<()> {
    let send_ctx = ctx.clone();
    let recv_flow = credit.clone();
    let read_loop = async move {
        let mut data = vec![0u8; DATA_MAX];
        loop {
            check(&send_ctx.live)?;
            let permit = credit
                .permits
                .acquire()
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "stream closed"))?;
            let len = reader.read(&mut data).await?;
            if len == 0 {
                send(&send_ctx.out, Frame::Fin(id), &send_ctx.live).await?;
                return Ok::<(), io::Error>(());
            }
            permit.forget();
            credit.sent();
            send(
                &send_ctx.out,
                Frame::Data(id, data[..len].to_vec()),
                &send_ctx.live,
            )
            .await?;
        }
    };
    let write_loop = async move {
        while let Some(frame) = input.recv().await {
            check(&ctx.live)?;
            match frame {
                Frame::Data(_, bytes) => {
                    timeout(IO_TIMEOUT, writer.write_all(&bytes))
                        .await
                        .map_err(|_| {
                            io::Error::new(io::ErrorKind::TimedOut, "destination write stalled")
                        })??;
                    ctx.metrics
                        .received
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    recv_flow.delivered();
                    send(&ctx.out, Frame::Credit(id), &ctx.live).await?;
                }
                Frame::Fin(_) => {
                    writer.shutdown().await?;
                    return Ok::<(), io::Error>(());
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid stream state",
                    ))
                }
            }
        }
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "stream closed"))
    };
    tokio::try_join!(read_loop, write_loop)?;
    Ok(())
}
async fn dial(scope: &ApprovedScope, target: &Destination, live: &Live) -> io::Result<TcpStream> {
    check(live)?;
    let addresses = scope.resolve_allowed(target).await?;
    check(live)?;
    timeout(IO_TIMEOUT, async {
        let mut last = io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "service connection failed",
        );
        // Addresses are the exact result of target-local, pinned DNS; never resolve again on dial.
        for address in addresses {
            check(live)?;
            match TcpStream::connect(address).await {
                Ok(s) => {
                    check(live)?;
                    return Ok(s);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "destination connect timed out"))?
}
struct ControllerSocket {
    socket: TcpStream,
    mode: NetworkMode,
    scope: Scope,
    auth: Option<Arc<LocalAuth>>,
}
async fn local_stream(
    mut local: ControllerSocket,
    id: u32,
    mut input: mpsc::Receiver<Frame>,
    credit: Arc<Flow>,
    ctx: StreamContext,
    opened: Arc<AtomicBool>,
) -> io::Result<()> {
    let target = match local.mode {
        NetworkMode::Tcp => local
            .scope
            .rules()
            .first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing target"))?
            .clone(),
        NetworkMode::BrowserSocks5 => socks::accept_browser(&mut local.socket).await?,
        NetworkMode::Socks5 => {
            socks::accept(
                &mut local.socket,
                local.auth.as_ref().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "proxy authentication required",
                    )
                })?,
            )
            .await?
        }
    };
    if !local.scope.allows(&target) {
        if local.mode != NetworkMode::Tcp {
            let _ = socks::reply(&mut local.socket, Reply::NotAllowed).await;
        }
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "destination not approved",
        ));
    }
    send(&ctx.out, Frame::Open(id, target), &ctx.live).await?;
    opened.store(true, Ordering::Release);
    let result = timeout(IO_TIMEOUT, input.recv())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "target connect timed out"))?;
    let code = match result {
        Some(Frame::Opened(_, code)) => reply_code(code),
        _ => Reply::GeneralFailure,
    };
    if local.mode != NetworkMode::Tcp {
        socks::reply(&mut local.socket, code).await?;
    }
    if code != Reply::Succeeded {
        return Ok(());
    }
    pump(local.socket.into_split(), id, input, credit, ctx).await
}
async fn proxy_stream(
    local: ProxyOpen,
    scope: Scope,
    id: u32,
    mut input: mpsc::Receiver<Frame>,
    credit: Arc<Flow>,
    ctx: StreamContext,
    opened: Arc<AtomicBool>,
) -> io::Result<()> {
    if local.accepted.is_closed() {
        return Ok(());
    }
    if !scope.allows(&local.target) {
        let _ = local.accepted.send(Reply::NotAllowed);
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Same authenticated stream control and target-side approval as SOCKS.
    send(&ctx.out, Frame::Open(id, local.target), &ctx.live).await?;
    opened.store(true, Ordering::Release);
    let result = timeout(IO_TIMEOUT, input.recv())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "target connect timed out"))?;
    let code = match result {
        Some(Frame::Opened(_, code)) => reply_code(code),
        _ => Reply::GeneralFailure,
    };
    local
        .accepted
        .send(code)
        .map_err(|_| io::ErrorKind::Interrupted)?;
    if code != Reply::Succeeded {
        return Ok(());
    }
    pump(tokio::io::split(local.socket), id, input, credit, ctx).await
}
async fn target_stream(
    scope: Arc<ApprovedScope>,
    target: Destination,
    id: u32,
    input: mpsc::Receiver<Frame>,
    credit: Arc<Flow>,
    ctx: StreamContext,
) -> io::Result<()> {
    let socket = match dial(&scope, &target, &ctx.live).await {
        Ok(s) => s,
        Err(e) => {
            send(
                &ctx.out,
                Frame::Opened(id, Reply::from_io(&e) as u8),
                &ctx.live,
            )
            .await?;
            return Ok(());
        }
    };
    send(&ctx.out, Frame::Opened(id, 0), &ctx.live).await?;
    pump(socket.into_split(), id, input, credit, ctx).await
}
fn known(role: &Role, seen: &HashSet<u32>, highest: u32, id: u32) -> bool {
    match role {
        Role::Controller { .. } => id <= highest,
        Role::Target { .. } => seen.contains(&id),
    }
}
async fn accept(role: &Role) -> io::Result<LocalIncoming> {
    match role {
        Role::Controller {
            source: LocalSource::Socket(listener),
            ..
        } => listener
            .accept()
            .await
            .map(|(socket, _)| LocalIncoming::Socket(socket)),
        Role::Controller {
            source: LocalSource::Proxy(queue),
            ..
        } => queue
            .lock()
            .await
            .recv()
            .await
            .map(LocalIncoming::Proxy)
            .ok_or_else(|| io::ErrorKind::BrokenPipe.into()),
        Role::Target { .. } => std::future::pending().await,
    }
}
async fn run(
    io: Arc<dyn FrameIo>,
    noise: NoiseChannel,
    role: Role,
    mut stop: watch::Receiver<bool>,
    live: Live,
    metrics: Arc<Metrics>,
) -> Result<(), DomainError> {
    let noise = Arc::new(noise);
    let (out, mut outgoing) = mpsc::channel::<Frame>(WIRE_QUEUE);
    let (failed_tx, mut failed_rx) = mpsc::channel::<DomainError>(1);
    let send_io = io.clone();
    let send_noise = noise.clone();
    let send_live = live.clone();
    let send_metrics = metrics.clone();
    let mut frame_tasks = JoinSet::new();
    frame_tasks.spawn(async move {
        let mut opens = 0;
        let result = async {
            while let Some(frame) = outgoing.recv().await {
                if !send_live() {
                    break;
                }
                if matches!(frame, Frame::Open(_, _)) {
                    // Count only authorized opens put on the wire, not local
                    // socket probes or failed SOCKS authentication.
                    opens = account_open(opens)?;
                }
                let payload_len = if let Frame::Data(_, bytes) = &frame {
                    bytes.len() as u64
                } else {
                    0
                };
                let raw = send_noise.encrypt(&frame.encode()?)?;
                timeout(IO_TIMEOUT, send_io.send_frame(&raw))
                    .await
                    .map_err(|_| disconnected())??;
                send_metrics.sent.fetch_add(payload_len, Ordering::Relaxed);
            }
            Ok::<_, DomainError>(())
        }
        .await;
        let _ = failed_tx.try_send(result.err().unwrap_or_else(disconnected));
    });
    // Frame readers are not cancellation safe (a socket frame header may have
    // been partially read). A dedicated reader hands complete frames to the actor.
    let (incoming_tx, mut incoming_rx) = mpsc::channel(WIRE_QUEUE);
    let read_io = io.clone();
    let read_noise = noise.clone();
    frame_tasks.spawn(async move {
        loop {
            let decoded = match read_io.recv_frame().await {
                Ok(bytes) => read_noise.decrypt(&bytes).and_then(|b| Frame::decode(&b)),
                Err(err) => Err(err),
            };
            let terminal = decoded.is_err();
            if incoming_tx.send(decoded).await.is_err() || terminal {
                break;
            }
        }
    });
    let mut tasks = JoinSet::<(u32, io::Result<()>)>::new();
    let mut entries = HashMap::<u32, Entry>::new();
    let ctx = StreamContext {
        out: out.clone(),
        live: live.clone(),
        metrics: metrics.clone(),
    };
    let mut highest = 0u32;
    let mut seen = HashSet::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + HEARTBEAT_INTERVAL,
        HEARTBEAT_INTERVAL,
    );
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_peer = tokio::time::Instant::now();
    let result=async{
        loop{
            if *stop.borrow()||!live(){return Ok(())}
            if last_peer.elapsed()>=PEER_DEADLINE{return Err(disconnected())}
            tokio::select!{
                _=stop.changed()=>return Ok(()),
                err=failed_rx.recv()=>return Err(err.unwrap_or_else(disconnected)),
                _=tick.tick()=>{},
                // Only encrypted lane keepalive; it does not extend the
                // original assistance authorization. If data already fills
                // the queue, it supplies liveness instead.
                _=heartbeat.tick()=>{let _=out.try_send(Frame::Heartbeat);},
                completed=tasks.join_next(),if !tasks.is_empty()=>{
                    if let Some(Ok((id,result)))=completed{
                        if let Some(entry)=entries.remove(&id) {
                            if result.is_err()&&entry.opened.load(Ordering::Acquire){out.try_send(Frame::Reset(id)).map_err(|_|disconnected())?;}
                        }
                    }
                }
                incoming=incoming_rx.recv()=>{
                    let frame=incoming.ok_or_else(disconnected)??;
                    last_peer=tokio::time::Instant::now();
                    let id=frame.id();
                    match frame{
                        Frame::Heartbeat=>{},
                        Frame::Open(_,target)=>{
                            let Role::Target{scope}= &role else{return Err(invalid("unexpected stream open"))};
                            account_open(seen.len())?;
                            if !seen.insert(id){return Err(invalid("reused network stream id"))}
                            if tasks.len()>=MAX_STREAMS{
                                out.try_send(Frame::Opened(id,Reply::GeneralFailure as u8)).map_err(|_|disconnected())?;
                            }else{
                                let (input_tx,input)=mpsc::channel(WINDOW+2);
                                let credit=Arc::new(Flow::new());
                                let task_credit=credit.clone();let c=ctx.clone();let scope=scope.clone();
                                let task=tasks.spawn(async move{(id,target_stream(scope,target,id,input,task_credit,c).await)});
                                entries.insert(id,Entry{input:input_tx,credit,task,opened:Arc::new(AtomicBool::new(true))});
                            }
                        }
                        Frame::Reset(_)=>{
                            if let Some(e)=entries.remove(&id){e.task.abort();}
                            else if !known(&role,&seen,highest,id){return Err(invalid("unknown network stream"))}
                        }
                        Frame::Credit(_)=>{
                            if let Some(e)=entries.get(&id){
                                e.credit.ack()?;
                            }else if !known(&role,&seen,highest,id){return Err(invalid("unknown network stream"))}
                        }
                        frame=>{
                            if let Some(entry)=entries.get(&id){
                                if matches!(&frame,Frame::Data(_, _)){entry.credit.admitted()?;}
                                if entry.input.try_send(frame).is_err(){
                                    if let Some(e)=entries.remove(&id){e.task.abort();}
                                    out.try_send(Frame::Reset(id)).map_err(|_|disconnected())?;
                                }
                            }else if !known(&role,&seen,highest,id){return Err(invalid("unknown network stream"))}
                        }
                    }
                }
                socket=accept(&role),if tasks.len()<MAX_STREAMS=>{
                    let socket=socket.map_err(|_|disconnected())?;
                    if !live(){return Ok(())}
                    let Role::Controller{scope,mode,auth,..}=&role else{return Err(invalid("unexpected socket"))};
                    highest=highest.checked_add(1).ok_or_else(||invalid("network stream id exhausted"))?;
                    let id=highest;let (input_tx,input)=mpsc::channel(WINDOW+2);
                    let credit=Arc::new(Flow::new());
                    let task_credit=credit.clone();let c=ctx.clone();
                    let opened=Arc::new(AtomicBool::new(false));let flag=opened.clone();
                    let task=match socket {
                        LocalIncoming::Socket(socket)=>{
                            let local=ControllerSocket{socket,mode:*mode,scope:scope.clone(),auth:auth.clone()};
                            tasks.spawn(async move{(id,local_stream(local,id,input,task_credit,c,flag).await)})
                        }
                        LocalIncoming::Proxy(local)=>{
                            let scope=scope.clone();
                            tasks.spawn(async move{(id,proxy_stream(local,scope,id,input,task_credit,c,flag).await)})
                        }
                    };
                    entries.insert(id,Entry{input:input_tx,credit,task,opened});
                }
            }
            metrics.active.store(entries.len() as u32,Ordering::Release);
        }
    }.await;
    drop(role);
    tasks.abort_all();
    frame_tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    while frame_tasks.join_next().await.is_some() {}
    metrics.active.store(0, Ordering::Release);
    io.close().await;
    result
}
pub(super) async fn controller(
    io: Arc<dyn FrameIo>,
    noise: NoiseChannel,
    endpoint: ControllerEndpoint,
    stop: watch::Receiver<bool>,
    live: Live,
    metrics: Arc<Metrics>,
) -> Result<(), DomainError> {
    let ControllerEndpoint {
        frontend,
        scope,
        mode,
        auth,
        proxy_binding,
        local_rules,
    } = endpoint;
    match frontend {
        ControllerFrontend::Socket(listener) => {
            run(
                io,
                noise,
                Role::Controller {
                    source: LocalSource::Socket(listener),
                    scope,
                    mode,
                    auth,
                },
                stop,
                live,
                metrics,
            )
            .await
        }
        ControllerFrontend::Http(frontend) => {
            // Only the wire mode carrying the existing explicit local-client
            // access disclosure can attach the HTTP compatibility frontend.
            if mode != NetworkMode::BrowserSocks5 || auth.is_some() {
                return Err(unauthorized());
            }
            let (send, receive) = mpsc::channel(MAX_STREAMS);
            let proxy_live = Arc::new(AtomicBool::new(true));
            let proxy_check = proxy_live.clone();
            let mux_live = Arc::new(move || proxy_check.load(Ordering::Acquire) && live());
            let local_rules = local_rules.ok_or_else(unauthorized)?;
            let (proxy_stop, proxy_rx) = watch::channel(*stop.borrow());
            let mut session_stop = stop.clone();
            let proxy = frontend.serve(
                proxy_binding,
                local_rules,
                Arc::new(MuxProxyConnector(send)),
                proxy_rx,
            );
            let lane = run(
                io,
                noise,
                Role::Controller {
                    source: LocalSource::Proxy(Mutex::new(receive)),
                    scope,
                    mode,
                    auth,
                },
                stop.clone(),
                mux_live,
                metrics,
            );
            tokio::pin!(proxy, lane);
            tokio::select! {
                biased;
                _ = crate::wait_for_revoke(&mut session_stop) => {
                    proxy_stop.send_replace(true);
                    let (lane_result, proxy_result) = tokio::join!(&mut lane, &mut proxy);
                    proxy_result.map_err(|_| disconnected())?;
                    lane_result
                },
                result=&mut lane => {
                    proxy_stop.send_replace(true);
                    proxy.await.map_err(|_| disconnected())?;
                    result
                },
                result=&mut proxy => {
                    // Never drop the sibling's cleanup future and report stopped.
                    proxy_live.store(false,Ordering::Release);
                    let lane_result=lane.await;
                    if result.is_err() || !*stop.borrow(){Err(disconnected())}
                    else{lane_result}
                }
            }
        }
    }
}
pub(super) async fn target(
    io: Arc<dyn FrameIo>,
    noise: NoiseChannel,
    scope: ApprovedScope,
    stop: watch::Receiver<bool>,
    live: Live,
    metrics: Arc<Metrics>,
) -> Result<(), DomainError> {
    run(
        io,
        noise,
        Role::Target {
            scope: Arc::new(scope),
        },
        stop,
        live,
        metrics,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    struct MemoryFrames {
        inbox: Mutex<mpsc::Receiver<Vec<u8>>>,
        out: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    }
    #[async_trait::async_trait]
    impl FrameIo for MemoryFrames {
        async fn send_frame(&self, data: &[u8]) -> Result<(), DomainError> {
            self.out
                .lock()
                .await
                .as_ref()
                .ok_or_else(disconnected)?
                .send(data.to_vec())
                .await
                .map_err(|_| disconnected())
        }
        async fn recv_frame(&self) -> Result<Vec<u8>, DomainError> {
            self.inbox
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(disconnected)
        }
        async fn close(&self) {
            self.out.lock().await.take();
        }
    }
    fn memory_pair() -> (Arc<dyn FrameIo>, Arc<dyn FrameIo>) {
        let (a_tx, a_rx) = mpsc::channel(32);
        let (b_tx, b_rx) = mpsc::channel(32);
        (
            Arc::new(MemoryFrames {
                inbox: Mutex::new(a_rx),
                out: Mutex::new(Some(b_tx)),
            }),
            Arc::new(MemoryFrames {
                inbox: Mutex::new(b_rx),
                out: Mutex::new(Some(a_tx)),
            }),
        )
    }
    async fn read_header(socket: &mut TcpStream) -> io::Result<String> {
        let mut bytes = Vec::new();
        let mut ch = [0];
        timeout(Duration::from_secs(3), async {
            while bytes.len() < 32 * 1024 && !bytes.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut ch).await?;
                bytes.push(ch[0]);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(io::Error::other)??;
        String::from_utf8(bytes).map_err(io::Error::other)
    }
    #[tokio::test]
    async fn http_compatibility_frontend_uses_real_noise_mux_and_target_scope(
    ) -> Result<(), Box<dyn std::error::Error>> {
        exercise_target_grant(false).await
    }

    #[tokio::test]
    async fn absolute_expiry_closes_the_existing_loopback_stream(
    ) -> Result<(), Box<dyn std::error::Error>> {
        exercise_target_grant(true).await
    }

    async fn exercise_target_grant(expire: bool) -> Result<(), Box<dyn std::error::Error>> {
        use super::super::local_rules::{LocalProxyRule, LocalRouteAction};
        use agentlink_identity::{
            DeviceIdentity, FakeClock, InMemoryAuditSink, LocalSessionAuthority,
        };
        let target_listener = TcpListener::bind("127.0.0.1:0").await?;
        let target_addr = target_listener.local_addr()?;
        let out_of_scope = TcpListener::bind("127.0.0.1:0").await?;
        let outside_addr = out_of_scope.local_addr()?;
        let actual = Destination::new("127.0.0.1", target_addr.port())?;
        let outside = Destination::new("127.0.0.1", outside_addr.port())?;
        let local_direct_listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_direct_addr = local_direct_listener.local_addr()?;
        let local_direct = Destination::new("127.0.0.1", local_direct_addr.port())?;
        let controller_scope =
            Scope::new(vec![actual.clone(), outside.clone(), local_direct.clone()])?;
        // Deliberately different test scopes: even if the local frontend has
        // incorrect extra data, the real remote host's approved grant wins.
        let target_scope = Scope::new(vec![actual, local_direct.clone()])?
            .pin()
            .await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let proxy_addr = listener.local_addr()?;
        let frontend = ProxyFrontend::prepare(listener, controller_scope.clone())?;
        let pac_url = frontend.pac_url();
        let a = DeviceIdentity::generate()?;
        let b = DeviceIdentity::generate()?;
        let request = agentlink_protocol::NetworkOpenBody {
            mode: NetworkMode::BrowserSocks5,
            targets: vec![
                NetworkRule {
                    host: "127.0.0.1".into(),
                    port: target_addr.port(),
                },
                NetworkRule {
                    host: "127.0.0.1".into(),
                    port: local_direct_addr.port(),
                },
            ],
            allow_lan: false,
            allow_public: false,
        };
        let proxy_binding = ProxyBinding {
            session: SessionId::new(),
            grant: RequestId::new(),
        };
        let binding = super::super::connection::binding(
            proxy_binding.session,
            RouteId::new(),
            proxy_binding.grant,
            &request,
        )?;
        let (controller_io, target_io) = memory_pair();
        let (client_noise, server_noise) = tokio::try_join!(
            super::super::connection::authenticate(
                &*controller_io,
                &a,
                b.public_key,
                &binding,
                true
            ),
            super::super::connection::authenticate(&*target_io, &b, a.public_key, &binding, false),
        )?;
        let (controller_stop, controller_rx) = watch::channel(false);
        let mut target_jobs = HostNetworkJobs::default();
        let target_rx = target_jobs.shutdown_signal().subscribe();
        let clock = Arc::new(FakeClock::new(chrono::Utc::now()));
        let authority =
            LocalSessionAuthority::new(clock.clone(), Arc::new(InMemoryAuditSink::new()));
        let peer = a.device_id;
        let public_key = a.public_key;
        let session = proxy_binding.session;
        let _grant = authority.approve_session(
            session,
            peer,
            public_key,
            [agentlink_domain::Capability::NetworkForward].into(),
            Some(60),
        )?;
        let live = Arc::new(move || {
            authority
                .verify_live_peer_for_network_review(session, peer, public_key)
                .is_ok()
        });
        // Explicit DIRECT takes precedence even though this destination is
        // genuinely approved on the target. The retained PAC/generic HTTP
        // listener must not allow a caller to bypass the local rule.
        let mut ordered = vec![LocalProxyRule {
            destination: local_direct,
            application: None,
            route: LocalRouteAction::Direct,
        }];
        ordered.extend(
            LocalProxyRules::for_grant(proxy_binding, &controller_scope)
                .rules()
                .iter()
                .cloned(),
        );
        let local_rules = LocalProxyRules::new(ordered)?;
        let controller_task = tokio::spawn(controller(
            controller_io,
            client_noise,
            ControllerEndpoint {
                frontend: ControllerFrontend::Http(frontend),
                local_rules: Some(local_rules),
                scope: controller_scope,
                mode: NetworkMode::BrowserSocks5,
                auth: None,
                proxy_binding,
            },
            controller_rx,
            Arc::new(|| true),
            Arc::new(Metrics::default()),
        ));
        let (outcome, target_outcome) = oneshot::channel();
        target_jobs.spawn(proxy_binding, peer, async move {
            let result = target(
                target_io,
                server_noise,
                target_scope,
                target_rx,
                live,
                Arc::new(Metrics::default()),
            )
            .await;
            let _ = outcome.send(result);
        })?;
        // Local proxy can never route the extra address: target rejects before
        // its synthetic listener accepts a socket.
        let mut forbidden = TcpStream::connect(proxy_addr).await?;
        forbidden
            .write_all(
                format!("CONNECT {outside_addr} HTTP/1.1\r\nHost: {outside_addr}\r\n\r\n")
                    .as_bytes(),
            )
            .await?;
        assert!(read_header(&mut forbidden)
            .await?
            .starts_with("HTTP/1.1 502"));
        assert!(timeout(Duration::from_millis(80), out_of_scope.accept())
            .await
            .is_err());
        drop(forbidden);
        let mut direct = TcpStream::connect(proxy_addr).await?;
        direct
            .write_all(
                format!(
                    "CONNECT {local_direct_addr} HTTP/1.1\r\nHost: {local_direct_addr}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
        assert!(read_header(&mut direct).await?.starts_with("HTTP/1.1 403"));
        assert!(
            timeout(Duration::from_millis(80), local_direct_listener.accept())
                .await
                .is_err()
        );
        let pac_path = pac_url
            .strip_prefix(&format!("http://{proxy_addr}"))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        let mut pac = TcpStream::connect(proxy_addr).await?;
        pac.write_all(
            format!("GET {pac_path} HTTP/1.1\r\nHost: {proxy_addr}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        let mut pac_reply = String::new();
        timeout(Duration::from_secs(3), pac.read_to_string(&mut pac_reply)).await??;
        assert!(pac_reply.contains("application/x-ns-proxy-autoconfig"));
        assert!(pac_reply.contains(&format!("[\"127.0.0.1\",{}]", target_addr.port())));
        assert!(!pac_reply.contains(&format!("[\"127.0.0.1\",{}]", local_direct_addr.port())));
        let echo = tokio::spawn(async move {
            let (mut stream, _) = target_listener.accept().await?;
            let (mut rd, mut wr) = stream.split();
            tokio::io::copy(&mut rd, &mut wr).await?;
            Ok::<_, io::Error>(())
        });
        // This uses CONNECT into the real encrypted mux and real target-side
        // pinned loopback socket. Payload remains opaque; no proxy TLS parsing.
        let mut client = TcpStream::connect(proxy_addr).await?;
        client
            .write_all(
                format!("CONNECT {target_addr} HTTP/1.1\r\nHost: {target_addr}\r\n\r\n").as_bytes(),
            )
            .await?;
        assert!(read_header(&mut client).await?.starts_with("HTTP/1.1 200"));
        let payload: Vec<u8> = (0..160 * 1024).map(|n| (n % 251) as u8).collect();
        let mut echoed = vec![0; payload.len()];
        {
            let (mut rd, mut wr) = client.split();
            timeout(Duration::from_secs(6), async {
                tokio::try_join!(wr.write_all(&payload), rd.read_exact(&mut echoed))
            })
            .await??;
        }
        assert_eq!(echoed, payload);
        // Revoking the host grant tears down the entire local proxy, not just a
        // status row or PAC string. An already opened opaque stream loses access.
        if expire {
            // Advance the real session authority past its original absolute grant.
            // No stop message is sent: bytes, heartbeat and an open client cannot renew it.
            clock.advance(chrono::Duration::seconds(61));
        } else {
            target_jobs.stop_all();
        }
        timeout(Duration::from_secs(3), target_outcome).await???;
        target_jobs.settle().await?;
        assert!(!target_jobs.available());
        let _ = timeout(Duration::from_secs(3), controller_task).await??;
        let mut one = [0];
        let end = timeout(Duration::from_secs(2), client.read(&mut one)).await?;
        assert!(end.is_err() || end? == 0);
        // A concurrently running test or another local application may
        // immediately reuse this now-free ephemeral port. Prove the old grant
        // cannot serve its exact random PAC path instead of confusing port
        // reuse with an active AgentLink proxy.
        if let Ok(mut recycled) = TcpStream::connect(proxy_addr).await {
            let path = pac_url
                .strip_prefix(&format!("http://{proxy_addr}"))
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
            let probe = format!("GET {path} HTTP/1.1\r\nHost: {proxy_addr}\r\n\r\n");
            if recycled.write_all(probe.as_bytes()).await.is_ok() {
                if let Ok(Ok(reply)) =
                    timeout(Duration::from_millis(400), read_header(&mut recycled)).await
                {
                    assert!(
                        !reply
                            .to_ascii_lowercase()
                            .contains("application/x-ns-proxy-autoconfig"),
                        "old grant still serving PAC"
                    );
                }
            }
        }
        drop(controller_stop);
        timeout(Duration::from_secs(3), echo).await???;
        Ok(())
    }
    #[test]
    fn flow_window_rejects_unearned_credit_and_excess_input() {
        let flow = Flow::new();
        assert!(flow.ack().is_err());
        for _ in 0..WINDOW {
            assert!(flow.admitted().is_ok());
        }
        assert!(flow.admitted().is_err());
        flow.delivered();
        assert!(flow.admitted().is_ok());
    }
    #[test]
    fn stream_budget_rejection_has_typed_stop_reason() {
        assert_eq!(account_open(MAX_OPENS - 1), Ok(MAX_OPENS));
        assert_eq!(
            NetworkStopReason::from_worker(account_open(MAX_OPENS).map(|_| ())),
            NetworkStopReason::StreamLimit
        );
        assert_eq!(
            NetworkStopReason::from_worker(Err(disconnected())),
            NetworkStopReason::TransportLost
        );
        assert_eq!(
            NetworkStopReason::from_worker(Err(invalid("bad frame"))),
            NetworkStopReason::ChannelError
        );
    }
    #[test]
    fn frame_limits_and_validation() -> Result<(), Box<dyn std::error::Error>> {
        let valid = Frame::Open(1, Destination::new("127.0.0.1", 8080)?);
        assert_eq!(Frame::decode(&valid.encode()?)?, valid);
        assert!(Frame::Data(4, vec![1; DATA_MAX + 1]).encode().is_err());
        assert!(Frame::decode(&[4, 0, 0, 0, 0]).is_err());
        assert!(Frame::decode(&[4, 0, 0, 0, 1, 1]).is_err());
        assert_eq!(
            Frame::decode(&Frame::Heartbeat.encode()?)?,
            Frame::Heartbeat
        );
        assert!(Frame::decode(&[7, 0, 0, 0, 1]).is_err());
        Ok(())
    }
}

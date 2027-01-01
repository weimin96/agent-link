//! Multiplexed, bounded, half-close aware TCP streams. Every byte is protected
//! by the distinct authenticated Noise channel; the relay receives no targets.
use super::{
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
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, Semaphore},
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
enum Role {
    Controller {
        listener: TcpListener,
        scope: Scope,
        mode: NetworkMode,
        auth: Option<Arc<LocalAuth>>,
    },
    Target {
        scope: Arc<ApprovedScope>,
    },
}
pub(super) struct ControllerEndpoint {
    pub listener: TcpListener,
    pub scope: Scope,
    pub mode: NetworkMode,
    pub auth: Option<Arc<LocalAuth>>,
}
#[derive(Clone)]
struct StreamContext {
    out: mpsc::Sender<Frame>,
    live: Live,
    metrics: Arc<Metrics>,
}
async fn pump(
    socket: TcpStream,
    id: u32,
    mut input: mpsc::Receiver<Frame>,
    credit: Arc<Flow>,
    ctx: StreamContext,
) -> io::Result<()> {
    let (mut reader, mut writer) = socket.into_split();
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
    pump(local.socket, id, input, credit, ctx).await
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
    pump(socket, id, input, credit, ctx).await
}
fn known(role: &Role, seen: &HashSet<u32>, highest: u32, id: u32) -> bool {
    match role {
        Role::Controller { .. } => id <= highest,
        Role::Target { .. } => seen.contains(&id),
    }
}
async fn accept(role: &Role) -> io::Result<TcpStream> {
    match role {
        Role::Controller { listener, .. } => listener.accept().await.map(|(socket, _)| socket),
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
    let writer = tokio::spawn(async move {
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
    // Cancellation must abort the writer even when the parent worker is dropped.
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _writer = AbortOnDrop(writer);
    // Frame readers are not cancellation safe (a socket frame header may have
    // been partially read). A dedicated reader hands complete frames to the actor.
    let (incoming_tx, mut incoming_rx) = mpsc::channel(WIRE_QUEUE);
    let read_io = io.clone();
    let read_noise = noise.clone();
    let reader = tokio::spawn(async move {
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
    let _reader = AbortOnDrop(reader);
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
                    let task_credit=credit.clone();let c=ctx.clone();let local=ControllerSocket{socket,mode:*mode,scope:scope.clone(),auth:auth.clone()};
                    let opened=Arc::new(AtomicBool::new(false));let flag=opened.clone();
                    let task=tasks.spawn(async move{(id,local_stream(local,id,input,task_credit,c,flag).await)});
                    entries.insert(id,Entry{input:input_tx,credit,task,opened});
                }
            }
            metrics.active.store(entries.len() as u32,Ordering::Release);
        }
    }.await;
    drop(role);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    metrics.active.store(0, Ordering::Release);
    drop(_writer);
    drop(_reader);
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
    run(
        io,
        noise,
        Role::Controller {
            listener: endpoint.listener,
            scope: endpoint.scope,
            mode: endpoint.mode,
            auth: endpoint.auth,
        },
        stop,
        live,
        metrics,
    )
    .await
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

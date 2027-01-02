//! Owner-local foreground terminal workspace. Its PTY is never owned by a
//! AgentLink assistance session. Only an independently confirmed attachment
//! receives future output; losing that attachment never closes the owner's PTY.
use crate::{
    daemon::{default_socket_path, open_local_connection, LocalListener, PendingConnection},
    ipc::{read_frame, write_frame, IpcReader, IpcWriter, REQUEST_TIMEOUT},
};
use agentlink_domain::{DomainError, ErrorCode, RequestId, TerminalState};
use agentlink_runtime::{InteractivePty, TerminalConfig, TerminalExitWatch, TerminalRead};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::Instant,
};

const ATTACH_WAIT: Duration = Duration::from_secs(60);
const LEASE: Duration = Duration::from_secs(12);
const MAX_CONNECTIONS: usize = 8;
const READ_LIMIT: usize = 8192;
const MAX_INPUT: usize = 8192;

fn denied(msg: &str) -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, msg)
}
fn unknown(msg: &str) -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, msg)
}

/// A short owner-chosen name; never interpreted as a filesystem path or command.
pub fn endpoint(name: &str) -> Result<PathBuf, DomainError> {
    if name.is_empty()
        || name.len() > 40
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(DomainError::invalid_argument(
            "workspace name must contain 1-40 ASCII letters, digits, hyphen or underscore",
        ));
    }
    let parent = default_socket_path();
    Ok(parent.with_file_name(format!("workspace-{name}.sock")))
}

pub enum OwnerCommand {
    Input(Vec<u8>),
    Approve(RequestId),
    Deny(RequestId),
    Detach,
    TakeControl(oneshot::Sender<()>),
    Stop,
}
pub enum OwnerEvent {
    AttachRequested(RequestId),
    Attached(RequestId),
    Detached,
    Output(Vec<u8>),
    Exit(Option<u32>),
    Notice(&'static str),
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Attach,
    Input { data: Vec<u8> },
    Read { cursor: u64 },
    Detach,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Response {
    Attached {
        cursor: u64,
    },
    Output {
        start_offset: u64,
        next_offset: u64,
        produced_offset: u64,
        gap: bool,
        data: Vec<u8>,
        state: TerminalState,
        exit_code: Option<u32>,
    },
    Accepted {
        bytes: usize,
    },
    Detached,
    Error {
        code: ErrorCode,
        message: String,
    },
}
impl From<TerminalRead> for Response {
    fn from(r: TerminalRead) -> Self {
        Self::Output {
            start_offset: r.start_offset,
            next_offset: r.next_offset,
            produced_offset: r.produced_offset,
            gap: r.gap,
            data: r.data,
            state: r.state,
            exit_code: r.exit_code,
        }
    }
}
fn error_response(e: DomainError) -> Response {
    Response::Error {
        code: e.code(),
        message: e.message().to_owned(),
    }
}
fn checked(r: Response) -> Result<Response, DomainError> {
    match r {
        Response::Error { code, message } => Err(DomainError::new(code, message)),
        other => Ok(other),
    }
}

struct ClientRequest {
    id: RequestId,
    request: Request,
    response: oneshot::Sender<Response>,
}
struct Pending {
    id: RequestId,
    until: Instant,
    response: oneshot::Sender<Response>,
}
struct Active {
    id: RequestId,
    floor: u64,
    last: Instant,
}

/// Authority is deliberately distinct from the normal managed terminal. The
/// only grant operation is an OwnerCommand on the owner process's private
/// channel (never a socket message). The floor excludes all past scrollback.
#[derive(Default)]
struct Attachments {
    pending: Option<Pending>,
    active: Option<Active>,
}
impl Attachments {
    fn expire(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.response.is_closed() || Instant::now() >= p.until)
        {
            if let Some(p) = self.pending.take() {
                let _ = p
                    .response
                    .send(error_response(denied("local attachment approval expired")));
            }
        }
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.last.elapsed() >= LEASE)
        {
            self.active = None;
        }
    }
    fn approve(&mut self, id: RequestId, floor: u64) -> bool {
        self.expire();
        if self.active.is_some() || self.pending.as_ref().is_none_or(|p| p.id != id) {
            return false;
        }
        let Some(p) = self.pending.take() else {
            return false;
        };
        if p.response
            .send(Response::Attached { cursor: floor })
            .is_err()
        {
            return false;
        }
        self.active = Some(Active {
            id,
            floor,
            last: Instant::now(),
        });
        true
    }
    fn deny(&mut self, id: RequestId) {
        if self.pending.as_ref().is_some_and(|p| p.id == id) {
            if let Some(p) = self.pending.take() {
                let _ = p
                    .response
                    .send(error_response(denied("owner denied attachment")));
            }
        }
    }
    fn detach(&mut self, id: RequestId) -> bool {
        self.deny(id);
        if self.active.as_ref().is_some_and(|a| a.id == id) {
            self.active = None;
            true
        } else {
            false
        }
    }
    fn detach_all(&mut self) -> bool {
        if let Some(p) = self.pending.take() {
            let _ = p
                .response
                .send(error_response(denied("owner stopped attachment")));
        }
        self.active.take().is_some()
    }
    fn grant(&mut self, id: RequestId) -> Result<&mut Active, DomainError> {
        self.expire();
        self.active
            .as_mut()
            .filter(|a| a.id == id)
            .ok_or_else(|| denied("workspace attachment is not active"))
    }
    fn deadline(&self) -> Option<Instant> {
        let pending = self.pending.as_ref().map(|p| p.until);
        let active = self.active.as_ref().map(|a| a.last + LEASE);
        [pending, active].into_iter().flatten().min()
    }
}

async fn wait_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

async fn connection(pending: PendingConnection, tx: mpsc::Sender<ClientRequest>) {
    let Ok((mut reader, mut writer)) = pending.authenticate().await else {
        return;
    };
    let id = RequestId::new();
    let run: Result<(), DomainError> = async {
        loop {
            let frame = read_frame(&mut reader, LEASE).await?;
            let request: Request = serde_json::from_slice(&frame)
                .map_err(|_| DomainError::invalid_argument("invalid workspace request"))?;
            let end = matches!(request, Request::Detach);
            let opening = matches!(request, Request::Attach);
            let (response, rx) = oneshot::channel();
            tx.send(ClientRequest {
                id,
                request,
                response,
            })
            .await
            .map_err(|_| unknown("workspace closed"))?;
            let response = tokio::time::timeout(
                if opening {
                    ATTACH_WAIT + Duration::from_secs(2)
                } else {
                    REQUEST_TIMEOUT
                },
                rx,
            )
            .await
            .map_err(|_| unknown("workspace receipt unavailable; do not retry input"))?
            .map_err(|_| unknown("workspace closed"))?;
            write_frame(&mut writer, &response).await?;
            if end || matches!(response, Response::Error { .. }) {
                return Ok(());
            }
        }
    }
    .await;
    let _ = run;
    // Closing the local authenticated connection loses only its attachment.
    let (response, _) = oneshot::channel();
    let _ = tx
        .send(ClientRequest {
            id,
            request: Request::Detach,
            response,
        })
        .await;
}

/// Hosts exactly one user-owned PTY in the foreground process. Control and
/// output stay local; the only network-facing path is a separate AgentLink
/// terminal executing the attach client after the local owner approves.
pub async fn run(
    path: &Path,
    config: TerminalConfig,
    mut owner: mpsc::Receiver<OwnerCommand>,
    events: mpsc::Sender<OwnerEvent>,
) -> Result<(), DomainError> {
    let mut listener = LocalListener::bind(path).await?;
    let mut pty = tokio::task::spawn_blocking(move || InteractivePty::spawn(&config, 120, 36))
        .await
        .map_err(|_| unknown("workspace launch unconfirmed"))??;
    let (tx, mut rx) = mpsc::channel(16);
    let mut workers = JoinSet::new();
    let mut grants = Attachments::default();
    let mut owner_cursor = 0;
    let mut pty_events = pty.activity();
    let mut pty_events_open = true;
    let mut exit_watch = TerminalExitWatch::new()?;
    let mut owner_closed = false;
    let result: Result<(), DomainError> = async {
        loop {
            let was_active = grants.active.is_some();
            grants.expire();
            if was_active && grants.active.is_none() {
                let _ = events.try_send(OwnerEvent::Detached);
            }

            // Bounded non-blocking drain (<= 8 pages per pass). Advance
            // owner_cursor only after a reserved slot guarantees delivery.
            let mut owner_backpressured = false;
            if !owner_closed {
                for _ in 0..8 {
                    match events.try_reserve() {
                        Ok(permit) => {
                            let chunk = pty.read(owner_cursor, READ_LIMIT)?;
                            if chunk.data.is_empty() {
                                drop(permit);
                                owner_cursor = chunk.next_offset;
                                break;
                            }
                            let next = chunk.next_offset;
                            let produced = chunk.produced_offset;
                            permit.send(OwnerEvent::Output(chunk.data));
                            owner_cursor = next;
                            if owner_cursor >= produced {
                                break;
                            }
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            owner_backpressured = true;
                            break;
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            owner_closed = true;
                            break;
                        }
                    }
                }
            }
            let snap = pty.read(owner_cursor, 1)?;
            if snap.state == TerminalState::Exited && owner_cursor == snap.produced_offset {
                if owner_closed {
                    break Ok(());
                }
                match events.try_reserve() {
                    Ok(permit) => {
                        permit.send(OwnerEvent::Exit(snap.exit_code));
                        break Ok(());
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        owner_backpressured = true;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        break Ok(());
                    }
                }
            }
            if snap.state == TerminalState::CleanupUnknown {
                break Err(unknown("workspace terminal cleanup unconfirmed"));
            }
            let ring_pending =
                !owner_backpressured && !owner_closed && owner_cursor < snap.produced_offset;
            let deadline = [grants.deadline(), pty.next_deadline()]
                .into_iter()
                .flatten()
                .min();

            tokio::select! {
                biased;
                cmd = owner.recv() => match cmd {
                    None | Some(OwnerCommand::Stop) => break Ok(()),
                    Some(OwnerCommand::Detach) => {
                        if grants.detach_all() {
                            let _ = events.try_send(OwnerEvent::Detached);
                        }
                    }
                    Some(OwnerCommand::TakeControl(ack)) => {
                        if grants.detach_all() {
                            let _ = events.try_send(OwnerEvent::Detached);
                        }
                        let _ = ack.send(());
                    }
                    Some(OwnerCommand::Deny(id)) => grants.deny(id),
                    Some(OwnerCommand::Approve(id)) => {
                        // Never expose output that existed before this approval.
                        let floor = pty.read(0, 1)?.produced_offset;
                        if grants.approve(id, floor) {
                            let _ = events.try_send(OwnerEvent::Attached(id));
                        }
                    }
                    Some(OwnerCommand::Input(bytes)) => {
                        // Local typing takes back the terminal before sending any bytes.
                        if grants.detach_all() {
                            let _ = events.try_send(OwnerEvent::Detached);
                        }
                        if !bytes.is_empty() {
                            if let Err(e) = pty.enqueue(&bytes) {
                                if e.code() == ErrorCode::StateUnknown {
                                    break Err(e);
                                }
                                let _ = events.try_send(OwnerEvent::Notice("本机输入未被接收"));
                            }
                        }
                    }
                },
                r = rx.recv() => if let Some(ClientRequest { id, request, response }) = r {
                    let result = match request {
                        Request::Attach => {
                            if grants.active.is_some() || grants.pending.is_some() {
                                Err(denied("workspace already has an attachment or pending request"))
                            } else if events.try_send(OwnerEvent::AttachRequested(id)).is_err() {
                                Err(denied("owner approval unavailable"))
                            } else {
                                grants.pending = Some(Pending {
                                    id,
                                    until: Instant::now() + ATTACH_WAIT,
                                    response,
                                });
                                continue;
                            }
                        }
                        Request::Detach => {
                            if grants.detach(id) {
                                let _ = events.try_send(OwnerEvent::Detached);
                            }
                            Ok(Response::Detached)
                        }
                        Request::Input { data } => grants.grant(id).and_then(|grant| {
                            if response.is_closed() {
                                return Err(denied("attachment disconnected"));
                            }
                            if data.is_empty() || data.len() > MAX_INPUT {
                                return Err(DomainError::invalid_argument("workspace input outside bounds"));
                            }
                            let n = pty.enqueue(&data)?;
                            grant.last = Instant::now();
                            Ok(Response::Accepted { bytes: n })
                        }),
                        Request::Read { cursor } => grants.grant(id).and_then(|grant| {
                            if cursor < grant.floor {
                                return Err(denied("workspace output before approval is not accessible"));
                            }
                            let r = pty.read(cursor, READ_LIMIT)?;
                            grant.last = Instant::now();
                            Ok(r.into())
                        }),
                    };
                    let uncertain = result.as_ref().is_err_and(|e| e.code() == ErrorCode::StateUnknown);
                    let _ = response.send(result.unwrap_or_else(error_response));
                    if uncertain && grants.detach(id) {
                        let _ = events.try_send(OwnerEvent::Detached);
                    }
                },
                res = pty_events.changed(), if pty_events_open => {
                    if res.is_err() {
                        pty_events_open = false;
                    }
                },
                _ = exit_watch.recv() => {},
                res = events.reserve(), if owner_backpressured && !owner_closed => {
                    // Permit drops at arm end, freeing the slot before next drain.
                    if res.is_err() {
                        owner_closed = true;
                    }
                },
                _ = wait_deadline(deadline) => {},
                _ = workers.join_next(), if !workers.is_empty() => {},
                accepted = listener.accept() => {
                    if let Ok(stream) = accepted {
                        if workers.len() < MAX_CONNECTIONS {
                            workers.spawn(connection(stream, tx.clone()));
                        }
                    } else {
                        break Err(unknown("workspace listener failed"));
                    }
                }
                _ = std::future::ready(()), if ring_pending => {},
            }
        }
    }.await;
    grants.detach_all();
    workers.abort_all();
    while workers.join_next().await.is_some() {}
    // Only the independent local owner/process ending closes the shell.
    let closed = tokio::task::spawn_blocking(move || pty.close())
        .await
        .map_err(|_| unknown("workspace close unconfirmed"))?;
    if closed == TerminalState::CleanupUnknown {
        return Err(unknown("workspace close unconfirmed"));
    }
    result
}

/// Client holds one authenticated connection. Drop or detach cannot end PTY.
pub struct Client {
    reader: IpcReader,
    writer: IpcWriter,
    cursor: u64,
}
impl Client {
    pub async fn attach(path: &Path) -> Result<Self, DomainError> {
        let (mut reader, mut writer) = open_local_connection(path).await?;
        write_frame(&mut writer, &Request::Attach).await?;
        let raw = read_frame(&mut reader, ATTACH_WAIT + Duration::from_secs(5)).await?;
        let reply: Response =
            serde_json::from_slice(&raw).map_err(|_| unknown("workspace response invalid"))?;
        let Response::Attached { cursor } = checked(reply)? else {
            return Err(unknown("workspace attachment unconfirmed"));
        };
        Ok(Self {
            reader,
            writer,
            cursor,
        })
    }
    async fn request(&mut self, req: Request) -> Result<Response, DomainError> {
        write_frame(&mut self.writer, &req).await?;
        let raw = read_frame(&mut self.reader, REQUEST_TIMEOUT).await?;
        checked(serde_json::from_slice(&raw).map_err(|_| unknown("workspace response invalid"))?)
    }
    pub async fn input(&mut self, data: Vec<u8>) -> Result<(), DomainError> {
        let expected = data.len();
        if expected == 0 || expected > MAX_INPUT {
            return Err(DomainError::invalid_argument(
                "workspace input outside bounds",
            ));
        }
        match self.request(Request::Input { data }).await? {
            Response::Accepted { bytes } if bytes == expected => Ok(()),
            _ => Err(unknown("workspace input unconfirmed; do not replay")),
        }
    }
    pub async fn read(&mut self) -> Result<TerminalRead, DomainError> {
        let cursor = self.cursor;
        let Response::Output {
            start_offset,
            next_offset,
            produced_offset,
            gap,
            data,
            state,
            exit_code,
        } = self.request(Request::Read { cursor }).await?
        else {
            return Err(unknown("workspace output unconfirmed"));
        };
        if start_offset < cursor
            || next_offset != start_offset.saturating_add(data.len() as u64)
            || next_offset > produced_offset
            || data.len() > READ_LIMIT
        {
            return Err(unknown("invalid workspace output cursor"));
        }
        self.cursor = next_offset;
        Ok(TerminalRead {
            start_offset,
            next_offset,
            produced_offset,
            gap,
            data,
            state,
            exit_code,
        })
    }
    pub async fn detach(mut self) -> Result<(), DomainError> {
        match self.request(Request::Detach).await? {
            Response::Detached => Ok(()),
            _ => Err(unknown("workspace detach unconfirmed")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn name_is_bounded_and_no_path_traversal() {
        assert!(endpoint("project-1").is_ok());
        for invalid in ["", "../core", "foo/bar", "a b", "CON."] {
            assert!(endpoint(invalid).is_err());
        }
        assert!(endpoint(&"a".repeat(41)).is_err());
    }
    #[test]
    fn lease_expiry_and_cancelled_approval_are_fail_closed() {
        let mut a = Attachments::default();
        let id = RequestId::new();
        let (response, rx) = oneshot::channel();
        a.pending = Some(Pending {
            id,
            until: Instant::now() + ATTACH_WAIT,
            response,
        });
        assert!(!a.approve(RequestId::new(), 10));
        drop(rx);
        assert!(!a.approve(id, 10));
        assert!(a.active.is_none());
        a.active = Some(Active {
            id,
            floor: 7,
            last: Instant::now() - LEASE,
        });
        assert!(a.grant(id).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn pending_deadline_wakes_expire_at_60s_without_io(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut a = Attachments::default();
        let id = RequestId::new();
        let (response, rx) = oneshot::channel();
        a.pending = Some(Pending {
            id,
            until: Instant::now() + ATTACH_WAIT,
            response,
        });
        tokio::time::advance(ATTACH_WAIT - Duration::from_millis(1)).await;
        a.expire();
        assert!(a.pending.is_some());
        tokio::time::advance(Duration::from_millis(1)).await;
        a.expire();
        assert!(a.pending.is_none());
        assert!(a.deadline().is_none());
        let reply = rx.await?;
        assert!(matches!(
            reply,
            Response::Error {
                code: ErrorCode::PermissionDenied,
                ..
            }
        ));
        // None deadline parks forever (bounded here by virtual timeout).
        assert!(
            tokio::time::timeout(Duration::from_secs(30), wait_deadline(None))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn active_lease_deadline_follows_read_refresh() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut a = Attachments::default();
        let id = RequestId::new();
        let t0 = Instant::now();
        a.active = Some(Active {
            id,
            floor: 7,
            last: t0,
        });
        assert_eq!(a.deadline(), Some(t0 + LEASE));
        tokio::time::advance(Duration::from_secs(10)).await;
        a.grant(id).map(|grant| grant.last = Instant::now())?;
        assert_eq!(a.deadline(), Some(t0 + Duration::from_secs(22)));
        tokio::time::advance(Duration::from_secs(11)).await;
        a.expire();
        assert!(a.grant(id).is_ok());
        tokio::time::advance(Duration::from_secs(1)).await;
        a.expire();
        assert!(a.grant(id).is_err());
        Ok(())
    }

    #[cfg(unix)]
    mod native {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        async fn request(
            events: &mut mpsc::Receiver<OwnerEvent>,
        ) -> Result<RequestId, Box<dyn std::error::Error>> {
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = events.recv().await {
                    if let OwnerEvent::AttachRequested(id) = event {
                        return Ok(id);
                    }
                }
                Err("workspace closed".into())
            })
            .await?
        }
        async fn observe(
            events: &mut mpsc::Receiver<OwnerEvent>,
            marker: &str,
        ) -> Result<(), Box<dyn std::error::Error>> {
            let mut output = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = events.recv().await {
                    if let OwnerEvent::Output(bytes) = event {
                        output.extend(bytes);
                        if String::from_utf8_lossy(&output).contains(marker) {
                            return Ok(());
                        }
                    }
                }
                Err("workspace closed".into())
            })
            .await?
        }
        async fn output(
            client: &mut Client,
            marker: &str,
        ) -> Result<(), Box<dyn std::error::Error>> {
            let mut bytes = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    bytes.extend(client.read().await?.data);
                    if String::from_utf8_lossy(&bytes).contains(marker) {
                        return Ok(());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await?
        }
        #[tokio::test]
        async fn real_pty_survives_disconnect_and_requires_fresh_owner_grant(
        ) -> Result<(), Box<dyn std::error::Error>> {
            let dir = tempfile::Builder::new()
                .prefix("db-owner-workspace-")
                .tempdir_in("/tmp")?;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
            let endpoint = dir.path().join("terminal.sock");
            let config = TerminalConfig::for_project(dir.path())?;
            let (owner, commands) = mpsc::channel(8);
            let (events, mut observation) = mpsc::channel(16);
            let path = endpoint.clone();
            let mut server =
                tokio::spawn(async move { run(&path, config, commands, events).await });
            tokio::select! {
                early=&mut server=>return Err(format!("workspace terminated early: {early:?}").into()),
                ready=tokio::time::timeout(Duration::from_secs(5),async{
                    while !endpoint.exists(){tokio::time::sleep(Duration::from_millis(10)).await;}
                })=>ready?,
            }
            owner
                .send(OwnerCommand::Input(
                    b"DB_OWNER_STATE=independent123; printf 'OWNER_BEFORE_%s\\n' grant\n".to_vec(),
                ))
                .await?;
            observe(&mut observation, "OWNER_BEFORE_grant").await?;
            // A denied attach cannot read or write; the shell stays alive.
            let path = endpoint.clone();
            let denied = tokio::spawn(async move { Client::attach(&path).await });
            let id = request(&mut observation).await?;
            assert!(!denied.is_finished());
            owner.send(OwnerCommand::Deny(id)).await?;
            assert_eq!(
                denied.await?.err().map(|e| e.code()),
                Some(ErrorCode::PermissionDenied)
            );
            // Local owner explicitly grants an exact request. Historical bytes are excluded.
            let path = endpoint.clone();
            let first = tokio::spawn(async move { Client::attach(&path).await });
            let id = request(&mut observation).await?;
            assert!(!first.is_finished());
            owner.send(OwnerCommand::Approve(id)).await?;
            let mut client = first.await??;
            assert!(
                !String::from_utf8_lossy(&client.read().await?.data).contains("OWNER_BEFORE_grant")
            );
            client
                .input(b"printf 'ATTACHED_%s\\n' \"$DB_OWNER_STATE\"\n".to_vec())
                .await?;
            output(&mut client, "ATTACHED_independent123").await?;
            // Kill the client connection without closing the independent shell.
            drop(client);
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if matches!(observation.recv().await, Some(OwnerEvent::Detached)) {
                        break;
                    }
                }
            })
            .await?;
            let path = endpoint.clone();
            let second = tokio::spawn(async move { Client::attach(&path).await });
            let id = request(&mut observation).await?;
            assert!(!second.is_finished());
            owner.send(OwnerCommand::Approve(id)).await?;
            let mut client = second.await??;
            client
                .input(b"printf 'RESUMED_%s\\n' \"$DB_OWNER_STATE\"\n".to_vec())
                .await?;
            output(&mut client, "RESUMED_independent123").await?;
            owner
                .send(OwnerCommand::Input(
                    b"printf 'LOCAL_%s\\n' \"$DB_OWNER_STATE\"\n".to_vec(),
                ))
                .await?;
            observe(&mut observation, "LOCAL_independent123").await?;
            assert_eq!(
                client
                    .input(b"echo must-not-run\n".to_vec())
                    .await
                    .err()
                    .map(|e| e.code()),
                Some(ErrorCode::PermissionDenied)
            );
            owner.send(OwnerCommand::Stop).await?;
            tokio::time::timeout(Duration::from_secs(5), &mut server).await???;
            assert!(!endpoint.exists());
            Ok(())
        }

        #[tokio::test]
        async fn silent_pty_drains_backpressured_input_without_further_requests(
        ) -> Result<(), Box<dyn std::error::Error>> {
            let dir = tempfile::Builder::new()
                .prefix("db-owner-workspace-input-")
                .tempdir_in("/tmp")?;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
            let endpoint = dir.path().join("terminal.sock");
            let config = TerminalConfig::for_project(dir.path())?;
            let (owner, commands) = mpsc::channel(8);
            let (events, mut observation) = mpsc::channel(16);
            let path = endpoint.clone();
            let mut server =
                tokio::spawn(async move { run(&path, config, commands, events).await });
            tokio::select! {
                early=&mut server=>return Err(format!("workspace terminated early: {early:?}").into()),
                ready=tokio::time::timeout(Duration::from_secs(5),async{
                    while !endpoint.exists(){tokio::time::sleep(Duration::from_millis(10)).await;}
                })=>ready?,
            }

            // The fixed local fixture enters raw mode and deliberately stops
            // reading, then expects 16 KiB without echoing or generating any
            // activity. An output-only wake source would leave the input queued.
            owner.send(OwnerCommand::Input(
                b"stty raw -echo; printf 'INPUT_%s' READY; sleep 1; head -c 16384 > received.bin; printf 'INPUT_%s' DONE; exit 0\n".to_vec(),
            )).await?;
            observe(&mut observation, "INPUT_READY").await?;
            let first = vec![b'A'; 8192];
            let second = vec![b'B'; 8192];
            owner.send(OwnerCommand::Input(first.clone())).await?;
            owner.send(OwnerCommand::Input(second.clone())).await?;
            // No further owner or client requests are sent before the receipt.
            // Await the native event; never poll the PTY to hide a lost wakeup.
            let received = tokio::time::timeout(
                Duration::from_secs(5),
                observe(&mut observation, "INPUT_DONE"),
            )
            .await;
            if !matches!(received, Ok(Ok(()))) {
                let len = std::fs::metadata(dir.path().join("received.bin"))
                    .map(|m| m.len())
                    .unwrap_or(0);
                let _ = owner.send(OwnerCommand::Stop).await;
                let _ = tokio::time::timeout(Duration::from_secs(5), &mut server).await;
                return Err(format!("silent PTY input stalled after {len} bytes").into());
            }
            let mut expected = first;
            expected.extend(second);
            assert_eq!(std::fs::read(dir.path().join("received.bin"))?, expected);
            tokio::time::timeout(Duration::from_secs(5), &mut server).await???;
            assert!(!endpoint.exists());
            Ok(())
        }

        #[tokio::test]
        async fn exit_tail_pages_and_exit_event_survive_full_events_channel(
        ) -> Result<(), Box<dyn std::error::Error>> {
            let dir = tempfile::Builder::new()
                .prefix("db-owner-workspace-full-")
                .tempdir_in("/tmp")?;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
            let endpoint = dir.path().join("terminal.sock");
            let config = TerminalConfig::for_project(dir.path())?;
            let (owner, commands) = mpsc::channel(8);
            // Capacity 1 forces immediate backpressure on the very first output chunk.
            let (events, mut observation) = mpsc::channel(1);
            let path = endpoint.clone();
            let mut server =
                tokio::spawn(async move { run(&path, config, commands, events).await });
            tokio::select! {
                early=&mut server=>return Err(format!("workspace terminated early: {early:?}").into()),
                ready=tokio::time::timeout(Duration::from_secs(5),async{
                    while !endpoint.exists(){tokio::time::sleep(Duration::from_millis(10)).await;}
                })=>ready?,
            }
            const REPEATS: usize = 2500; // 40,000 bytes < 256 KiB ring: no wrap gap allowed
            let command = format!(
                "i=0; while [ $i -lt {REPEATS} ]; do printf '0123456789abcdef'; i=$((i+1)); done; printf '\\nTAIL_DONE_%s\\n' end; exit 7\n"
            );
            owner
                .send(OwnerCommand::Input(command.into_bytes()))
                .await?;
            // Hold the only channel slot closed to readers long enough for the shell
            // to finish producing into the PTY ring and exit silently.
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert!(
                !server.is_finished(),
                "must not exit before queued output is delivered"
            );

            let mut bytes = Vec::new();
            let mut exit_code = None;
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = observation.recv().await {
                    match event {
                        OwnerEvent::Output(chunk) => bytes.extend(chunk),
                        OwnerEvent::Exit(code) => {
                            exit_code = code;
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .await?;
            assert_eq!(exit_code, Some(7));
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                text.contains(&"0123456789abcdef".repeat(REPEATS)),
                "tail bytes incomplete or out of order: collected {} bytes",
                bytes.len()
            );
            assert!(text.contains("TAIL_DONE_end"));
            tokio::time::timeout(Duration::from_secs(5), &mut server).await???;
            assert!(!endpoint.exists());
            Ok(())
        }

        #[tokio::test]
        async fn owner_take_control_and_stop_are_not_blocked_by_full_events_channel(
        ) -> Result<(), Box<dyn std::error::Error>> {
            let dir = tempfile::Builder::new()
                .prefix("db-owner-workspace-ctl-")
                .tempdir_in("/tmp")?;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
            let endpoint = dir.path().join("terminal.sock");
            let config = TerminalConfig::for_project(dir.path())?;
            let (owner, commands) = mpsc::channel(8);
            let (events, observation) = mpsc::channel(1);
            let path = endpoint.clone();
            let mut server =
                tokio::spawn(async move { run(&path, config, commands, events).await });
            tokio::time::timeout(Duration::from_secs(5), async {
                while !endpoint.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            // Fill the single events slot with initial shell output and keep it full.
            tokio::time::sleep(Duration::from_millis(150)).await;
            owner
                .send(OwnerCommand::Input(
                    b"i=0; while [ $i -lt 4000 ]; do printf 'abcdefghij'; i=$((i+1)); done\n"
                        .to_vec(),
                ))
                .await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let (ack_tx, ack_rx) = oneshot::channel();
            owner.send(OwnerCommand::TakeControl(ack_tx)).await?;
            tokio::time::timeout(Duration::from_secs(1), ack_rx).await??;

            owner.send(OwnerCommand::Stop).await?;
            tokio::time::timeout(Duration::from_secs(5), &mut server).await???;
            assert!(!endpoint.exists());
            // Receiver was never drained until after Stop: prove nothing hung on it.
            drop(observation);
            Ok(())
        }
    }
}

//! A per-request, local-only CONNECT gate. This module does NOT establish OS
//! process containment or browser admission: Chromium must be verified to
//! route every connection through this gate, and native cleanup independently
//! proven before mounting a ScopedBrowserNavigator. No TLS MITM or trust
//! override. DNS resolution is fixed at construction to the owner-reviewed
//! canonical HTTPS authority.
use crate::resource_lifecycle::IdleLease;
use agentlink_domain::{DomainError, ErrorCode};
use agentlink_protocol::BrowserNavigationRequest;
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{lookup_host, TcpListener, TcpStream},
    sync::watch,
    task::{JoinHandle, JoinSet},
};

const HEADER_LIMIT: usize = 8192;
const MAX_ADDRESSES: usize = 16;
const MAX_CONCURRENT: usize = 8;
const TOTAL_CONNECTIONS: usize = 128;
const UPLOAD_LIMIT: u64 = 4 * 1024 * 1024;
const DOWNLOAD_LIMIT: u64 = 16 * 1024 * 1024;
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(3);
const CONNECT_LIMIT: Duration = Duration::from_secs(5);
const LEASE: Duration = Duration::from_secs(30);
const LIVE_IDLE: Duration = Duration::from_secs(300);

#[derive(Clone)]
struct HttpsOrigin {
    host: String,
    port: u16,
    authority: String,
}
impl HttpsOrigin {
    fn new(request: &BrowserNavigationRequest) -> Result<Self, DomainError> {
        request.validate()?;
        let authority = request
            .url
            .strip_prefix("https://")
            .and_then(|url| url.split('/').next())
            .ok_or_else(|| {
                DomainError::invalid_argument("origin gate requires reviewed canonical HTTPS URL")
            })?;
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (
                h,
                p.parse::<u16>()
                    .map_err(|_| DomainError::invalid_argument("invalid origin port"))?,
            ),
            None => (authority, 443),
        };
        Ok(Self {
            host: host.to_owned(),
            port,
            authority: format!("{host}:{port}"),
        })
    }
}
fn network_error() -> DomainError {
    DomainError::new(ErrorCode::NetworkFailure, "private origin gate unavailable")
}
fn cleanup_unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "private origin gate cleanup unconfirmed",
    )
}

#[derive(Default)]
struct Counters {
    admitted: AtomicU64,
    denied: AtomicU64,
    upload: AtomicU64,
    download: AtomicU64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OriginProxyEvidence {
    pub admitted_connects: u64,
    pub denied_requests: u64,
    pub uploaded_bytes: u64,
    pub downloaded_bytes: u64,
}
impl Counters {
    fn evidence(&self) -> OriginProxyEvidence {
        OriginProxyEvidence {
            admitted_connects: self.admitted.load(Ordering::Acquire),
            denied_requests: self.denied.load(Ordering::Acquire),
            uploaded_bytes: self.upload.load(Ordering::Acquire),
            downloaded_bytes: self.download.load(Ordering::Acquire),
        }
    }
}

/// Private ephemeral local transport gate. Bind only IPv4 loopback, no external
/// listener. Dropping it aborts the listener and all owned client tunnels; the
/// caller must also await close() to obtain explicit resource closure.
pub struct OriginProxy {
    address: SocketAddr,
    host: String,
    worker: Option<JoinHandle<()>>,
    counters: Arc<Counters>,
    cleanup_confirmed: bool,
    idle: watch::Sender<Option<IdleLease>>,
    renewable: bool,
}

// The watchdog must also be notified if the worker is cancelled or panics,
// not just when it exits normally (for example after its connection budget).
struct RetireRouteOnExit(watch::Sender<Option<IdleLease>>);
impl Drop for RetireRouteOnExit {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

impl OriginProxy {
    pub async fn bind(request: &BrowserNavigationRequest) -> Result<Self, DomainError> {
        Self::bind_inner(request, false).await
    }
    pub async fn bind_live(request: &BrowserNavigationRequest) -> Result<Self, DomainError> {
        Self::bind_inner(request, true).await
    }
    async fn bind_inner(
        request: &BrowserNavigationRequest,
        live: bool,
    ) -> Result<Self, DomainError> {
        request.validate()?;
        let http = live && request.url.starts_with("http://127.0.0.1:");
        let origin = if http {
            let url = reqwest::Url::parse(&request.url).map_err(|_| network_error())?;
            let port = url.port().ok_or_else(network_error)?;
            HttpsOrigin {
                host: "127.0.0.1".into(),
                port,
                authority: format!("127.0.0.1:{port}"),
            }
        } else {
            HttpsOrigin::new(request)?
        };
        let resolved = tokio::time::timeout(
            CONNECT_LIMIT,
            lookup_host((origin.host.as_str(), origin.port)),
        )
        .await
        .map_err(|_| network_error())?
        .map_err(|_| network_error())?
        .take(MAX_ADDRESSES + 1)
        .collect::<Vec<_>>();
        if resolved.is_empty()
            || resolved.len() > MAX_ADDRESSES
            || resolved.iter().any(|a| {
                a.ip().is_unspecified()
                    || a.ip().is_multicast()
                    || a.ip() == IpAddr::V4(Ipv4Addr::BROADCAST)
                    || a.port() != origin.port
            })
        {
            return Err(network_error());
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| network_error())?;
        let address = listener.local_addr().map_err(|_| network_error())?;
        let host = origin.host;
        let pinned = Arc::new(Pinned {
            authority: origin.authority,
            endpoints: resolved,
            http,
            live,
        });
        let counters = Arc::new(Counters::default());
        let idle = IdleLease::new(Instant::now(), if live { LIVE_IDLE } else { LEASE })
            .ok_or_else(network_error)?;
        let (idle, changes) = watch::channel(Some(idle));
        let retirement = RetireRouteOnExit(idle.clone());
        let worker_counters = counters.clone();
        let worker = tokio::spawn(async move {
            let _retirement = retirement;
            serve(listener, pinned, worker_counters, changes).await;
        });
        Ok(Self {
            address,
            host,
            worker: Some(worker),
            counters,
            cleanup_confirmed: false,
            idle,
            renewable: live,
        })
    }

    /// Fixed, locally constructed arguments for a future isolated Chromium
    /// adapter. Never concatenate with caller-provided flags. Use the pinned
    /// native executable, clear the environment/profile, and enforce cleanup.
    /// This convenience function does not certify that the OS or Chromium
    /// honors all flags; that remains a separate platform acceptance gate.
    #[must_use]
    pub fn agent_browser_network_args(&self) -> Vec<String> {
        let mut flags = vec![
            "--proxy".into(),
            format!("http://{}", self.address),
            "--allowed-domains".into(),
            self.host.clone(),
        ];
        let mut chromium_args=String::from("--proxy-bypass-list=<-loopback>,--disable-quic,--disable-http2,--disable-background-networking,--disable-dns-prefetch,--disable-extensions,--disable-sync,--auth-schemes=basic,--webrtc-ip-handling-policy=disable_non_proxied_udp");
        if cfg!(target_os = "macos") {
            chromium_args.push_str(",--use-mock-keychain");
        }
        flags.extend(["--args".into(), chromium_args]);
        flags
    }

    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Only the target-approved live browser operation may renew its idle
    /// route. No remote token can reopen an expired or exhausted gate.
    pub fn renew_live(&self) -> Result<(), DomainError> {
        if self.renewable
            && self.worker.as_ref().is_some_and(|task| !task.is_finished())
            && self.idle.send_if_modified(|slot| {
                slot.as_mut().is_some_and(|idle| idle.renew(Instant::now()))
            })
        {
            return Ok(());
        }
        Err(network_error())
    }

    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(windows, target_arch = "x86_64")
    ))]
    pub(super) fn observe_idle(&self) -> watch::Receiver<Option<IdleLease>> {
        self.idle.subscribe()
    }

    pub async fn close(&mut self) -> Result<OriginProxyEvidence, DomainError> {
        self.idle.send_replace(None);
        // Keep ownership while awaiting: a cancelled close may be retried.
        if let Some(task) = self.worker.as_mut() {
            self.cleanup_confirmed =
                match tokio::time::timeout(Duration::from_secs(2), &mut *task).await {
                    Ok(result) => result.is_ok(),
                    Err(_) => {
                        task.abort();
                        let _ = task.await;
                        false
                    }
                };
            self.worker.take();
        }
        if !self.cleanup_confirmed {
            return Err(cleanup_unknown());
        }
        Ok(self.counters.evidence())
    }
}
impl Drop for OriginProxy {
    fn drop(&mut self) {
        self.idle.send_replace(None);
        if let Some(task) = self.worker.take() {
            task.abort();
        }
    }
}
struct Pinned {
    authority: String,
    endpoints: Vec<SocketAddr>,
    http: bool,
    live: bool,
}

async fn idle_ended(mut changes: watch::Receiver<Option<IdleLease>>) {
    loop {
        let deadline = {
            let current = changes.borrow_and_update();
            let Some(live) = current.filter(|idle| idle.is_live(Instant::now())) else {
                return;
            };
            live.deadline()
        };
        tokio::select! {
            result = changes.changed() => if result.is_err() { return; },
            // Re-read under the lock; an on-time renewal may already have won.
            () = tokio::time::sleep_until(deadline.into()) => {}
        }
    }
}

async fn serve(
    listener: TcpListener,
    pinned: Arc<Pinned>,
    counters: Arc<Counters>,
    changes: watch::Receiver<Option<IdleLease>>,
) {
    let mut tasks = JoinSet::new();
    let ended = idle_ended(changes.clone());
    tokio::pin!(ended);
    let mut accepted = 0usize;
    loop {
        tokio::select! {biased;
            _=&mut ended=>break,
            _=tasks.join_next(),if !tasks.is_empty()=>{},
            stream=listener.accept()=>{
                let Ok((stream,addr))=stream else{break};
                // Timer scheduling must never admit a connection past the recorded lease.
                if !addr.ip().is_loopback() || !changes.borrow().is_some_and(|idle| idle.is_live(Instant::now())) {break;}
                accepted+=1;
                if accepted>if pinned.live {512}else{TOTAL_CONNECTIONS}{break;}
                if tasks.len()>=MAX_CONCURRENT{
                    counters.denied.fetch_add(1,Ordering::Relaxed);
                    drop(stream);continue;
                }
                let pinned=pinned.clone();let counters=counters.clone();
                tasks.spawn(async move{let _=handle(stream,&pinned,&counters).await;});
            }
        }
    }
    // Listener and every stream owned by a child are gone before close receipt.
    drop(listener);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
}

async fn read_request(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(512);
    while head.len() < HEADER_LIMIT {
        let byte = stream.read_u8().await?;
        head.push(byte);
        if head.ends_with(b"\r\n\r\n") {
            return Ok(head);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "CONNECT header limit",
    ))
}
fn request_allowed(raw: &[u8], authority: &str) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let Some(header) = text.strip_suffix("\r\n\r\n") else {
        return false;
    };
    if !header
        .bytes()
        .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        return false;
    }
    let mut lines = header.split("\r\n");
    let Some(line) = lines.next() else {
        return false;
    };
    let mut fields = line.split(' ');
    if fields.next() != Some("CONNECT")
        || fields.next() != Some(authority)
        || fields.next() != Some("HTTP/1.1")
        || fields.next().is_some()
    {
        return false;
    }
    let mut host_seen = false;
    let mut length_seen = false;
    for line in lines {
        let Some((key, value)) = line.split_once(':') else {
            return false;
        };
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.contains(['\r', '\n'])
        {
            return false;
        }
        let trimmed = value.trim_matches([' ', '\t']);
        if key.eq_ignore_ascii_case("host") {
            if host_seen || trimmed != authority {
                return false;
            }
            host_seen = true;
        } else if key.eq_ignore_ascii_case("content-length") {
            if length_seen || trimmed != "0" {
                return false;
            }
            length_seen = true;
        } else if key.eq_ignore_ascii_case("transfer-encoding")
            || key.eq_ignore_ascii_case("proxy-authorization")
            || key.eq_ignore_ascii_case("authorization")
            || key.eq_ignore_ascii_case("expect")
            || key.eq_ignore_ascii_case("upgrade")
        {
            return false;
        }
    }
    host_seen
}
fn client_hello_prefix(bytes: &[u8; 6]) -> bool {
    // Recognize only TLS handshake record / ClientHello before opening the
    // upstream socket. This is NOT TLS authentication, decryption or parsing;
    // the browser validates the actual TLS handshake end to end.
    bytes[0] == 0x16
        && bytes[1] == 0x03
        && (1..=3).contains(&bytes[2])
        && (4..=16384).contains(&u16::from_be_bytes([bytes[3], bytes[4]]))
        && bytes[5] == 0x01
}
async fn deny(stream: &mut TcpStream, counters: &Counters) -> io::Result<()> {
    counters.denied.fetch_add(1, Ordering::Relaxed);
    stream
        .write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
        .await?;
    stream.shutdown().await
}
fn reserve(counter: &AtomicU64, len: usize, max: u64) -> io::Result<()> {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            value.checked_add(len as u64).filter(|total| *total <= max)
        })
        .map(|_| ())
        .map_err(|_| io::Error::other("private origin byte budget"))
}
async fn relay_bytes<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    mut read: R,
    mut write: W,
    counter: &AtomicU64,
    max: u64,
) -> io::Result<()> {
    let mut bytes = [0u8; 16 * 1024];
    loop {
        let len = read.read(&mut bytes).await?;
        if len == 0 {
            return write.shutdown().await;
        }
        reserve(counter, len, max)?;
        write.write_all(&bytes[..len]).await?;
    }
}
async fn handle(mut client: TcpStream, pinned: &Pinned, counters: &Counters) -> io::Result<()> {
    let raw = match tokio::time::timeout(HANDSHAKE_LIMIT, read_request(&mut client)).await {
        Ok(Ok(raw)) => raw,
        _ => return deny(&mut client, counters).await,
    };
    if pinned.http {
        return handle_http(client, pinned, counters, &raw).await;
    }
    if !request_allowed(&raw, &pinned.authority) {
        return deny(&mut client, counters).await;
    }
    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    let mut first = [0u8; 6];
    let prefix = tokio::time::timeout(HANDSHAKE_LIMIT, client.read_exact(&mut first)).await;
    if !matches!(prefix, Ok(Ok(_))) || !client_hello_prefix(&first) {
        counters.denied.fetch_add(1, Ordering::Relaxed);
        return client.shutdown().await;
    }
    // Connect solely to DNS answers resolved once at approval. Do not resolve
    // again on request or accept a hostname/address anywhere else.
    let mut upstream = tokio::time::timeout(
        CONNECT_LIMIT,
        TcpStream::connect(pinned.endpoints.as_slice()),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "private origin connect timeout"))??;
    counters.admitted.fetch_add(1, Ordering::Relaxed);
    reserve(&counters.upload, first.len(), UPLOAD_LIMIT)?;
    upstream.write_all(&first).await?;
    let (client_read, client_write) = client.split();
    let (upstream_read, upstream_write) = upstream.split();
    tokio::try_join!(
        relay_bytes(client_read, upstream_write, &counters.upload, UPLOAD_LIMIT),
        relay_bytes(
            upstream_read,
            client_write,
            &counters.download,
            DOWNLOAD_LIMIT
        ),
    )?;
    Ok(())
}

/// HTTP is permitted only for an explicitly selected literal IPv4 loopback
/// origin. Parse one bounded request, never tunnel arbitrary bytes; upstream
/// uses a private no-proxy client and cannot follow a redirect. Chromium's
/// renderer sees the real URL and executes its ordinary page code.
async fn handle_http(
    mut stream: TcpStream,
    pinned: &Pinned,
    counters: &Counters,
    head: &[u8],
) -> io::Result<()> {
    let invalid = || io::Error::other("invalid loopback browser proxy request");
    let parsed=||->io::Result<(reqwest::Method,reqwest::Url,reqwest::header::HeaderMap,usize)>{
        let raw=std::str::from_utf8(head).map_err(|_|invalid())?;
        let mut lines=raw.strip_suffix("\r\n\r\n").ok_or_else(invalid)?.split("\r\n");
        let line=lines.next().ok_or_else(invalid)?;let mut fields=line.split(' ');
        let method=match fields.next(){Some("GET")=>reqwest::Method::GET,Some("HEAD")=>reqwest::Method::HEAD,Some("POST")=>reqwest::Method::POST,Some("PUT")=>reqwest::Method::PUT,Some("PATCH")=>reqwest::Method::PATCH,Some("DELETE")=>reqwest::Method::DELETE,Some("OPTIONS")=>reqwest::Method::OPTIONS,_=>return Err(invalid())};
        let target=fields.next().ok_or_else(invalid)?;
        let u=reqwest::Url::parse(target).map_err(|_|invalid())?;
        if !target.starts_with(&format!("http://{}/",pinned.authority))||u.scheme()!="http"||u.host_str()!=Some("127.0.0.1")||u.port()!=pinned.endpoints.first().map(std::net::SocketAddr::port)||!u.username().is_empty()||u.password().is_some()||u.fragment().is_some()||fields.next()!=Some("HTTP/1.1")||fields.next().is_some(){return Err(invalid());}
        let mut host=false;let mut length=None;let mut headers=reqwest::header::HeaderMap::new();
        for line in lines {
            let (key,value)=line.split_once(':').ok_or_else(invalid)?;let k=key.to_ascii_lowercase();let value=value.trim();
            if k=="host" {if host||value!=pinned.authority{return Err(invalid());}host=true;}
            else if k=="content-length" {if length.is_some(){return Err(invalid());}length=Some(value.parse::<usize>().map_err(|_|invalid())?);}
            else if matches!(k.as_str(),"transfer-encoding"|"upgrade"|"authorization"|"proxy-authorization"|"expect"){return Err(invalid())}
            else if matches!(k.as_str(),"accept"|"accept-language"|"content-type"|"origin"|"referer"|"user-agent"|"cookie"|"sec-fetch-mode"|"sec-fetch-site"|"sec-fetch-dest"){
                // Cookies, if created by the temporary profile, stay between that
                // profile and its exact origin. No system/user credentials.
                let name=reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|_|invalid())?;
                let val=reqwest::header::HeaderValue::from_str(value).map_err(|_|invalid())?;
                headers.append(name,val);
            }
        }
        let n=length.unwrap_or(0);if !host||n>1024*1024{return Err(invalid())}
        Ok((method,u,headers,n))
    };
    let (method, url, headers, n) = match parsed() {
        Ok(v) => v,
        Err(_) => return deny(&mut stream, counters).await,
    };
    reserve(&counters.upload, head.len() + n, UPLOAD_LIMIT)?;
    let mut body = vec![0; n];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut body))
        .await
        .map_err(|_| invalid())??;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| invalid())?;
    let mut response = client
        .request(method.clone(), url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(|_| invalid())?;
    counters.admitted.fetch_add(1, Ordering::Relaxed);
    let status = response.status().as_u16();
    let mut out = format!("HTTP/1.1 {status} Browser Proxy\r\nConnection: close\r\n").into_bytes();
    for (name, value) in response.headers() {
        if matches!(
            name.as_str(),
            "connection"
                | "transfer-encoding"
                | "content-length"
                | "keep-alive"
                | "proxy-authenticate"
                | "alt-svc"
                | "upgrade"
                | "trailer"
        ) {
            continue;
        }
        if value.as_bytes().iter().any(|b| matches!(*b, b'\r' | b'\n')) {
            return Err(invalid());
        }
        out.extend_from_slice(name.as_str().as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    let mut result = Vec::new();
    if method != reqwest::Method::HEAD {
        while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
            reserve(&counters.download, chunk.len(), DOWNLOAD_LIMIT)?;
            result.extend_from_slice(&chunk);
        }
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", result.len()).as_bytes());
    stream.write_all(&out).await?;
    stream.write_all(&result).await?;
    stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    async fn headers(stream: &mut TcpStream, data: &str) -> io::Result<String> {
        stream.write_all(data.as_bytes()).await?;
        let r = tokio::time::timeout(Duration::from_secs(2), read_request(stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "fixture response"))??;
        String::from_utf8(r).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "fixture"))
    }

    async fn assert_closed(stream: &mut TcpStream) -> TestResult {
        let mut bytes = [0u8; 1];
        let result = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut bytes)).await?;
        assert!(
            matches!(result, Ok(0))
                || matches!(result,Err(ref e) if e.kind()==io::ErrorKind::ConnectionReset)
        );
        Ok(())
    }

    #[tokio::test]
    async fn delayed_live_worker_cannot_renew_an_expired_route() -> TestResult {
        let req = BrowserNavigationRequest {
            url: "http://127.0.0.1:3333/fixture".into(),
        };
        let mut proxy = OriginProxy::bind_live(&req).await?;
        let mut owned_client = TcpStream::connect(proxy.address()).await?;
        let mut observer = proxy.idle.subscribe();
        proxy.renew_live()?;
        assert!(observer
            .borrow_and_update()
            .is_some_and(|lease| lease.is_live(Instant::now())));
        // No yield between making the lease stale and attempting renewal.
        let old = Instant::now() - LIVE_IDLE;
        let expired = IdleLease::new(old, LIVE_IDLE).unwrap();
        proxy.idle.send_replace(Some(expired));
        assert!(!proxy.worker.as_ref().unwrap().is_finished());
        assert!(proxy.renew_live().is_err());
        assert_eq!(observer.borrow().unwrap().deadline(), expired.deadline());
        drop(
            tokio::time::timeout(Duration::from_secs(2), observer.wait_for(Option::is_none))
                .await??,
        );
        assert_closed(&mut owned_client).await?;
        proxy.close().await?;
        Ok(())
    }

    #[tokio::test]
    async fn explicit_close_interrupts_the_lease_and_can_be_awaited_after_cancellation(
    ) -> TestResult {
        let req = BrowserNavigationRequest {
            url: "https://127.0.0.1:3333/fixture".into(),
        };
        let mut proxy = OriginProxy::bind(&req).await?;
        let mut owned_client = TcpStream::connect(proxy.address()).await?;
        assert!(
            proxy.renew_live().is_err(),
            "fixed-duration routes cannot be extended"
        );
        let observer = proxy.idle.subscribe();
        tokio::select! { biased;
            result = proxy.close() => panic!("close finished before the worker was woken: {result:?}"),
            () = std::future::ready(()) => {},
        }
        assert!(observer.borrow().is_none());
        proxy.close().await?;
        proxy.close().await?;
        assert_closed(&mut owned_client).await?;
        Ok(())
    }

    #[tokio::test]
    async fn unconfirmed_worker_exit_is_not_a_successful_close_on_retry() -> TestResult {
        let req = BrowserNavigationRequest {
            url: "http://127.0.0.1:3333/fixture".into(),
        };
        let mut proxy = OriginProxy::bind_live(&req).await?;
        let mut observer = proxy.idle.subscribe();
        proxy.worker.as_ref().unwrap().abort();
        drop(
            tokio::time::timeout(Duration::from_secs(2), observer.wait_for(Option::is_none))
                .await??,
        );
        assert!(proxy.close().await.is_err());
        assert!(proxy.close().await.is_err());
        assert!(proxy.renew_live().is_err());
        Ok(())
    }

    #[tokio::test]
    async fn approved_tls_tunnel_and_origin_denials_with_verified_teardown() -> TestResult {
        let approved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let a = approved.local_addr()?;
        let b = other.local_addr()?;
        let req = BrowserNavigationRequest {
            url: format!("https://{a}/fixture"),
        };
        let mut proxy = OriginProxy::bind(&req).await?;
        assert_eq!(proxy.address().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        let addr = proxy.address();
        for req in [
            format!("CONNECT {b} HTTP/1.1\r\nHost: {b}\r\n\r\n"),
            format!("GET http://{a}/fixture HTTP/1.1\r\nHost: {a}\r\n\r\n"),
            format!(
                "CONNECT localhost:{} HTTP/1.1\r\nHost: localhost:{}\r\n\r\n",
                a.port(),
                a.port()
            ),
            format!("CONNECT {a} HTTP/1.1\r\nHost: {a}\r\nHost: {b}\r\n\r\n"),
            format!("CONNECT {a} HTTP/1.1\r\nHost: {a}\r\nTransfer-Encoding: chunked\r\n\r\n"),
            format!("CONNECT {a} HTTP/1.1\r\nHost: {a}\r\nContent-Length: 20\r\n\r\n"),
        ] {
            let mut c = TcpStream::connect(addr).await?;
            assert!(headers(&mut c, &req).await?.starts_with("HTTP/1.1 403"));
        }
        let valid =
            format!("CONNECT {a} HTTP/1.1\r\nHost: {a}\r\nProxy-Connection: keep-alive\r\n\r\n");
        let mut downgrade = TcpStream::connect(addr).await?;
        assert!(headers(&mut downgrade, &valid)
            .await?
            .starts_with("HTTP/1.1 200"));
        downgrade
            .write_all(b"GET /fixture HTTP/1.1\r\n\r\n")
            .await?;
        assert_closed(&mut downgrade).await?;
        let mut c = TcpStream::connect(addr).await?;
        assert!(headers(&mut c, &valid).await?.starts_with("HTTP/1.1 200"));
        // Synthetic record prefix tests the transport gate, not TLS validity.
        // Genuine TLS and certificate validation are independent acceptance.
        let hello = [0x16, 0x03, 0x01, 0, 8, 0x01, 0, 0, 4, 1, 2, 3, 4];
        c.write_all(&hello).await?;
        let (mut remote, _) =
            tokio::time::timeout(Duration::from_secs(2), approved.accept()).await??;
        let mut received = [0u8; 13];
        remote.read_exact(&mut received).await?;
        assert_eq!(received, hello);
        remote.write_all(b"fixture-ciphertext").await?;
        let mut returned = [0u8; 18];
        c.read_exact(&mut returned).await?;
        assert_eq!(&returned, b"fixture-ciphertext");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), other.accept())
                .await
                .is_err()
        );
        let evidence = proxy.close().await?;
        assert_eq!(evidence.denied_requests, 7);
        assert_eq!(evidence.admitted_connects, 1);
        assert_eq!(evidence.uploaded_bytes, 13);
        assert_eq!(evidence.downloaded_bytes, 18);
        assert_closed(&mut remote).await?;
        assert_closed(&mut c).await?;
        assert_eq!(proxy.close().await?, evidence);
        assert!(TcpStream::connect(addr).await.is_err());
        Ok(())
    }

    #[test]
    fn narrow_header_and_tls_prefix_validation() {
        assert!(!request_allowed(
            b"CONNECT approved.test:443 HTTP/1.1\r\nHost: evil.test:443\r\n\r\n",
            "approved.test:443"
        ));
        assert!(!request_allowed(b"CONNECT approved.test:443 HTTP/1.1\r\nHost: approved.test:443\r\nProxy-Authorization: Basic abc\r\n\r\n","approved.test:443"));
        assert!(!client_hello_prefix(b"GET /x"));
        assert!(client_hello_prefix(&[0x16, 0x03, 0x01, 0, 8, 0x01]));
        let invalid = BrowserNavigationRequest {
            url: "http://127.0.0.1:8080/fixture".into(),
        };
        assert!(HttpsOrigin::new(&invalid).is_err());
    }
}

#[cfg(all(test, unix))]
mod genuine_tls_fixture {
    use super::*;
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        process::Command,
    };
    const SERVER: &str = r#"
import http.server,ssl,sys,threading,pathlib
root=pathlib.Path(sys.argv[1])
class Other(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  (root/'other-hit').write_text('unexpected')
  self.send_response(200);self.end_headers();self.wfile.write(b'wrong-origin')
 def log_message(self,*args):pass
other=http.server.ThreadingHTTPServer(('127.0.0.1',0),Other)
class Approved(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  with (root/'approved-log').open('a') as f:f.write(self.path+'\n')
  routes={'/redirect-port':f'https://127.0.0.1:{other.server_port}/marker','/downgrade':f'http://127.0.0.1:{other.server_port}/marker','/redirect-host':f'https://localhost:{other.server_port}/marker'}
  if self.path in routes:
   self.send_response(302);self.send_header('Location',routes[self.path]);self.end_headers()
  else:
   self.send_response(200);self.end_headers();self.wfile.write(b'origin-fixture-ok')
 def log_message(self,*args):pass
approved=http.server.ThreadingHTTPServer(('127.0.0.1',0),Approved)
tls=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(root/'cert.pem',root/'key.pem')
for s in approved,other:
 s.socket=tls.wrap_socket(s.socket,server_side=True);threading.Thread(target=s.serve_forever,daemon=True).start()
print(approved.server_port,other.server_port,flush=True)
threading.Event().wait()
"#;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    async fn probe(
        proxy: SocketAddr,
        certificate: Option<&std::path::Path>,
        url: &str,
    ) -> Result<std::process::Output, Box<dyn std::error::Error>> {
        let mut cmd = Command::new("curl");
        cmd.args([
            "--silent",
            "--show-error",
            "--fail",
            "--connect-timeout",
            "2",
            "--max-time",
            "5",
            "--location",
            "--proto",
            "=https,http",
            "--proto-redir",
            "=https,http",
            "--noproxy",
            "",
            "--proxy",
            &format!("http://{proxy}"),
        ]);
        if let Some(cert) = certificate {
            cmd.arg("--cacert").arg(cert);
        }
        cmd.arg(url)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").ok_or("missing test PATH")?)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        Ok(tokio::time::timeout(Duration::from_secs(7), cmd.output()).await??)
    }
    #[tokio::test]
    #[ignore = "opt-in local Python + OpenSSL + curl, certificate trusted only by this fixture"]
    async fn actual_https_certificate_validation_and_cross_origin_redirects() -> TestResult {
        use std::process::Stdio;
        let dir = tempfile::tempdir()?;
        let conf = dir.path().join("req.cnf");
        std::fs::write(&conf,"[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=v3\n[dn]\nCN=AgentLink ephemeral origin fixture\n[v3]\nsubjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,digitalSignature,keyEncipherment,keyCertSign\n")?;
        let cert = dir.path().join("cert.pem");
        let key = dir.path().join("key.pem");
        let out = Command::new("openssl")
            .args([
                "req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-config",
            ])
            .arg(&conf)
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .kill_on_drop(true)
            .output()
            .await?;
        assert!(out.status.success(), "local certificate generation failed");
        let mut fixture = Command::new("python3")
            .args(["-u", "-c", SERVER])
            .arg(dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = fixture.stdout.take().ok_or("fixture stdout missing")?;
        let mut line = String::new();
        tokio::time::timeout(
            Duration::from_secs(4),
            BufReader::new(stdout).read_line(&mut line),
        )
        .await??;
        let (approved, other) = line.trim().split_once(' ').ok_or("fixture ports missing")?;
        let request = BrowserNavigationRequest {
            url: format!("https://127.0.0.1:{approved}/fixture"),
        };
        let mut proxy = OriginProxy::bind(&request).await?;
        let proxy_addr = proxy.address();
        let authentic = probe(proxy_addr, Some(&cert), &request.url).await?;
        assert!(
            authentic.status.success(),
            "genuine TLS fixture: {}",
            String::from_utf8_lossy(&authentic.stderr)
        );
        assert_eq!(authentic.stdout, b"origin-fixture-ok");
        let wrong_trust = probe(proxy_addr, None, &request.url).await?;
        assert!(
            !wrong_trust.status.success(),
            "untrusted local cert accepted"
        );
        let wrong_trust_stderr = String::from_utf8_lossy(&wrong_trust.stderr).to_lowercase();
        assert!(wrong_trust_stderr.contains("certificate"));
        for path in ["redirect-port", "redirect-host", "downgrade"] {
            let result = probe(
                proxy_addr,
                Some(&cert),
                &format!("https://127.0.0.1:{approved}/{path}"),
            )
            .await?;
            assert!(
                !result.status.success(),
                "unexpected origin redirect accepted"
            );
        }
        let direct = probe(
            proxy_addr,
            Some(&cert),
            &format!("https://127.0.0.1:{other}/marker"),
        )
        .await?;
        assert!(!direct.status.success());
        assert!(!dir.path().join("other-hit").exists());
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(browser) = std::env::var_os("AGENTLINK_TEST_AGENT_BROWSER") {
            native_negative_probe(&proxy, std::path::Path::new(&browser), &request.url, other)
                .await?;
        }
        let evidence = proxy.close().await?;
        assert!(
            evidence.admitted_connects >= 5 && evidence.denied_requests >= 4,
            "unexpected CONNECT evidence: {evidence:?}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("approved-log"))?
                .lines()
                .collect::<Vec<_>>(),
            vec!["/fixture", "/redirect-port", "/redirect-host", "/downgrade"]
        );
        assert!(TcpStream::connect(proxy_addr).await.is_err());
        fixture.kill().await?;
        Ok(())
    }
    // Agent Browser v0.45.1 supports custom --ca-cert on Linux only. We
    // deliberately do not modify macOS trust or use certificate bypass flags.
    // The negative native test confirms normal TLS validation and the exact
    // proxy gate are both active before any HTTP document can run.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    async fn native_negative_probe(
        proxy: &OriginProxy,
        bin: &std::path::Path,
        approved: &str,
        other: &str,
    ) -> TestResult {
        use sha2::{Digest, Sha256};
        let bin = bin.canonicalize()?;
        assert_eq!(
            hex::encode(Sha256::digest(std::fs::read(&bin)?)),
            "2d066f18d715ef7e89eb5bd4026cd2a266e9532c9e1dcd07fe018bdf87183fc7"
        );
        let root = tempfile::Builder::new()
            .prefix("db-origin-")
            .tempdir_in("/tmp")?;
        for d in ["h", "t", "r", "c", "d", "s", "sock"] {
            std::fs::create_dir(root.path().join(d))?
        }
        let run = |args: Vec<String>| {
            let mut cmd = Command::new(&bin);
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root.path().join("h"))
                .env("TMPDIR", root.path().join("t"))
                .env("XDG_RUNTIME_DIR", root.path().join("r"))
                .env("XDG_CACHE_HOME", root.path().join("c"))
                .env("XDG_DATA_HOME", root.path().join("d"))
                .env("XDG_STATE_HOME", root.path().join("s"))
                .env("AGENT_BROWSER_SOCKET_DIR", root.path().join("sock"))
                .env("AGENT_BROWSER_IDLE_TIMEOUT_MS", "10000")
                .current_dir(root.path())
                .args([
                    "--namespace",
                    "strict",
                    "--session",
                    "scope",
                    "--executable-path",
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                    "--json",
                ])
                .args(proxy.agent_browser_network_args())
                .args(args)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            async move { tokio::time::timeout(Duration::from_secs(10), cmd.output()).await }
        };
        let before = proxy.counters.evidence();
        let probes = async {
            let result = run(vec!["open".into(), approved.into()]).await??;
            let failure = String::from_utf8_lossy(&result.stdout);
            if result.status.success() || !failure.contains("CERT_AUTHORITY_INVALID") {
                return Err(format!("native TLS trust/flags unexpected: {failure}").into());
            }
            let tls = proxy.counters.evidence();
            if tls.admitted_connects <= before.admitted_connects {
                return Err("native browser did not use approved tunnel".into());
            }
            for url in [
                format!("https://127.0.0.1:{other}/marker"),
                format!("http://127.0.0.1:{other}/marker"),
            ] {
                let result = run(vec!["open".into(), url]).await??;
                let failure = String::from_utf8_lossy(&result.stdout);
                if result.status.success() {
                    return Err(
                        format!("native origin gate unexpectedly allowed: {failure}").into(),
                    );
                }
            }
            let rejected = proxy.counters.evidence();
            if rejected.denied_requests < tls.denied_requests + 2 {
                return Err(format!(
                    "native driver did not route denied ports/protocols: {rejected:?}"
                )
                .into());
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        }
        .await;
        let close = run(vec!["close".into()]).await??;
        assert!(close.status.success(), "native fixture close failed");
        assert!(!root
            .path()
            .join("sock/namespaces/strict/run/scope.pid")
            .exists());
        probes?;
        eprintln!("native Agent Browser 0.45.1: normal cert rejection and strict CONNECT port/scheme rejection; scoped daemon closed");
        Ok(())
    }
}

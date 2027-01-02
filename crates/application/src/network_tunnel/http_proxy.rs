//! Controller-local HTTP/HTTPS compatibility frontend for an explicitly
//! approved, session-bound set of services. It never resolves/dials a remote
//! address itself: the connector is owned by the existing Noise data plane.
//! Merely preparing a PAC/frontend never changes operating system settings.
//! A compatible local application needs no additional proxy password, so this
//! frontend must only be used after the existing explicit BrowserSocks5 review.
use super::{
    local_rules::{LocalProxyRules, ProxyBinding},
    scope::{Destination, Scope},
};
use async_trait::async_trait;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full};
use hyper::{
    body::{Bytes, Incoming},
    header::{self, HeaderMap, HeaderName, HeaderValue},
    http::uri::Authority,
    server::conn::http1,
    service::service_fn,
    Method, Request, Response, StatusCode, Uri,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rand::{rngs::OsRng, RngCore};
use std::{
    convert::Infallible,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::{watch, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
    time::timeout,
};

const MAX_CONNECTIONS: usize = 16;
const HEADER_LIMIT: usize = 32 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Owned in-memory stream, obtained solely from the approved session connector.
pub(super) trait ProxyStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> ProxyStream for T {}

/// The native caller supplies the already authenticated stream-opening
/// capability. There is intentionally no direct socket/dns implementation here.
#[async_trait]
pub(super) trait ProxyConnector: Send + Sync + 'static {
    async fn open(&self, target: Destination) -> io::Result<Box<dyn ProxyStream>>;
}

pub(super) struct ProxyFrontend {
    listener: TcpListener,
    scope: Scope,
    path: String,
    authority: String,
}

/// Exact host and port only, no user-controlled script fragments.
fn pac_script(targets: &[Destination], loopback_port: u16) -> io::Result<String> {
    if loopback_port == 0 || targets.len() > agentlink_protocol::NETWORK_TARGET_LIMIT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let services: Vec<_> = targets.iter().map(|d| (&d.host, d.port)).collect();
    let services = serde_json::to_string(&services).map_err(io::Error::other)?;
    let proxy = serde_json::to_string(&format!("PROXY 127.0.0.1:{loopback_port}"))
        .map_err(io::Error::other)?;
    Ok(include_str!("http-proxy.pac.js")
        .replace("__APPROVED_SERVICES__", &services)
        .replace("__LOCAL_PROXY__", &proxy))
}

impl ProxyFrontend {
    /// The listener is transferred from the approved controller worker. It can
    /// never bind another interface or replace an externally owned listener.
    pub(super) fn prepare(listener: TcpListener, scope: Scope) -> io::Result<Self> {
        let address = listener.local_addr()?;
        // Only the exact same 127.0.0.1 binding as the existing forwarding lane.
        if address.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut token = [0u8; 24];
        OsRng
            .try_fill_bytes(&mut token)
            .map_err(|_| io::Error::other("PAC token unavailable"))?;
        let path = format!("/agentlink-{}.pac", hex::encode(token));
        if scope.rules().len() > agentlink_protocol::NETWORK_TARGET_LIMIT {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let authority = address.to_string();
        Ok(Self {
            listener,
            scope,
            path,
            authority,
        })
    }

    /// Only the local owner/OS lease manager gets this URL. It grants neither
    /// remote access nor access to any other local listener.
    pub(super) fn pac_url(&self) -> String {
        format!("http://{}{}", self.authority, self.path)
    }

    /// Ends listener and every local stream on stop, session loss, abort or a
    /// closed owning channel. No independent long-lived proxy remains.
    pub(super) async fn serve(
        self,
        binding: ProxyBinding,
        rules: LocalProxyRules,
        connector: Arc<dyn ProxyConnector>,
        mut owner_stop: watch::Receiver<bool>,
    ) -> io::Result<()> {
        let ProxyFrontend {
            listener,
            scope,
            path,
            authority,
        } = self;
        // Only a representable, exact subset of this live grant goes into PAC.
        // The same rules remain in the HTTP handler, so bypassing PAC cannot
        // reach an approved-but-locally-unselected destination.
        let selected = rules.project_pac(binding, &scope)?;
        let pac = Arc::new(pac_script(&selected, listener.local_addr()?.port())?);
        let mut tasks = JoinSet::new();
        let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let shared = Arc::new(Shared {
            scope,
            path,
            pac,
            authority,
            connector,
            binding,
            rules,
        });
        // Server abort must also signal detached Hyper upgrade/response drivers.
        let (stop_tx, stop_rx) = watch::channel(false);
        struct StopOnDrop(watch::Sender<bool>);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                self.0.send_replace(true);
            }
        }
        let stop_guard = StopOnDrop(stop_tx);
        let result = loop {
            tokio::select! {
                biased;
                _ = wait_stop(&mut owner_stop) => break Ok(()),
                _ = tasks.join_next(), if !tasks.is_empty() => {},
                accepted = async {
                    let permit = limit.clone().acquire_owned().await.map_err(io::Error::other)?;
                    let (socket, peer) = listener.accept().await?;
                    Ok::<_,io::Error>((socket,peer,permit))
                } => {
                    let (socket, peer, permit) = match accepted {Ok(value) => value, Err(error) => break Err(error)};
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    let context=shared.clone();
                    let stop=stop_rx.clone();
                    tasks.spawn(async move { connection(socket, context, stop, Arc::new(permit)).await; });
                }
            }
        };
        drop(listener);
        drop(stop_guard);
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        // An upgraded socket or HTTPS response driver may outlive its Hyper
        // request task. Each still owns the same connection permit until exit.
        let _closed = limit
            .acquire_many(MAX_CONNECTIONS as u32)
            .await
            .map_err(io::Error::other)?;
        result
    }
}

async fn wait_stop(stop: &mut watch::Receiver<bool>) {
    while !*stop.borrow_and_update() {
        if stop.changed().await.is_err() {
            return;
        }
    }
}

struct Shared {
    scope: Scope,
    path: String,
    pac: Arc<String>,
    authority: String,
    connector: Arc<dyn ProxyConnector>,
    binding: ProxyBinding,
    rules: LocalProxyRules,
}

type Body = UnsyncBoxBody<Bytes, hyper::Error>;
fn response(code: StatusCode, text: &'static str) -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::from_static(text.as_bytes()))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = code;
    response
}
fn failed() -> Response<Body> {
    response(StatusCode::BAD_GATEWAY, "Approved service unavailable")
}

async fn connection(
    socket: TcpStream,
    shared: Arc<Shared>,
    mut stop: watch::Receiver<bool>,
    permit: Arc<OwnedSemaphorePermit>,
) {
    let request_stop = stop.clone();
    let service = service_fn(move |req| {
        let shared = shared.clone();
        let stop = request_stop.clone();
        let permit = permit.clone();
        async move { Ok::<_, Infallible>(route(req, shared, stop, permit).await) }
    });
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(8))
        .keep_alive(false)
        .max_buf_size(HEADER_LIMIT)
        .serve_connection(TokioIo::new(socket), service)
        .with_upgrades();
    tokio::select! {
        biased;
        _=wait_stop(&mut stop)=>{},
        _=conn=>{},
    }
}

fn parse_authority(value: &str, default_port: Option<u16>) -> io::Result<Destination> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid proxy authority");
    if value.is_empty() || value.len() > 512 {
        return Err(invalid());
    }
    let (host, tail) = if let Some(rest) = value.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or_else(invalid)?;
        host.parse::<Ipv6Addr>().map_err(|_| invalid())?;
        (host, tail)
    } else if let Some((host, port)) = value.split_once(':') {
        // Retain colon in tail for the same numeric-only branch.
        (host, &value[value.len() - port.len() - 1..])
    } else {
        (value, "")
    };
    let port = if tail.is_empty() {
        default_port.ok_or_else(invalid)?
    } else {
        let number = tail.strip_prefix(':').ok_or_else(invalid)?;
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        number.parse::<u16>().map_err(|_| invalid())?
    };
    Destination::new(host, port)
}

fn request_target(req: &Request<Incoming>) -> io::Result<Destination> {
    let uri = req.uri();
    let default = if req.method() == Method::CONNECT {
        if uri.scheme().is_some() || uri.path_and_query().is_some() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        None
    } else {
        if uri.scheme_str() != Some("http") {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Some(80)
    };
    let authority = uri.authority().ok_or(io::ErrorKind::InvalidInput)?;
    let target = parse_authority(authority.as_str(), default)?;
    // Never let an absolute URL/CONNECT destination and Host disagree.
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let host = hosts
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or(io::ErrorKind::InvalidInput)?;
    if hosts.next().is_some() || parse_authority(host, default)? != target {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(target)
}

fn strip_hop_headers(headers: &mut HeaderMap) {
    // RFC 9110 Connection options nominate additional hop-by-hop fields.
    let names: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in names {
        headers.remove(name);
    }
    for field in [
        "connection",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authorization",
        "keep-alive",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(field);
    }
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
}

async fn route(
    mut req: Request<Incoming>,
    shared: Arc<Shared>,
    mut stop: watch::Receiver<bool>,
    permit: Arc<OwnedSemaphorePermit>,
) -> Response<Body> {
    if *stop.borrow() {
        return failed();
    }
    // PAC bootstrap route is origin-form only and names this actual
    // loopback listener. It is not a general request/asset server.
    if req.uri().scheme().is_none()
        && req.uri().authority().is_none()
        && req
            .uri()
            .path_and_query()
            .is_some_and(|p| p.as_str() == shared.path)
        && req.method() == Method::GET
        && req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            == Some(shared.authority.as_str())
    {
        let mut reply = Response::new(
            Full::new(Bytes::copy_from_slice(shared.pac.as_bytes()))
                .map_err(|never| match never {})
                .boxed_unsync(),
        );
        reply.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-ns-proxy-autoconfig"),
        );
        reply.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-cache, max-age=0"),
        );
        return reply;
    }

    let Ok(target) = request_target(&req) else {
        return response(StatusCode::BAD_REQUEST, "Invalid proxy destination");
    };
    if !shared.scope.allows(&target) || !shared.rules.selects_exact_proxy(shared.binding, &target) {
        return response(StatusCode::FORBIDDEN, "Destination not approved");
    }
    let connect = req.method() == Method::CONNECT;
    if req.headers().contains_key(header::UPGRADE)
        || (connect
            && (req.headers().contains_key(header::TRANSFER_ENCODING)
                || req
                    .headers()
                    .get(header::CONTENT_LENGTH)
                    .is_some_and(|n| n != "0")))
    {
        return response(StatusCode::BAD_REQUEST, "Unsupported proxy request");
    }
    let opened = tokio::select! {
        biased;
        _=wait_stop(&mut stop)=>return failed(),
        result=timeout(OPEN_TIMEOUT, shared.connector.open(target.clone()))=>result,
    };
    let Ok(Ok(upstream)) = opened else {
        return failed();
    };
    if connect {
        let upgraded = hyper::upgrade::on(&mut req);
        tokio::spawn(async move {
            let _permit = permit;
            let work = async move {
                if let Ok(Ok(client)) = timeout(OPEN_TIMEOUT, upgraded).await {
                    let mut client = TokioIo::new(client);
                    let mut upstream = upstream;
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
            };
            tokio::select! {
                biased;
                _=wait_stop(&mut stop)=>{},
                _=work=>{},
            }
        });
        return response(StatusCode::OK, "");
    }
    // Plain HTTP: use Hyper again at the target side, forwarding one
    // origin-form message. Strip proxy-only/hop credentials and rebuild Host.
    let origin = match req
        .uri()
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/")
        .parse::<Uri>()
    {
        Ok(uri) => uri,
        Err(_) => return response(StatusCode::BAD_REQUEST, "Invalid proxy path"),
    };
    let host = if target.host.contains(':') {
        format!("[{}]:{}", target.host, target.port)
    } else {
        format!("{}:{}", target.host, target.port)
    };
    let Ok(authority) = host.parse::<Authority>() else {
        return response(StatusCode::BAD_REQUEST, "Invalid proxy host");
    };
    let Ok(host) = HeaderValue::from_str(authority.as_str()) else {
        return response(StatusCode::BAD_REQUEST, "Invalid proxy host");
    };
    *req.uri_mut() = origin;
    strip_hop_headers(req.headers_mut());
    req.headers_mut().insert(header::HOST, host);

    let req = req.map(|body| {
        body.map_frame(|mut frame| {
            // Never forward proxy-specific/hop-by-hop trailer fields. A target only
            // receives the body bytes of the HTTP message.
            if let Some(trailers) = frame.trailers_mut() {
                trailers.clear();
            }
            frame
        })
    });
    let Ok((mut sender, driver)) =
        hyper::client::conn::http1::handshake(TokioIo::new(upstream)).await
    else {
        return failed();
    };
    let mut driver_stop = stop.clone();
    let driver = tokio::spawn(async move {
        let _permit = permit;
        tokio::select! {
            biased;
            _=wait_stop(&mut driver_stop)=>{},
            _=driver=>{},
        }
    });
    let result = tokio::select! {
        biased;
        _=wait_stop(&mut stop)=>{driver.abort();return failed();},
        result=timeout(RESPONSE_TIMEOUT, sender.send_request(req))=>result,
    };
    match result {
        Ok(Ok(mut upstream_response)) => {
            // An ordinary HTTP response must not silently become a different
            // protocol/forwarding tunnel; TLS is already supported via CONNECT.
            if upstream_response.status() == StatusCode::SWITCHING_PROTOCOLS {
                driver.abort();
                return failed();
            }
            strip_hop_headers(upstream_response.headers_mut());
            upstream_response.map(|body| {
                body.map_frame(|mut frame| {
                    if let Some(trailers) = frame.trailers_mut() {
                        trailers.clear();
                    }
                    frame
                })
                .boxed_unsync()
            })
        }
        _ => {
            driver.abort();
            failed()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::SocketAddr, sync::Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const HEADER: &str = "GET /fixture HTTP/1.1\r\nHost: api.fixture.invalid:8080\r\n";
    #[derive(Default)]
    struct Fixture {
        opens: Mutex<Vec<Destination>>,
        received: Mutex<Vec<u8>>,
    }
    /// The only implementation of a remote connector in these tests: a
    /// deterministic in-memory endpoint, never a real network destination.
    #[derive(Clone)]
    struct FakeConnector(Arc<Fixture>);
    #[async_trait]
    impl ProxyConnector for FakeConnector {
        async fn open(&self, target: Destination) -> io::Result<Box<dyn ProxyStream>> {
            self.0
                .opens
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?
                .push(target.clone());
            let (client, mut server) = tokio::io::duplex(16 * 1024);
            let fixture = self.0.clone();
            tokio::spawn(async move {
                if target.port == 443 {
                    // Synthetic TLS-like opaque bytes are merely echoed. No
                    // TLS interception, parsing, or target credential access.
                    let mut buf = [0u8; 256];
                    while let Ok(n) = server.read(&mut buf).await {
                        if n == 0 || server.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                } else {
                    let mut bytes = Vec::new();
                    let mut one = [0u8];
                    while bytes.len() < HEADER_LIMIT && !bytes.ends_with(b"\r\n\r\n") {
                        if !matches!(server.read(&mut one).await, Ok(1)) {
                            return;
                        }
                        bytes.push(one[0]);
                    }
                    if let Ok(mut got) = fixture.received.lock() {
                        *got = bytes;
                    }
                    let _=server.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nProxy-Authenticate: hidden\r\nConnection: close\r\n\r\nOK").await;
                    let _ = server.shutdown().await;
                }
            });
            Ok(Box::new(client))
        }
    }
    async fn setup() -> io::Result<(
        SocketAddr,
        String,
        Arc<Fixture>,
        watch::Sender<bool>,
        tokio::task::JoinHandle<io::Result<()>>,
    )> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let scope = Scope::new(vec![
            Destination::new("api.fixture.invalid", 8080)?,
            Destination::new("secure.fixture.invalid", 443)?,
        ])?;
        let binding = ProxyBinding {
            session: agentlink_domain::SessionId::new(),
            grant: agentlink_domain::RequestId::new(),
        };
        let rules = LocalProxyRules::for_grant(binding, &scope);
        let frontend = ProxyFrontend::prepare(listener, scope)?;
        let url = frontend.pac_url();
        let fixture = Arc::new(Fixture::default());
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(frontend.serve(
            binding,
            rules,
            Arc::new(FakeConnector(fixture.clone())),
            rx,
        ));
        Ok((addr, url, fixture, stop, task))
    }
    async fn exchange(addr: SocketAddr, request: &str) -> io::Result<String> {
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(request.as_bytes()).await?;
        let mut bytes = Vec::new();
        timeout(Duration::from_secs(3), stream.read_to_end(&mut bytes))
            .await
            .map_err(io::Error::other)??;
        String::from_utf8(bytes).map_err(io::Error::other)
    }
    async fn assert_old_pac_is_unavailable(addr: SocketAddr, url: &str) -> io::Result<()> {
        // Once the owner joins, a parallel fixture is free to rebind this
        // ephemeral port. A TCP handshake alone is not evidence of a live
        // grant. Probe only the exact random capability path of the old
        // loopback listener; an accidentally reused port cannot serve it.
        assert!(addr.ip().is_loopback());
        let path = url
            .strip_prefix(&format!("http://{addr}"))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut bytes = Vec::new();
        let _ = timeout(Duration::from_millis(400), async {
            let mut stream = TcpStream::connect(addr).await?;
            stream
                .write_all(
                    format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await?;
            // Keep any partial response even if a reused listener stalls.
            let _ = stream.take(32 * 1024).read_to_end(&mut bytes).await?;
            Ok::<(), io::Error>(())
        })
        .await;
        assert!(
            !String::from_utf8_lossy(&bytes)
                .to_ascii_lowercase()
                .contains("application/x-ns-proxy-autoconfig"),
            "old owner still serves its PAC"
        );
        Ok(())
    }
    async fn header(stream: &mut TcpStream) -> io::Result<String> {
        let mut h = Vec::new();
        let mut byte = [0u8; 1];
        timeout(Duration::from_secs(3), async {
            while h.len() < HEADER_LIMIT && !h.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).await?;
                h.push(byte[0]);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(io::Error::other)??;
        String::from_utf8(h).map_err(io::Error::other)
    }
    #[tokio::test]
    async fn forwards_one_approved_http_message_without_proxy_headers(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (addr, _url, fixture, stop, task) = setup().await?;
        let reply=exchange(addr,"GET http://api.fixture.invalid:8080/fixture HTTP/1.1\r\nHost: api.fixture.invalid:8080\r\nProxy-Authorization: secret\r\nProxy-Connection: keep-alive\r\nConnection: x-private, keep-alive\r\nX-Private: omit\r\n\r\n").await?;
        assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
        assert!(reply.ends_with("OK"));
        assert!(!reply.to_lowercase().contains("proxy-authenticate"));
        let got = String::from_utf8(
            fixture
                .received
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?
                .clone(),
        )?;
        assert!(
            got.to_lowercase().starts_with(&HEADER.to_lowercase()),
            "{got}"
        );
        assert!(!got.to_lowercase().contains("proxy-authorization"));
        assert!(!got.to_lowercase().contains("x-private"));
        assert_eq!(
            fixture
                .opens
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?
                .len(),
            1
        );
        stop.send_replace(true);
        task.await??;
        Ok(())
    }
    #[tokio::test]
    async fn denied_destinations_and_malformed_http_never_open_streams(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (addr, _url, fixture, stop, task) = setup().await?;
        for (request,code) in [
            ("GET http://api.fixture.invalid:8081/ HTTP/1.1\r\nHost: api.fixture.invalid:8081\r\n\r\n","403"),
            ("GET http://other.fixture.invalid:8080/ HTTP/1.1\r\nHost: other.fixture.invalid:8080\r\n\r\n","403"),
            ("GET http://api.fixture.invalid:8080/ HTTP/1.1\r\nHost: other.fixture.invalid:8080\r\n\r\n","400"),
            ("GET / HTTP/1.1\r\nHost: api.fixture.invalid:8080\r\n\r\n","400"),
            ("CONNECT secure.fixture.invalid:444 HTTP/1.1\r\nHost: secure.fixture.invalid:444\r\n\r\n","403"),
            ("CONNECT secure.fixture.invalid:443 HTTP/1.1\r\nHost: secure.fixture.invalid:443\r\nContent-Length: 1\r\n\r\na","400"),
            ("GET http://api.fixture.invalid:8080/ HTTP/1.1\r\nHost: api.fixture.invalid:8080\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n","400"),
        ] {
            let reply=exchange(addr,request).await?;
            assert!(reply.starts_with(&format!("HTTP/1.1 {code}")),"{request}: {reply}");
        }
        assert!(fixture
            .opens
            .lock()
            .map_err(|_| io::Error::other("fixture lock"))?
            .is_empty());
        stop.send_replace(true);
        task.await??;
        Ok(())
    }
    #[tokio::test]
    async fn connect_bytes_are_opaque_and_owner_stop_closes_live_socket(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (addr, url, fixture, stop, task) = setup().await?;
        let mut client = TcpStream::connect(addr).await?;
        client.write_all(b"CONNECT secure.fixture.invalid:443 HTTP/1.1\r\nHost: secure.fixture.invalid:443\r\n\r\n").await?;
        let reply = header(&mut client).await?;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        let data = b"\x16\x03\x01opaque fixture";
        client.write_all(data).await?;
        let mut echoed = vec![0; data.len()];
        timeout(Duration::from_secs(2), client.read_exact(&mut echoed)).await??;
        assert_eq!(echoed, data);
        stop.send_replace(true);
        task.await??;
        let mut byte = [0];
        let ended = timeout(Duration::from_secs(2), client.read(&mut byte)).await?;
        assert!(ended.is_err() || ended? == 0);
        assert_eq!(
            fixture
                .opens
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?
                .as_slice(),
            [Destination::new("secure.fixture.invalid", 443)?]
        );
        assert_old_pac_is_unavailable(addr, &url).await?;
        Ok(())
    }
    #[tokio::test]
    async fn pac_bootstrap_is_only_the_random_local_path_and_stops_with_owner(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (addr, url, fixture, stop, task) = setup().await?;
        let path = url
            .strip_prefix(&format!("http://{addr}"))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        let pac = exchange(
            addr,
            &format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        )
        .await?;
        assert!(pac.starts_with("HTTP/1.1 200"));
        assert!(pac.contains("application/x-ns-proxy-autoconfig"));
        assert!(pac.contains("no-store"));
        assert!(pac.contains(&format!("PROXY 127.0.0.1:{}", addr.port())));
        assert!(pac.contains("[\"api.fixture.invalid\",8080]"));
        assert!(!pac.contains("DIRECT;"));
        assert!(exchange(
            addr,
            "GET /agentlink-other.pac HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
        )
        .await?
        .starts_with("HTTP/1.1 400"));
        assert!(fixture
            .opens
            .lock()
            .map_err(|_| io::Error::other("fixture lock"))?
            .is_empty());
        drop(stop);
        task.await??;
        assert_old_pac_is_unavailable(addr, &url).await?;
        Ok(())
    }
    #[test]
    fn exact_authorities_only() -> io::Result<()> {
        assert_eq!(
            parse_authority("[::1]:8443", None)?,
            Destination::new("::1", 8443)?
        );
        assert_eq!(
            parse_authority("EXAMPLE.invalid.", Some(80))?,
            Destination::new("example.invalid", 80)?
        );
        for bad in [
            "0.0.0.0:80",
            "169.254.169.254:80",
            "*.example.invalid:443",
            "other:443@safe:443",
            "example.invalid:65536",
            "example.invalid:",
            "example.invalid:+443",
            "127.1:80",
            "example.invalid:443:80",
            "[::1]x:80",
        ] {
            assert!(parse_authority(bad, None).is_err(), "{bad}");
        }
        Ok(())
    }
}

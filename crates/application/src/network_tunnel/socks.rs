//! Local-only SOCKS5 frontend. Negotiates one authenticated TCP CONNECT; never dials
//! the supplied address itself. Success is a separate response after target approval/dial.
use super::scope::Destination;
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

// Existing local SOCKS credential contract; not a package/product identifier.
const USER: &[u8] = b"devbridge";
const DEADLINE: Duration = Duration::from_secs(8);

/// Owned by one local listener. Never serialize, log, send to the peer, or include in MCP listings.
pub struct LocalAuth {
    password: String,
    digest: [u8; 32],
}

impl LocalAuth {
    pub fn generate() -> io::Result<Self> {
        let mut random = [0u8; 24];
        OsRng
            .try_fill_bytes(&mut random)
            .map_err(|_| io::Error::other("local proxy credential unavailable"))?;
        let password = hex::encode(random);
        let digest = Sha256::digest(password.as_bytes()).into();
        Ok(Self { password, digest })
    }
    pub fn username(&self) -> &str {
        "devbridge"
    }
    /// Reveal only on explicit local user action over an approved local UI.
    pub fn password(&self) -> &str {
        &self.password
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Succeeded = 0,
    GeneralFailure = 1,
    NotAllowed = 2,
    NetworkUnreachable = 3,
    HostUnreachable = 4,
    ConnectionRefused = 5,
    TimedOut = 6,
    CommandNotSupported = 7,
    AddressTypeNotSupported = 8,
}

impl Reply {
    pub fn from_io(e: &io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::PermissionDenied => Self::NotAllowed,
            io::ErrorKind::NetworkUnreachable => Self::NetworkUnreachable,
            io::ErrorKind::HostUnreachable | io::ErrorKind::NotFound => Self::HostUnreachable,
            io::ErrorKind::ConnectionRefused => Self::ConnectionRefused,
            io::ErrorKind::TimedOut => Self::TimedOut,
            _ => Self::GeneralFailure,
        }
    }
}

pub async fn reply(stream: &mut TcpStream, code: Reply) -> io::Result<()> {
    // Do not disclose the remote device's local addresses to a client.
    timeout(
        DEADLINE,
        stream.write_all(&[5, code as u8, 0, 1, 0, 0, 0, 0, 0, 0]),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "SOCKS response timed out"))?
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid SOCKS request")
}
fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "local proxy access denied")
}

pub async fn accept(stream: &mut TcpStream, auth: &LocalAuth) -> io::Result<Destination> {
    if !stream.local_addr()?.ip().is_loopback() || !stream.peer_addr()?.ip().is_loopback() {
        return Err(denied());
    }
    timeout(DEADLINE, handshake(stream, Some(auth)))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "SOCKS handshake timed out"))?
}

/// Explicit browser profile mode only. Chrome cannot negotiate RFC 1929;
/// this mode is never a fallback from an authenticated proxy. A fixed local
/// listener plus the owner's exact service grant remains the access boundary.
pub(super) async fn accept_browser(stream: &mut TcpStream) -> io::Result<Destination> {
    if !stream.local_addr()?.ip().is_loopback() || !stream.peer_addr()?.ip().is_loopback() {
        return Err(denied());
    }
    timeout(DEADLINE, handshake(stream, None))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "SOCKS handshake timed out"))?
}

async fn handshake(s: &mut TcpStream, auth: Option<&LocalAuth>) -> io::Result<Destination> {
    let mut hello = [0; 2];
    s.read_exact(&mut hello).await?;
    if hello[0] != 5 {
        return Err(invalid());
    }
    let mut methods = [0u8; 255];
    let methods = &mut methods[..usize::from(hello[1])];
    s.read_exact(methods).await?;
    let method = if auth.is_some() { 2 } else { 0 };
    if !methods.contains(&method) {
        s.write_all(&[5, 0xff]).await?;
        return Err(denied());
    }
    s.write_all(&[5, method]).await?;
    let mut buf = [0u8; 255];
    if let Some(auth) = auth {
        let mut hdr = [0u8; 2];
        s.read_exact(&mut hdr).await?;
        if hdr[0] != 1 || hdr[1] == 0 {
            s.write_all(&[1, 1]).await?;
            return Err(denied());
        }
        let name = &mut buf[..usize::from(hdr[1])];
        s.read_exact(name).await?;
        let user_ok = name == USER;
        let n = usize::from(s.read_u8().await?);
        let pw = &mut buf[..n];
        s.read_exact(pw).await?;
        let pw_ok = Sha256::digest(&*pw).as_slice() == auth.digest;
        pw.fill(0);
        if !pw_ok || !user_ok {
            s.write_all(&[1, 1]).await?;
            return Err(denied());
        }
        s.write_all(&[1, 0]).await?;
    }
    let mut header = [0u8; 4];
    s.read_exact(&mut header).await?;
    if header[0] != 5 || header[2] != 0 {
        reply(s, Reply::GeneralFailure).await?;
        return Err(invalid());
    }
    if header[1] != 1 {
        reply(s, Reply::CommandNotSupported).await?;
        return Err(invalid());
    }
    let host = match header[3] {
        1 => {
            let mut addr = [0; 4];
            s.read_exact(&mut addr).await?;
            Ipv4Addr::from(addr).to_string()
        }
        4 => {
            let mut addr = [0; 16];
            s.read_exact(&mut addr).await?;
            Ipv6Addr::from(addr).to_string()
        }
        3 => {
            let n = usize::from(s.read_u8().await?);
            let data = &mut buf[..n];
            s.read_exact(data).await?;
            match std::str::from_utf8(data) {
                Ok(h) if !h.is_empty() && h.is_ascii() => h.to_owned(),
                _ => {
                    reply(s, Reply::AddressTypeNotSupported).await?;
                    return Err(invalid());
                }
            }
        }
        _ => {
            reply(s, Reply::AddressTypeNotSupported).await?;
            return Err(invalid());
        }
    };
    let port = s.read_u16().await?;
    match Destination::new(host, port) {
        Ok(d) => Ok(d),
        Err(e) => {
            reply(s, Reply::NotAllowed).await?;
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network_tunnel::scope::Scope;
    use std::sync::Arc;
    use tokio::{net::TcpListener, task::JoinHandle};

    async fn fixture(
        auth: Arc<LocalAuth>,
    ) -> io::Result<(TcpStream, JoinHandle<io::Result<Destination>>)> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            accept(&mut stream, &auth).await
        });
        Ok((TcpStream::connect(addr).await?, server))
    }

    async fn login(s: &mut TcpStream, user: &str, pass: &str) -> io::Result<u8> {
        s.write_all(&[5, 2, 0, 2]).await?;
        let mut resp = [0; 2];
        s.read_exact(&mut resp).await?;
        assert_eq!(resp, [5, 2]);
        let mut request = vec![1, user.len() as u8];
        request.extend_from_slice(user.as_bytes());
        request.push(pass.len() as u8);
        request.extend_from_slice(pass.as_bytes());
        s.write_all(&request).await?;
        s.read_exact(&mut resp).await?;
        assert_eq!(resp[0], 1);
        Ok(resp[1])
    }

    #[tokio::test]
    async fn real_client_no_auth_bad_auth_and_rotation() -> Result<(), Box<dyn std::error::Error>> {
        let a = Arc::new(LocalAuth::generate()?);
        let b = LocalAuth::generate()?;
        assert_ne!(a.password(), b.password());
        let (mut client, server) = fixture(a.clone()).await?;
        client.write_all(&[5, 1, 0]).await?;
        let mut r = [0; 2];
        client.read_exact(&mut r).await?;
        assert_eq!(r, [5, 255]);
        assert_eq!(
            server.await?.err().map(|e| e.kind()),
            Some(io::ErrorKind::PermissionDenied)
        );
        let (mut client, server) = fixture(a).await?;
        assert_eq!(login(&mut client, b.username(), b.password()).await?, 1);
        assert_eq!(
            server.await?.err().map(|e| e.kind()),
            Some(io::ErrorKind::PermissionDenied)
        );
        Ok(())
    }

    #[tokio::test]
    async fn connect_accepts_three_address_formats_not_commands_or_bad_frames(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let a = Arc::new(LocalAuth::generate()?);
        for (atyp, mut addr, expected) in [
            (1, vec![127, 0, 0, 1], "127.0.0.1"),
            (3, b"\x0Bmap.example".to_vec(), "map.example"),
            (4, Ipv6Addr::LOCALHOST.octets().to_vec(), "::1"),
        ] {
            let (mut client, server) = fixture(a.clone()).await?;
            assert_eq!(login(&mut client, a.username(), a.password()).await?, 0);
            let mut cmd = vec![5, 1, 0, atyp];
            cmd.append(&mut addr);
            cmd.extend_from_slice(&443u16.to_be_bytes());
            client.write_all(&cmd).await?;
            assert_eq!(server.await??, Destination::new(expected, 443)?);
        }
        for (cmd, rep) in [
            (vec![5, 2, 0, 1], 7),
            (vec![5, 3, 0, 1], 7),
            (vec![5, 1, 0, 2], 8),
            (vec![5, 1, 0, 3, 1, 0xff], 8),
            (vec![5, 1, 1, 1], 1),
        ] {
            let (mut client, server) = fixture(a.clone()).await?;
            assert_eq!(login(&mut client, a.username(), a.password()).await?, 0);
            client.write_all(&cmd).await?;
            let mut response = [0; 10];
            client.read_exact(&mut response).await?;
            assert_eq!(response, [5, rep, 0, 1, 0, 0, 0, 0, 0, 0]);
            assert!(server.await?.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn actual_loopback_socks_client_receives_data_only_for_approved_service(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await?;
        let dest = upstream.local_addr()?;
        let scope = Scope::new(vec![Destination::new("127.0.0.1", dest.port())?])?
            .pin()
            .await?;
        let target = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await?;
            let mut buf = [0; 4];
            socket.read_exact(&mut buf).await?;
            assert_eq!(&buf, b"PING");
            socket.write_all(b"PONG").await
        });
        let proxy = TcpListener::bind(("127.0.0.1", 0)).await?;
        let listen = proxy.local_addr()?;
        let auth = Arc::new(LocalAuth::generate()?);
        let a = auth.clone();
        let handle = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut s, _) = proxy.accept().await?;
                let requested = accept(&mut s, &a).await?;
                let addrs = match scope.resolve_allowed(&requested).await {
                    Err(e) => {
                        reply(&mut s, Reply::from_io(&e)).await?;
                        continue;
                    }
                    Ok(addrs) => addrs,
                };
                // Test fixture itself is the owner-selected service; no second DNS lookup.
                let mut upstream = TcpStream::connect(&addrs[..]).await?;
                reply(&mut s, Reply::Succeeded).await?;
                tokio::io::copy_bidirectional(&mut s, &mut upstream).await?;
            }
            Ok::<(), io::Error>(())
        });
        for (ip, rep) in [(Ipv4Addr::new(127, 0, 0, 2), 2), (Ipv4Addr::LOCALHOST, 0)] {
            let mut c = TcpStream::connect(listen).await?;
            assert_eq!(login(&mut c, auth.username(), auth.password()).await?, 0);
            let mut cmd = vec![5, 1, 0, 1];
            cmd.extend_from_slice(&ip.octets());
            cmd.extend_from_slice(&dest.port().to_be_bytes());
            // Pipelined application data must survive parsing, not be consumed as greeting bytes.
            cmd.extend_from_slice(b"PING");
            c.write_all(&cmd).await?;
            c.shutdown().await?;
            let mut r = [0; 10];
            c.read_exact(&mut r).await?;
            assert_eq!(r[1], rep);
            if rep == 0 {
                let mut pong = [0; 4];
                c.read_exact(&mut pong).await?;
                assert_eq!(&pong, b"PONG");
            }
        }
        handle.await??;
        target.await??;
        Ok(())
    }
}

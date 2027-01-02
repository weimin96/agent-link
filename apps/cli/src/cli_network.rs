//! Owner-facing scoped service access. No listener address, wildcard targets,
//! external listeners or automatic reconnect. Browser mode is explicit and local.
use super::{default_socket_path, print_json_ok, send_daemon_request, DaemonRequest};
use agentlink_application::network_tunnel::{NetworkMode, NetworkRequest, NetworkRule};
use agentlink_domain::{DomainError, RequestId, SessionId};
use agentlink_session_core::network::NetworkOperation;
use clap::Subcommand;
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};

#[derive(Debug, Subcommand)]
pub(super) enum NetworkAction {
    /// Chromium-compatible local SOCKS5, only for the exact services the target owner approves. Any local process can reach these services.
    BrowserSocks5 {
        #[arg(long = "target", required = true)]
        targets: Vec<String>,
        #[arg(long, default_value_t = 0)]
        local_port: u16,
        /// Acknowledge that all local processes may use the exact approved services.
        #[arg(long)]
        allow_local_clients: bool,
    },
    /// List this session's rules and measured traffic; never returns passwords.
    List,
    /// Stop just this rule and its active connections.
    Stop { id: String },
    /// Request access to exactly one service. The target owner reviews it.
    Tcp {
        target: String,
        #[arg(long, default_value_t = 0)]
        local_port: u16,
    },
    /// Request explicit services or private IPv4 CIDR:port rules (/24 or narrower).
    Socks5 {
        #[arg(long = "target", required = true)]
        targets: Vec<String>,
        #[arg(long, default_value_t = 0)]
        local_port: u16,
        #[arg(long)]
        show_credentials: bool,
    },
}
fn scoped_target(text: &str, mode: NetworkMode) -> Result<NetworkRule, DomainError> {
    let invalid = || {
        DomainError::invalid_argument(
            "服务须为主机:端口；认证 SOCKS5 支持私有 IPv4 网段:端口（/24 或更小）",
        )
    };
    let (host, port) = if let Some(ip) = text.strip_prefix('[') {
        let (host, p) = ip.split_once("]:").ok_or_else(invalid)?;
        host.parse::<std::net::Ipv6Addr>().map_err(|_| invalid())?;
        (host, p)
    } else {
        let (host, p) = text.rsplit_once(':').ok_or_else(invalid)?;
        if host.contains(':') {
            return Err(invalid());
        }
        (host, p)
    };
    if !port.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid());
    }
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|n| *n != 0)
        .ok_or_else(invalid)?;
    let host = if mode == NetworkMode::Socks5 {
        agentlink_protocol::canonical_network_scope_host(host)
    } else {
        agentlink_protocol::canonical_network_host(host)
    }
    .map_err(|_| invalid())?;
    Ok(NetworkRule { host, port })
}
pub(super) async fn run(
    session: String,
    socket: Option<PathBuf>,
    action: NetworkAction,
    json_output: bool,
    request_id: RequestId,
) -> Result<(), DomainError> {
    let session_id = SessionId::parse(&session)?;
    let mut disclose = false;
    let operation = match action {
        NetworkAction::List => NetworkOperation::List,
        NetworkAction::Stop { id } => NetworkOperation::Stop {
            id: RequestId::parse(&id)?,
        },
        action => {
            if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                return Err(DomainError::invalid_argument(
                    "请在本机交互终端发起，或使用桌面网络面板",
                ));
            }
            let (mode, targets, local_port) = match action {
                NetworkAction::BrowserSocks5 {
                    targets,
                    local_port,
                    allow_local_clients,
                } => {
                    if !allow_local_clients {
                        return Err(DomainError::invalid_argument("浏览器代理不要求本机密码。确认所有本机进程均可访问已批准的服务后，明确使用 --allow-local-clients"));
                    }
                    eprintln!("浏览器代理（本机）：任何本机进程都可访问核准的服务。请使用独立浏览器配置，不要更改系统代理。");
                    (NetworkMode::BrowserSocks5, targets, local_port)
                }
                NetworkAction::Tcp { target, local_port } => {
                    (NetworkMode::Tcp, vec![target], local_port)
                }
                NetworkAction::Socks5 {
                    targets,
                    local_port,
                    show_credentials,
                } => {
                    if !show_credentials || json_output {
                        return Err(DomainError::invalid_argument("SOCKS5 凭据只在本机交互终端显示一次，请使用 --show-credentials，不使用 --json"));
                    }
                    disclose = true;
                    (NetworkMode::Socks5, targets, local_port)
                }
                _ => unreachable!(),
            };
            if targets.is_empty() || targets.len() > 8 {
                return Err(DomainError::invalid_argument(
                    "一次仅可指定 1 至 8 个精确服务",
                ));
            }
            let targets = targets
                .iter()
                .map(|v| scoped_target(v, mode))
                .collect::<Result<Vec<_>, _>>()?;
            NetworkOperation::Start {
                request: NetworkRequest {
                    mode,
                    targets,
                    local_port,
                },
                show_credentials: disclose,
            }
        }
    };
    let mut value = send_daemon_request(
        &socket.unwrap_or_else(default_socket_path),
        &DaemonRequest::Network {
            session_id,
            operation,
        },
    )
    .await?;
    let password = value
        .as_object_mut()
        .and_then(|ob| ob.remove("socks_password"));
    if json_output {
        print_json_ok(request_id, value)
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
        if disclose {
            if let Some(s) = password.and_then(|v| v.as_str().map(str::to_owned)) {
                println!("本次代理密码（仅显示一次）：{}", s.escape_default());
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_target_only() -> Result<(), DomainError> {
        assert_eq!(scoped_target("[::1]:8443", NetworkMode::Tcp)?.port, 8443);
        assert_eq!(
            scoped_target("fixture.invalid:443", NetworkMode::Tcp)?.host,
            "fixture.invalid"
        );
        assert_eq!(
            scoped_target("192.168.1.0/24:443", NetworkMode::Socks5)?.host,
            "192.168.1.0/24"
        );
        assert!(scoped_target("192.168.1.0/24:443", NetworkMode::BrowserSocks5).is_err());
        assert!(scoped_target("192.168.0.0/16:443", NetworkMode::Socks5).is_err());
        for bad in [
            "*:80",
            "192.168.0.0/16:443",
            "user@host:22",
            "x:0",
            "x:65536",
            "x:1-9",
            "foo\n:80",
            "::1:80",
        ] {
            assert!(scoped_target(bad, NetworkMode::Tcp).is_err(), "{bad:?}");
        }
        Ok(())
    }
}

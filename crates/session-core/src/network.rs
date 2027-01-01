//! Locally authenticated, session-bound network management. Credentials are
//! returned only by the one-time interactive start response, never a snapshot.
use agentlink_application::{
    network_tunnel::{NetworkMode, NetworkRequest, NetworkStatus},
    ControllerSession,
};
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum NetworkOperation {
    Start {
        request: NetworkRequest,
        #[serde(default)]
        show_credentials: bool,
    },
    List,
    Stop {
        id: RequestId,
    },
}

// Deliberate field allowlist at the IPC boundary: status goes to MCP, stdout,
// or the desktop. New secret-bearing fields are private unless explicitly reviewed.
fn public_status(status: &NetworkStatus) -> Value {
    json!({"id":status.id,"mode":status.mode,"targets":status.targets,"local_port":status.local_port,
        "path":status.path,"active_connections":status.active_connections,"bytes_sent":status.bytes_sent,
        "bytes_received":status.bytes_received,"state":status.state,"stop_reason":status.stop_reason})
}
pub async fn dispatch(
    session: &ControllerSession,
    operation: NetworkOperation,
) -> Result<Value, DomainError> {
    if !session.network_requests_available() {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "当前连接无法申请网络转发",
        ));
    }
    match operation {
        NetworkOperation::Start {
            request,
            show_credentials,
        } => start(session, request, show_credentials)
            .await
            .map(|(_, value)| value),
        NetworkOperation::List => Ok(Value::Array(
            session
                .network_list()
                .await
                .iter()
                .map(public_status)
                .collect(),
        )),
        NetworkOperation::Stop { id } => {
            let reason = session.network_stop(id).await?;
            Ok(json!({"stopped":true,"id":id,"stop_reason":reason}))
        }
    }
}

/// Return the non-secret grant ID separately so the delivery boundary can close
/// exactly this listener if its one-time start response cannot be written.
pub(crate) async fn start(
    session: &ControllerSession,
    request: NetworkRequest,
    show_credentials: bool,
) -> Result<(RequestId, Value), DomainError> {
    let status = session.network_start(request).await?;
    let mut value = public_status(&status);
    if show_credentials && status.mode == NetworkMode::Socks5 {
        if let Some(password) = status.socks_password.as_ref() {
            value["socks_username"] = json!(&status.socks_username);
            value["socks_password"] = json!(password.expose());
        }
    }
    Ok((status.id, value))
}

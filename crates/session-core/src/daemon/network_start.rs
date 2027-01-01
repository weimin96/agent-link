//! An interactive start is bound to its authenticated same-user IPC caller.
//! All other network operations retain the ordinary short dispatch path.
use super::*;

pub(super) async fn serve(
    reader: &mut IpcReader,
    writer: &mut IpcWriter,
    session: &ControllerSession,
    request: devbridge_application::network_tunnel::NetworkRequest,
    show_credentials: bool,
) -> Result<(), DomainError> {
    let started = tokio::select! {
        biased;
        // A start has no client follow-up frames. EOF, an extra frame or a
        // timeout abandons this caller, not a different session or grant.
        _ = read_frame(reader, RESPONSE_TIMEOUT) => return Ok(()),
        result = crate::network::start(session, request, show_credentials) => result,
    };
    let (grant, data) = match started {
        Ok(started) => started,
        Err(error) => return write_msg(writer, &err_msg(error)).await,
    };
    let delivered = write_msg(writer, &DaemonMessage::Ok { data }).await;
    if delivered.is_err() {
        let _ = session.network_stop(grant).await;
    }
    delivered
}

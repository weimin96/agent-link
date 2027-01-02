//! A distinct Noise channel for forwarding. Never reuse the ordered control
//! cipher or assume that the relay, socket, or file-lane identity alone grants
//! permission to carry arbitrary TCP bytes.
use super::*;
use crate::direct_file_lane::{DirectStream, FrameIo};
use agentlink_identity::{DeviceIdentity, NoiseChannel, NoiseInitiator, NoiseResponder};
use agentlink_transport::network_lane::{NetworkLane, NetworkLaneReader, NetworkLaneWriter};
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::Mutex;

struct RelayIo {
    read: Mutex<NetworkLaneReader>,
    write: Mutex<Option<NetworkLaneWriter>>,
}
#[async_trait]
impl FrameIo for RelayIo {
    async fn send_frame(&self, data: &[u8]) -> Result<(), DomainError> {
        self.write
            .lock()
            .await
            .as_mut()
            .ok_or_else(disconnected)?
            .send(data)
            .await
    }
    async fn recv_frame(&self) -> Result<Vec<u8>, DomainError> {
        self.read.lock().await.recv().await
    }
    async fn close(&self) {
        self.write.lock().await.take();
    }
}
pub(super) fn relay_io(lane: NetworkLane) -> Arc<dyn FrameIo> {
    let (write, read) = lane.split();
    Arc::new(RelayIo {
        read: Mutex::new(read),
        write: Mutex::new(Some(write)),
    })
}
pub(super) fn direct_io(stream: DirectStream) -> Arc<dyn FrameIo> {
    stream.io
}

pub(super) fn binding(
    session: SessionId,
    route: RouteId,
    grant: RequestId,
    request: &agentlink_protocol::NetworkOpenBody,
) -> Result<Vec<u8>, DomainError> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(request).map_err(|_| invalid("invalid network binding"))?);
    Ok(format!(
        "agentlink-network-v1:{session}:{route}:{grant}:{}",
        hex::encode(digest.finalize())
    )
    .into_bytes())
}
// V1 peer handshake literal retained for compatibility.
const HELLO: &[u8] = b"agentlink-network-v1";
pub(super) async fn authenticate(
    io: &dyn FrameIo,
    identity: &DeviceIdentity,
    peer: [u8; 32],
    binding: &[u8],
    controller: bool,
) -> Result<NoiseChannel, DomainError> {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        if controller {
            let mut initiator = NoiseInitiator::new(identity)?;
            io.send_frame(&initiator.write_msg1(HELLO)?).await?;
            if initiator.read_msg2(&io.recv_frame().await?)? != binding {
                return Err(unauthorized());
            }
            let (msg, noise) = initiator.write_msg3_and_finish(binding)?;
            if noise.remote_public_key() != peer {
                return Err(unauthorized());
            }
            io.send_frame(&msg).await?;
            if noise.decrypt(&io.recv_frame().await?)? != binding {
                return Err(unauthorized());
            }
            Ok(noise)
        } else {
            let mut responder = NoiseResponder::new(identity)?;
            if responder.read_msg1(&io.recv_frame().await?)? != HELLO {
                return Err(unauthorized());
            }
            io.send_frame(&responder.write_msg2(binding)?).await?;
            let (proof, noise) = responder.read_msg3_and_finish(&io.recv_frame().await?)?;
            if proof != binding || noise.remote_public_key() != peer {
                return Err(unauthorized());
            }
            io.send_frame(&noise.encrypt(binding)?).await?;
            Ok(noise)
        }
    })
    .await
    .map_err(|_| disconnected())?
}

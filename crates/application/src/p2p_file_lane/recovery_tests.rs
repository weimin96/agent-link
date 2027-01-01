use super::*;
use crate::direct_file_lane::{authenticate_controller, authenticate_target, binding};
use devbridge_domain::{RouteId, SessionId};
use devbridge_identity::DeviceIdentity;
use devbridge_transport::{direct_frames::FrameIo, rtc::loopback_switch};
use std::sync::Arc;

fn stream(io: Arc<dyn FrameIo>) -> DirectStream {
    DirectStream {
        io,
        kind: DirectFileKind::P2p,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_authorized_lane_recovers_but_new_lane_requires_current_binding(
) -> Result<(), Box<dyn std::error::Error>> {
    let controller = DeviceIdentity::generate()?;
    let target = DeviceIdentity::generate()?;
    let (session, route) = (SessionId::new(), RouteId::new());
    let original = binding(session, route, RequestId::new());
    let (a, b, link) = loopback_switch::pair().await?;
    let (a, b) = timeout(CONNECT_TIMEOUT, async {
        tokio::try_join!(
            authenticate_controller(stream(a), &controller, target.public_key, &original),
            authenticate_target(
                stream(b),
                target.clone(),
                controller.public_key,
                original.clone()
            )
        )
    })
    .await??;
    link.disconnect().await?;
    let parked = a.io.send_frame(b"after short outage");
    tokio::pin!(parked);
    tokio::select! {
        biased;
        _ = &mut parked => return Err("write did not park on disconnected path".into()),
        () = std::future::ready(()) => {}
    }
    link.resume();
    let (_, msg) = timeout(CONNECT_TIMEOUT, async {
        tokio::try_join!(parked, b.io.recv_frame())
    })
    .await??;
    assert_eq!(msg, b"after short outage");
    link.disconnect().await?;
    // This is the original owner teardown hook, not a fabricated ICE transition.
    a.io.close().await;
    link.resume();
    assert!(a
        .io
        .send_frame(b"cannot resurrect after local close")
        .await
        .is_err());
    b.io.close().await;
    drop(link);

    // A fresh RTC channel does not convey authorization from its predecessor.
    let (a, b, _link) = loopback_switch::pair().await?;
    let new_binding = binding(SessionId::new(), route, RequestId::new());
    let a2 = a.clone();
    let rejected = timeout(CONNECT_TIMEOUT, async {
        tokio::try_join!(
            authenticate_controller(stream(a), &controller, target.public_key, &original),
            authenticate_target(
                stream(b.clone()),
                target.clone(),
                controller.public_key,
                new_binding
            )
        )
    })
    .await?;
    assert!(
        matches!(rejected, Err(err) if err.code() == devbridge_domain::ErrorCode::Unauthenticated)
    );
    a2.close().await;
    b.close().await;
    Ok(())
}

use super::*;
use futures_util::poll;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn short_real_udp_cut_parks_new_frame_and_recovers_same_channel(
) -> Result<(), Box<dyn std::error::Error>> {
    let (a, b, switch) = loopback_switch::pair().await?;
    a.send_frame(b"before").await?;
    assert_eq!(timeout(CONNECT_TIMEOUT, b.recv_frame()).await??, b"before");

    switch.disconnect().await?;
    let send = a.send_frame(b"same-channel");
    tokio::pin!(send);
    // Must not report a direct write (which would publish its relay reference)
    // while the connectivity checker already knows the datagrams cannot arrive.
    assert!(poll!(&mut send).is_pending());
    switch.resume();
    let (_, received) = timeout(CONNECT_TIMEOUT, async {
        tokio::try_join!(send, b.recv_frame())
    })
    .await??;
    assert_eq!(received, b"same-channel");

    switch.disconnect().await?;
    let (send, recv) = timeout(CONNECT_TIMEOUT, async {
        tokio::join!(a.send_frame(b"must-not-queue"), a.recv_frame())
    })
    .await?;
    assert!(send.is_err());
    assert!(recv.is_err());
    switch.resume();
    assert!(a.send_frame(b"late callback cannot reopen").await.is_err());
    a.close().await;
    b.close().await;
    Ok(())
}

#![cfg(feature = "rtc-local-fixtures")]
use devbridge_transport::{
    relay_client::TurnConfig,
    rtc::{Candidates, RtcPeer},
    DirectFileKind,
};
use std::time::Duration;
#[tokio::test]
#[ignore = "requires an operator-authorized TURN endpoint and ephemeral credentials file"]
async fn authenticated_turn_selected_pair_and_synthetic_data(
) -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::var("DEVBRIDGE_TEST_TURN_CREDENTIAL_FILE")?;
    let bytes = std::fs::read(path)?;
    let credentials: TurnConfig = serde_json::from_slice(&bytes)?;
    credentials.validate()?;
    let stun = format!("stun:{}", credentials.endpoint());
    let (a, b) = tokio::try_join!(
        RtcPeer::create_with_turn(None, Candidates::TurnRelayFixture, Some(&credentials)),
        RtcPeer::create_with_turn(Some(&stun), Candidates::PublicTurn, Some(&credentials))
    )?;
    let offer = a.offer().await?;
    assert!(
        offer
            .lines()
            .any(|l| l.starts_with("a=candidate:")
                && l.split_ascii_whitespace().nth(7) == Some("relay")),
        "TURN allocation returned no relayed candidate"
    );
    println!("TURN allocation candidate verified");
    let answer = b.answer(&offer).await?;
    println!("Remote mixed ICE answer verified");
    a.accept_answer(&answer).await?;
    let ((left, left_kind), (right, right_kind)) =
        tokio::try_join!(a.into_frames_with_kind(), b.into_frames_with_kind())?;
    assert_eq!(left_kind, DirectFileKind::TurnRelay);
    assert_eq!(right_kind, DirectFileKind::TurnRelay);
    // Bounded deterministic, non-user data; verify each frame in both directions.
    for direction in 0..2 {
        let (sender, receiver) = if direction == 0 {
            (&left, &right)
        } else {
            (&right, &left)
        };
        for index in 0..16 {
            let payload = (0..32768)
                .map(|offset| ((offset * 31 + index * 17 + direction) % 251) as u8)
                .collect::<Vec<_>>();
            let (_, received) = tokio::time::timeout(Duration::from_secs(15), async {
                tokio::try_join!(sender.send_frame(&payload), receiver.recv_frame())
            })
            .await??;
            assert_eq!(received, payload);
        }
    }
    left.close().await;
    right.close().await;
    println!("PASS real authenticated TURN allocation, selected relay path and bidirectional synthetic data");
    Ok(())
}

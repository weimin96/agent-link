//! Target-authorized signaling, nonce/identity verification and path fallback.
//! The transport adapter supplies an untrusted ordered channel, never authority.
use crate::direct_file_lane::{invalid, DirectStream, Negotiation};
use agentlink_domain::{DomainError, RequestId};
use agentlink_protocol::{FileLaneReadyBody, MessageBody, P2pFileAnswerBody, P2pFileOfferBody};
pub(super) use agentlink_transport::rtc::CONNECT_TIMEOUT;
use agentlink_transport::rtc::{Candidates, RtcPeer};
#[cfg(test)]
use agentlink_transport::DirectFileKind;
use std::time::Duration;
#[cfg(test)]
use tokio::time::timeout;

async fn candidate_frames(peer: RtcPeer) -> Result<DirectStream, DomainError> {
    // Transport connectivity alone is not peer authentication: the caller
    // performs the existing Noise identity + session/route/nonce binding.
    let (io, kind) = peer.into_frames_with_kind().await?;
    Ok(DirectStream { io, kind })
}

impl Negotiation<'_> {
    pub async fn host_with_turn(
        &self,
        stun: Option<&str>,
        dual_stack: bool,
        seq: &mut u64,
        turn: Option<&agentlink_transport::relay_client::TurnConfig>,
    ) -> Result<Option<DirectStream>, DomainError> {
        self.host_scope_turn(
            stun,
            seq,
            if turn.is_some() {
                Candidates::PublicTurn
            } else if dual_stack {
                Candidates::Public
            } else {
                Candidates::PublicV4
            },
            turn,
        )
        .await
    }
    async fn host_scope_turn(
        &self,
        stun: Option<&str>,
        seq: &mut u64,
        scope: Candidates,
        turn: Option<&agentlink_transport::relay_client::TurnConfig>,
    ) -> Result<Option<DirectStream>, DomainError> {
        let proposed = self
            .budget
            .attempt(Duration::from_secs(6), async {
                let peer = RtcPeer::create_with_turn(stun, scope, turn).await?;
                let sdp = peer.offer().await?;
                Ok::<_, DomainError>((peer, sdp))
            })
            .await
            .and_then(Result::ok);
        let nonce = RequestId::new();
        let request_id = RequestId::new();
        *seq += 1;
        self.send(
            request_id,
            *seq,
            MessageBody::P2pFileOffer(P2pFileOfferBody {
                nonce,
                sdp: proposed.as_ref().map(|(_, sdp)| sdp.clone()),
            }),
        )
        .await?;
        let response = self.recv(Some(request_id)).await?;
        let MessageBody::P2pFileAnswer(answer) = response.body else {
            return Err(invalid());
        };
        let stream = if let (Some((peer, _)), Some(answer)) = (proposed, answer.sdp) {
            self.budget
                .attempt(CONNECT_TIMEOUT, async {
                    peer.accept_answer(&answer).await?;
                    let stream = candidate_frames(peer).await?;
                    crate::direct_file_lane::authenticate_target(
                        stream,
                        self.identity.clone(),
                        self.noise.remote_public_key(),
                        crate::direct_file_lane::binding(self.session, self.route, nonce),
                    )
                    .await
                })
                .await
                .and_then(Result::ok)
        } else {
            None
        };
        let ready = self.recv(None).await?;
        let MessageBody::FileLaneReady(peer) = ready.body else {
            return Err(invalid());
        };
        let stream = if peer.ready { stream } else { None };
        *seq += 1;
        self.send(
            ready.request_id,
            *seq,
            MessageBody::FileLaneReady(FileLaneReadyBody {
                ready: stream.is_some(),
            }),
        )
        .await?;
        Ok(stream)
    }
    pub async fn controller_with_turn(
        &self,
        stun: Option<String>,
        dual_stack: bool,
        next_seq: &mut u64,
        turn: Option<&agentlink_transport::relay_client::TurnConfig>,
    ) -> Result<Option<DirectStream>, DomainError> {
        self.controller_scope_turn(
            stun,
            next_seq,
            if turn.is_some() {
                Candidates::PublicTurn
            } else if dual_stack {
                Candidates::Public
            } else {
                Candidates::PublicV4
            },
            turn,
        )
        .await
    }
    async fn controller_scope_turn(
        &self,
        stun: Option<String>,
        next_seq: &mut u64,
        scope: Candidates,
        turn: Option<&agentlink_transport::relay_client::TurnConfig>,
    ) -> Result<Option<DirectStream>, DomainError> {
        let offer = self.recv(None).await?;
        let MessageBody::P2pFileOffer(offer_body) = offer.body else {
            return Err(invalid());
        };
        let proposed = if let Some(sdp) = offer_body
            .sdp
            .filter(|_| stun.is_some() || scope.permits_ipv6())
        {
            self.budget
                .attempt(Duration::from_secs(6), async {
                    let peer = RtcPeer::create_with_turn(stun.as_deref(), scope, turn).await?;
                    let answer = peer.answer(&sdp).await?;
                    Ok::<_, DomainError>((peer, answer))
                })
                .await
                .and_then(Result::ok)
        } else {
            None
        };
        self.send(
            offer.request_id,
            *next_seq,
            MessageBody::P2pFileAnswer(P2pFileAnswerBody {
                sdp: proposed.as_ref().map(|(_, sdp)| sdp.clone()),
            }),
        )
        .await?;
        *next_seq += 1;
        let stream = if let Some((peer, _)) = proposed {
            self.budget
                .attempt(CONNECT_TIMEOUT, async {
                    let stream = candidate_frames(peer).await?;
                    crate::direct_file_lane::authenticate_controller(
                        stream,
                        self.identity,
                        self.noise.remote_public_key(),
                        &crate::direct_file_lane::binding(
                            self.session,
                            self.route,
                            offer_body.nonce,
                        ),
                    )
                    .await
                })
                .await
                .and_then(Result::ok)
        } else {
            None
        };
        let request = RequestId::new();
        self.send(
            request,
            *next_seq,
            MessageBody::FileLaneReady(FileLaneReadyBody {
                ready: stream.is_some(),
            }),
        )
        .await?;
        *next_seq += 1;
        let response = self.recv(Some(request)).await?;
        match response.body {
            MessageBody::FileLaneReady(FileLaneReadyBody { ready: true }) if stream.is_some() => {
                Ok(stream)
            }
            MessageBody::FileLaneReady(FileLaneReadyBody { ready: false }) => Ok(None),
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn real_webrtc_reliable_frames_and_noise_peer_binding(
    ) -> Result<(), Box<dyn std::error::Error>> {
        real_webrtc(Candidates::LocalFixture).await
    }
    #[tokio::test]
    async fn real_ipv6_webrtc_without_stun() -> Result<(), Box<dyn std::error::Error>> {
        real_webrtc(Candidates::LocalV6Fixture).await
    }
    async fn real_webrtc(scope: Candidates) -> Result<(), Box<dyn std::error::Error>> {
        let a = RtcPeer::create(None, scope).await?;
        let b = RtcPeer::create(None, scope).await?;
        let offer = a.offer().await?;
        if matches!(scope, Candidates::LocalV6Fixture) {
            assert!(offer.lines().any(|line| line.starts_with("a=candidate:")
                && line.split_ascii_whitespace().any(|field| field == "::1")));
        }
        let answer = b.answer(&offer).await?;
        a.accept_answer(&answer).await?;
        let (a, b) = tokio::try_join!(candidate_frames(a), candidate_frames(b))?;
        let id1 = agentlink_identity::DeviceIdentity::generate()?;
        let id2 = agentlink_identity::DeviceIdentity::generate()?;
        let binding = crate::direct_file_lane::binding(
            agentlink_domain::SessionId::new(),
            agentlink_domain::RouteId::new(),
            agentlink_domain::RequestId::new(),
        );
        let (a, b) = timeout(CONNECT_TIMEOUT, async {
            tokio::try_join!(
                crate::direct_file_lane::authenticate_controller(a, &id1, id2.public_key, &binding),
                crate::direct_file_lane::authenticate_target(
                    b,
                    id2.clone(),
                    id1.public_key,
                    binding.clone()
                )
            )
        })
        .await??;
        let data = vec![42; 44 * 1024];
        let (_, received) = timeout(CONNECT_TIMEOUT, async {
            tokio::try_join!(a.io.send_frame(&data), b.io.recv_frame())
        })
        .await??;
        assert_eq!(received, data);
        a.io.close().await;
        b.io.close().await;
        Ok(())
    }
}

#[cfg(test)]
mod recovery_tests;

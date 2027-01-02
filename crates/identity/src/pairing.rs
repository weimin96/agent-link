//! RFC 9807 OPAQUE using opaque-ke, with enrollment exclusively on the owner.
//! No password-derived routing identifiers, setup keys or records leave that device.
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RouteId};
use opaque_ke::{
    argon2::Argon2, rand::rngs::OsRng, CipherSuite, ClientLogin, ClientLoginFinishParameters,
    ClientRegistration, ClientRegistrationFinishParameters, CredentialFinalization,
    CredentialRequest, CredentialResponse, Ristretto255, ServerLogin, ServerLoginParameters,
    ServerRegistration, ServerSetup, TripleDh,
};
use ring::hmac;

struct Suite;
impl CipherSuite for Suite {
    type OprfCs = Ristretto255;
    type KeyExchange = TripleDh<Ristretto255, sha2::Sha512>;
    type Ksf = Argon2<'static>;
}
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::Unauthenticated,
        "协助码认证失败，请确认协助码仍有效。",
    )
}
/// Ordered endpoints, public credential slot, route and the full completed Noise transcript.
pub fn channel_context(
    route: RouteId,
    controller: DeviceId,
    target: DeviceId,
    slot: u8,
    transcript: &[u8; 32],
) -> Vec<u8> {
    [
        b"AgentLink/noise-opaque/v1\0".as_slice(),
        route.as_uuid().as_bytes(),
        controller.as_uuid().as_bytes(),
        target.as_uuid().as_bytes(),
        &[slot],
        transcript,
    ]
    .concat()
}
/// Non-serializable owner-local registration; its lifetime is controlled by the active invitation.
pub struct Registration {
    setup: ServerSetup<Suite>,
    record: ServerRegistration<Suite>,
    target: DeviceId,
}
impl Registration {
    pub fn new(target: DeviceId, password: &[u8]) -> Result<Self, DomainError> {
        let setup = ServerSetup::<Suite>::new(&mut OsRng);
        let client =
            ClientRegistration::<Suite>::start(&mut OsRng, password).map_err(|_| invalid())?;
        let server =
            ServerRegistration::<Suite>::start(&setup, client.message, target.as_uuid().as_bytes())
                .map_err(|_| invalid())?;
        let upload = client
            .state
            .finish(
                &mut OsRng,
                password,
                server.message,
                ClientRegistrationFinishParameters::default(),
            )
            .map_err(|_| invalid())?;
        Ok(Self {
            setup,
            record: ServerRegistration::finish(upload.message),
            target,
        })
    }
    pub fn respond(
        &self,
        request: &[u8],
        context: &[u8],
    ) -> Result<(PendingOwner, Vec<u8>), DomainError> {
        let request = CredentialRequest::deserialize(request).map_err(|_| invalid())?;
        let result = ServerLogin::start(
            &mut OsRng,
            &self.setup,
            Some(self.record.clone()),
            request,
            self.target.as_uuid().as_bytes(),
            ServerLoginParameters {
                context: Some(context),
                ..Default::default()
            },
        )
        .map_err(|_| invalid())?;
        Ok((
            PendingOwner(result.state),
            result.message.serialize().to_vec(),
        ))
    }
}
pub struct PendingOwner(ServerLogin<Suite>);
impl PendingOwner {
    pub fn finish(self, finalization: &[u8], context: &[u8]) -> Result<Vec<u8>, DomainError> {
        let msg = CredentialFinalization::deserialize(finalization).map_err(|_| invalid())?;
        let result = self
            .0
            .finish(
                msg,
                ServerLoginParameters {
                    context: Some(context),
                    ..Default::default()
                },
            )
            .map_err(|_| invalid())?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &result.session_key);
        Ok(hmac::sign(&key, OWNER_CONFIRMED).as_ref().to_vec())
    }
}
// Explicit post-KE3 confirmation. It cannot be substituted with an earlier server message.
const OWNER_CONFIRMED: &[u8] = b"AgentLink/opaque/v1/owner-accepted-KE3";
pub struct PendingController(ClientLogin<Suite>);
pub struct OwnerConfirmation(hmac::Key);
impl PendingController {
    pub fn start(password: &[u8]) -> Result<(Self, Vec<u8>), DomainError> {
        let result = ClientLogin::<Suite>::start(&mut OsRng, password).map_err(|_| invalid())?;
        Ok((Self(result.state), result.message.serialize().to_vec()))
    }
    pub fn finish(
        self,
        password: &[u8],
        response: &[u8],
        context: &[u8],
    ) -> Result<(OwnerConfirmation, Vec<u8>), DomainError> {
        let response = CredentialResponse::deserialize(response).map_err(|_| invalid())?;
        let result = self
            .0
            .finish(
                &mut OsRng,
                password,
                response,
                ClientLoginFinishParameters {
                    context: Some(context),
                    ..Default::default()
                },
            )
            .map_err(|_| invalid())?;
        Ok((
            OwnerConfirmation(hmac::Key::new(hmac::HMAC_SHA256, &result.session_key)),
            result.message.serialize().to_vec(),
        ))
    }
}
impl OwnerConfirmation {
    pub fn verify(self, receipt: &[u8]) -> Result<(), DomainError> {
        hmac::verify(&self.0, OWNER_CONFIRMED, receipt).map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SHORT: &[u8] = b"015819";
    fn proof(
        password: &[u8],
        entered: &[u8],
        owner_ctx: &[u8],
        controller_ctx: &[u8],
    ) -> Result<(), DomainError> {
        let enrollment = Registration::new(DeviceId::new(), password)?;
        let (controller, one) = PendingController::start(entered)?;
        let (owner, two) = enrollment.respond(&one, owner_ctx)?;
        let (confirm, three) = controller.finish(entered, &two, controller_ctx)?;
        let four = owner.finish(&three, owner_ctx)?;
        confirm.verify(&four)
    }
    #[test]
    fn both_code_types_require_mutual_confirmation() -> Result<(), DomainError> {
        for password in [SHORT, b"DB2-Temporary_LocalFixture19".as_slice()] {
            proof(password, password, b"test channel", b"test channel")?;
        }
        assert!(proof(SHORT, b"015818", b"test channel", b"test channel").is_err());
        Ok(())
    }
    #[test]
    fn rejects_different_transcript_route_target_and_endpoint_order() -> Result<(), DomainError> {
        let route = RouteId::new();
        let c = DeviceId::new();
        let t = DeviceId::new();
        let good = channel_context(route, c, t, 1, &[1; 32]);
        for other in [
            channel_context(route, c, t, 1, &[2; 32]),
            channel_context(RouteId::new(), c, t, 1, &[1; 32]),
            channel_context(route, c, DeviceId::new(), 1, &[1; 32]),
            channel_context(route, t, c, 1, &[1; 32]),
            channel_context(route, c, t, 2, &[1; 32]),
        ] {
            assert!(proof(SHORT, SHORT, &good, &other).is_err());
        }
        Ok(())
    }
    #[test]
    fn owner_confirmation_belongs_to_this_login_only() -> Result<(), DomainError> {
        let r = Registration::new(DeviceId::new(), SHORT)?;
        let run = || -> Result<_, DomainError> {
            let (c, one) = PendingController::start(SHORT)?;
            let (h, two) = r.respond(&one, b"ctx")?;
            let (confirm, three) = c.finish(SHORT, &two, b"ctx")?;
            let ack = h.finish(&three, b"ctx")?;
            Ok((confirm, ack))
        };
        let (a, _) = run()?;
        let (_, b) = run()?;
        assert!(a.verify(&b).is_err());
        Ok(())
    }
}

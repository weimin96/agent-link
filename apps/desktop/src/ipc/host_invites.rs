//! Owner-only aliases for one invitation. Both addresses reach the same fresh
//! route; the relay spends that single route atomically before any approval.
use super::*;
use agentlink_application::{PairingCredentials, PairingKind};
use agentlink_domain::{Redacted, RouteId};
use agentlink_protocol::rendezvous;
use agentlink_transport::RelayHttpClient;

#[derive(Clone)]
pub(super) struct LongCode {
    pub publisher: Redacted<String>,
    pub reader: Redacted<String>,
}
pub(super) struct LiveInvite {
    pub route: RouteId,
    pub mailbox: agentlink_transport::MailboxCredential,
    pub network_lane_credential: Option<agentlink_transport::network_lane::NetworkLaneCredential>,
    pub view: Arc<InviteView>,
    publisher: Redacted<String>,
    pub long: Option<LongCode>,
    pub pairing_auth: Arc<PairingCredentials>,
    short_code: Option<Redacted<String>>,
}
/// Non-secret projections only; mutations and publisher credentials never leave the writer.
pub(super) struct InviteView {
    pub expires_at: DateTime<Utc>,
    pub short: AtomicBool,
    pub used: Arc<AtomicBool>,
    pub claimed: Arc<AtomicBool>,
    pub stop: watch::Receiver<bool>,
}
impl InviteView {
    pub fn credential_valid(&self, now: DateTime<Utc>) -> bool {
        !*self.stop.borrow() && !self.used.load(Ordering::Acquire) && now < self.expires_at
    }
    pub fn available(&self, now: DateTime<Utc>) -> bool {
        self.credential_valid(now) && !self.claimed.load(Ordering::Acquire)
    }
}
/// Desktop polling must not contend with alias writes or relay cleanup.
pub(super) struct InviteSlot {
    writer: tokio::sync::Mutex<Option<LiveInvite>>,
    changes: StateChanges,
    view: watch::Sender<Option<Arc<InviteView>>>,
}
impl InviteSlot {
    pub fn new(changes: StateChanges) -> Self {
        Self {
            writer: Default::default(),
            changes,
            view: watch::Sender::new(None),
        }
    }
    pub fn changed(&self) {
        self.changes.mark(Section::Connection);
    }
    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, Option<LiveInvite>> {
        self.writer.lock().await
    }
    pub fn observe(&self) -> Option<Arc<InviteView>> {
        self.view.borrow().clone()
    }
    pub fn replace(
        &self,
        writer: &mut tokio::sync::MutexGuard<'_, Option<LiveInvite>>,
        next: Option<LiveInvite>,
    ) -> Option<LiveInvite> {
        self.view
            .send_replace(next.as_ref().map(|invite| invite.view.clone()));
        let previous = std::mem::replace(&mut **writer, next);
        self.changed();
        previous
    }
}
pub(super) fn temporary_code(input: Option<&str>) -> Result<Redacted<String>, DomainError> {
    if input.is_some() {
        return Err(DomainError::invalid_argument("临时码由系统随机生成"));
    }
    Ok(agentlink_application::generate_invite_code())
}
impl LiveInvite {
    pub async fn open(
        cfg: &HostSessionConfig,
        id: DeviceId,
        long: Option<LongCode>,
        short: Option<&str>,
        stop: watch::Receiver<bool>,
    ) -> Result<(Self, Redacted<String>), DomainError> {
        let client = RelayHttpClient::new(&cfg.relay_url)?.with_pairing_metadata();
        let secret = SqliteCredentialStore::generate_publisher()?;
        let receipt = client
            .arm_pake_invite(id, secret.expose(), cfg.invite_ttl_seconds)
            .await?;
        let mut live = Self {
            route: receipt.route_id,
            mailbox: receipt.mailbox_credential,
            network_lane_credential: receipt.network_lane_credential,
            view: Arc::new(InviteView {
                expires_at: receipt.expires_at,
                short: AtomicBool::new(false),
                used: Default::default(),
                claimed: Default::default(),
                stop,
            }),
            publisher: secret,
            long: None,
            pairing_auth: Arc::new(PairingCredentials::new(id)),
            short_code: None,
        };
        let result = live.set(&client, id, long, short).await;
        match result {
            Ok(code) => Ok((live, code)),
            Err(e) => {
                let _ = live.retire(&client, id).await;
                Err(e)
            }
        }
    }
    pub async fn set(
        &mut self,
        client: &RelayHttpClient,
        id: DeviceId,
        long: Option<LongCode>,
        short: Option<&str>,
    ) -> Result<Redacted<String>, DomainError> {
        if *self.view.stop.borrow() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "本次等待已停止",
            ));
        }
        if !self.view.available(Utc::now()) {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "协助邀请已失效",
            ));
        }
        if let Some(secret) = long {
            if rendezvous::normalize(secret.reader.expose()).is_none() {
                return Err(DomainError::invalid_argument("长期码格式无效"));
            }
            self.pairing_auth
                .set(
                    PairingKind::Long,
                    secret.reader.expose(),
                    self.view.expires_at,
                )
                .await?;
            if let Err(error) = client
                .set_invite_alias(
                    id,
                    self.route,
                    self.publisher.expose(),
                    true,
                    Some(PairingKind::Long.tag()),
                    None,
                )
                .await
            {
                self.pairing_auth.disable(PairingKind::Long)?;
                self.long = None;
                return Err(error);
            }
            let code = secret.reader.clone();
            self.long = Some(secret);
            Ok(code)
        } else {
            let mut code = temporary_code(short)?;
            for _ in 0..32 {
                if self
                    .short_code
                    .as_ref()
                    .is_none_or(|last| last.expose() != code.expose())
                {
                    break;
                }
                code = temporary_code(None)?;
            }
            if self
                .short_code
                .as_ref()
                .is_some_and(|last| last.expose() == code.expose())
            {
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "无法生成不同的临时协助码，请重试",
                ));
            }
            self.pairing_auth
                .set(PairingKind::Short, code.expose(), self.view.expires_at)
                .await?;
            if let Err(error) = client
                .set_invite_alias(
                    id,
                    self.route,
                    self.publisher.expose(),
                    false,
                    Some(PairingKind::Short.tag()),
                    None,
                )
                .await
            {
                self.pairing_auth.disable(PairingKind::Short)?;
                self.short_code = None;
                self.view.short.store(false, Ordering::Release);
                return Err(error);
            }
            self.short_code = Some(code.clone());
            self.view.short.store(true, Ordering::Release);
            Ok(code)
        }
    }

    /// A routing claim is public, not proof of possession. Re-arm only the
    /// unchanged local credentials and original deadline after a failed PAKE.
    /// The caller independently limits attempts and rejects owner revocation.
    pub async fn rearm_failed(
        mut self,
        client: &RelayHttpClient,
        id: DeviceId,
    ) -> Result<Self, DomainError> {
        if *self.view.stop.borrow() || self.view.used.load(Ordering::Acquire) {
            return Err(DomainError::new(ErrorCode::SessionRevoked, "邀请已停止"));
        }
        let expiry = self.view.expires_at;
        let ttl = (expiry - Utc::now()).num_seconds();
        if ttl < 1 {
            return Err(DomainError::new(ErrorCode::SessionExpired, "邀请已过期"));
        }
        let publisher = SqliteCredentialStore::generate_publisher()?;
        let receipt = client
            .arm_pake_invite(id, publisher.expose(), Some(ttl))
            .await?;
        self.route = receipt.route_id;
        self.mailbox = receipt.mailbox_credential;
        self.network_lane_credential = receipt.network_lane_credential;
        self.publisher = publisher;
        self.view = Arc::new(InviteView {
            expires_at: expiry.min(receipt.expires_at),
            short: AtomicBool::new(self.short_code.is_some()),
            used: Default::default(),
            claimed: Default::default(),
            stop: self.view.stop.clone(),
        });
        let result: Result<(), DomainError> = async {
            if self.short_code.is_some() {
                client
                    .set_invite_alias(
                        id,
                        self.route,
                        self.publisher.expose(),
                        false,
                        Some(PairingKind::Short.tag()),
                        None,
                    )
                    .await?;
            }
            if self.long.is_some() {
                client
                    .set_invite_alias(
                        id,
                        self.route,
                        self.publisher.expose(),
                        true,
                        Some(PairingKind::Long.tag()),
                        None,
                    )
                    .await?;
            }
            if *self.view.stop.borrow() {
                return Err(DomainError::new(ErrorCode::SessionRevoked, "邀请已停止"));
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            let _ = self.retire(client, id).await;
            self.pairing_auth.revoke()?;
            return Err(error);
        }
        Ok(self)
    }
    pub async fn disable_long(
        &mut self,
        client: &RelayHttpClient,
        id: DeviceId,
    ) -> Result<(), DomainError> {
        self.pairing_auth.disable(PairingKind::Long)?;
        client
            .set_invite_alias(id, self.route, self.publisher.expose(), true, None, None)
            .await?;
        self.long = None;
        Ok(())
    }
    pub async fn retire(&self, client: &RelayHttpClient, id: DeviceId) -> Result<(), DomainError> {
        client
            .disarm_remembered_invite(id, self.publisher.expose(), self.route)
            .await
    }
}

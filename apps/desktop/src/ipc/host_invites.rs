//! Owner-only aliases for one invitation. Both addresses reach the same fresh
//! route; the relay spends that single route atomically before any approval.
use super::*;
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
    short_hash: Option<String>,
}
/// Non-secret projections only; mutations and publisher credentials never leave the writer.
pub(super) struct InviteView {
    pub expires_at: DateTime<Utc>,
    pub short: AtomicBool,
    pub used: Arc<AtomicBool>,
    pub stop: watch::Receiver<bool>,
}
impl InviteView {
    pub fn available(&self, now: DateTime<Utc>) -> bool {
        !*self.stop.borrow() && !self.used.load(Ordering::Acquire) && now < self.expires_at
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
    Ok(agentlink_application::generate_invite_code_and_hash().0)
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
            .arm_remembered_invite(id, secret.expose(), cfg.invite_ttl_seconds)
            .await?;
        let mut live = Self {
            route: receipt.route_id,
            mailbox: receipt.mailbox_credential,
            network_lane_credential: receipt.network_lane_credential,
            view: Arc::new(InviteView {
                expires_at: receipt.expires_at,
                short: AtomicBool::new(false),
                used: Default::default(),
                stop,
            }),
            publisher: secret,
            long: None,
            short_hash: None,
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
        if let Some(secret) = long {
            let lookup = rendezvous::lookup(secret.reader.expose())
                .ok_or_else(|| DomainError::invalid_argument("长期码格式无效"))?;
            client
                .set_invite_alias(
                    id,
                    self.route,
                    self.publisher.expose(),
                    true,
                    Some(&lookup),
                    Some(secret.publisher.expose()),
                )
                .await?;
            let code = secret.reader.clone();
            self.long = Some(secret);
            Ok(code)
        } else {
            let mut code = temporary_code(short)?;
            let mut hash = agentlink_application::hash_invite_code(code.expose());
            for _ in 0..32 {
                if self.short_hash.as_deref() != Some(&hash) {
                    break;
                }
                code = temporary_code(None)?;
                hash = agentlink_application::hash_invite_code(code.expose());
            }
            if self.short_hash.as_deref() == Some(&hash) {
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "无法生成不同的临时协助码，请重试",
                ));
            }
            client
                .set_invite_alias(
                    id,
                    self.route,
                    self.publisher.expose(),
                    false,
                    Some(&hash),
                    None,
                )
                .await?;
            self.short_hash = Some(hash);
            self.view.short.store(true, Ordering::Release);
            Ok(code)
        }
    }
    pub async fn disable_long(
        &mut self,
        client: &RelayHttpClient,
        id: DeviceId,
    ) -> Result<(), DomainError> {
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

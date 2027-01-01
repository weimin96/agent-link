//! Only validated application metadata may open a bounded continuation run.
//! Each continuation is still a distinct Noise message with a checked nonce.
use agentlink_domain::{DomainError, MessageId};
use agentlink_protocol::{Envelope, MAX_DIRECT_FILE_WINDOW_PARTS};
use agentlink_transport::FileBurstPart;

use super::direct_file_lane::invalid;
#[derive(Default)]
pub(super) struct Burst {
    tx: Option<FileBurstPart>,
    rx: Option<FileBurstPart>,
    last: Option<(Envelope, bool)>,
}
fn next(part: Option<FileBurstPart>) -> Result<Option<FileBurstPart>, DomainError> {
    let Some(mut p) = part else { return Ok(None) };
    if p.remaining >= MAX_DIRECT_FILE_WINDOW_PARTS {
        return Err(invalid());
    }
    if p.remaining == 0 {
        return Ok(None);
    }
    p.seq = p.seq.checked_add(1).ok_or_else(invalid)?;
    p.remaining -= 1;
    Ok(Some(p))
}
impl Burst {
    pub fn sending(&self) -> bool {
        self.tx.is_some()
    }
    pub fn sending_continuation(&self, part: Option<FileBurstPart>) -> Result<bool, DomainError> {
        if self.tx.is_some() && self.tx != part {
            return Err(invalid());
        }
        next(part)?;
        Ok(self.tx.is_some())
    }
    pub fn sent(&mut self, part: Option<FileBurstPart>) -> Result<(), DomainError> {
        self.tx = next(part)?;
        Ok(())
    }
    pub fn synthetic(&self) -> Result<Option<Envelope>, DomainError> {
        if self.rx.is_none() {
            return Ok(None);
        }
        let (anchor, _) = self.last.as_ref().ok_or_else(invalid)?;
        let mut env = anchor.clone();
        env.message_id = MessageId::new();
        Ok(Some(env))
    }
    pub fn received(&mut self, env: &Envelope, synthetic: bool) {
        // Never retain payload bytes. Only the original route, protocol and expiry
        // are inherited by synthetic envelopes; business identity comes from Noise.
        self.last = Some((
            Envelope {
                v: env.v,
                route_id: env.route_id,
                message_id: env.message_id,
                expires_at: env.expires_at,
                payload: String::new(),
            },
            synthetic,
        ));
    }
    pub fn synthetic_id(&self, id: MessageId) -> bool {
        self.last
            .as_ref()
            .is_some_and(|(e, s)| *s && e.message_id == id)
    }
    pub fn validated(
        &mut self,
        id: MessageId,
        part: Option<FileBurstPart>,
    ) -> Result<(), DomainError> {
        let (last, synthetic) = self.last.as_ref().ok_or_else(invalid)?;
        if last.message_id != id || (*synthetic && (self.rx.is_none() || self.rx != part)) {
            return Err(invalid());
        }
        self.rx = next(part)?;
        Ok(())
    }
}

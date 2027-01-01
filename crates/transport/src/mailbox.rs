//! Independent role credential for the relay mailbox. It is never a device
//! identity, never sent as a URL parameter, and never grants remote operations.
use super::*;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use serde::{Deserialize, Deserializer};
use uuid::Uuid;

#[derive(Clone)]
pub struct MailboxCredential {
    value: Uuid,
    bound: Option<(String, RouteId, DeviceId)>,
}
impl<'de> Deserialize<'de> for MailboxCredential {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self {
            value: Uuid::deserialize(d)?,
            bound: None,
        })
    }
}
impl std::fmt::Debug for MailboxCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MailboxCredential([REDACTED])")
    }
}
impl MailboxCredential {
    pub(crate) fn bind(&mut self, c: &RelayHttpClient, r: RouteId, d: DeviceId) {
        self.bound = Some((c.base_url().to_owned(), r, d));
    }
    pub(crate) fn headers(
        &self,
        c: &RelayHttpClient,
        r: RouteId,
        d: DeviceId,
    ) -> Result<HeaderMap, DomainError> {
        c.ensure_mailbox_transport()?;
        if !self.bound.as_ref().is_some_and(|(origin, route, device)| {
            origin == c.base_url() && *route == r && *device == d
        }) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "relay mailbox scope mismatch",
            ));
        }
        let mut headers = HeaderMap::new();
        let mut v = HeaderValue::from_str(&format!("Bearer {}", self.value))
            .map_err(|_| DomainError::invalid_argument("invalid relay membership"))?;
        v.set_sensitive(true);
        headers.insert(AUTHORIZATION, v);
        Ok(headers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receipt_is_scoped_redacted_and_not_valid_on_cleartext_remote(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let client = RelayHttpClient::new("https://relay.example.invalid")?;
        let id = DeviceId::new();
        let route = RouteId::new();
        let token = Uuid::new_v4();
        let mut c: MailboxCredential = serde_json::from_value(serde_json::json!(token))?;
        assert!(!format!("{c:?}").contains(&token.to_string()));
        assert!(c.headers(&client, route, id).is_err());
        c.bind(&client, route, id);
        assert!(c
            .headers(&client, route, id)?
            .get(AUTHORIZATION)
            .is_some_and(|h| h.is_sensitive()));
        assert!(c.headers(&client, RouteId::new(), id).is_err());
        assert!(c.headers(&client, route, DeviceId::new()).is_err());
        assert!(c
            .headers(
                &RelayHttpClient::new("https://other.example.invalid")?,
                route,
                id
            )
            .is_err());
        for invalid in [
            "http://192.0.2.1",
            "https://user@relay.example.invalid",
            "https://relay.example.invalid/?secret=foo",
        ] {
            assert!(RelayHttpClient::new(invalid)?
                .ensure_mailbox_transport()
                .is_err());
        }
        Ok(())
    }
}

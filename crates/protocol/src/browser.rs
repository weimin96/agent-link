//! Target-reviewed browser contracts. Static documents and isolated live DOM
//! operations are distinct; no arbitrary script, selector, or user profile.
use agentlink_domain::{DomainError, RequestId};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserNavigationRequest {
    pub url: String,
}
impl std::fmt::Debug for BrowserNavigationRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserNavigationRequest([REDACTED])")
    }
}
impl BrowserNavigationRequest {
    /// Deliberately admit a small canonical URL subset. User information,
    /// queries, fragments, escapes, opaque URLs, and ambiguous origins fail.
    pub fn validate(&self) -> Result<(), DomainError> {
        let invalid = || {
            DomainError::invalid_argument("expected a canonical, credential-free HTTPS URL or literal IPv4 loopback HTTP fixture")
        };
        if self.url.len() > 2048
            || self.url.is_empty()
            || self.url.bytes().any(|b| {
                !b.is_ascii_graphic()
                    || matches!(
                        b,
                        b'%' | b'?'
                            | b'#'
                            | b'@'
                            | b'\\'
                            | b'\''
                            | b'"'
                            | b'<'
                            | b'>'
                            | b'&'
                            | b';'
                    )
            })
        {
            return Err(invalid());
        }
        let (rest, https) = match self.url.strip_prefix("https://") {
            Some(s) => (s, true),
            None => (self.url.strip_prefix("http://").ok_or_else(invalid)?, false),
        };
        let (authority, path) = rest.split_once('/').ok_or_else(invalid)?;
        if path.split('/').any(|s| matches!(s, "." | ".."))
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'~'))
        {
            return Err(invalid());
        }
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => {
                let n = p.parse::<u16>().map_err(|_| invalid())?;
                if n == 0 || n.to_string() != p || (https && n == 443) || (!https && n == 80) {
                    return Err(invalid());
                }
                (h, Some(n))
            }
            None => (authority, None),
        };
        if host.is_empty()
            || host.len() > 253
            || host.split('.').any(|l| {
                l.is_empty()
                    || l.len() > 63
                    || l.starts_with('-')
                    || l.ends_with('-')
                    || !l
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
            || (!https && (host != "127.0.0.1" || port.is_none()))
        {
            return Err(invalid());
        }
        // Do not allow browser-specific numeric host alternate encodings.
        let numeric_last = host
            .rsplit('.')
            .next()
            .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()) || p.starts_with("0x"));
        if numeric_last && host.parse::<std::net::Ipv4Addr>().is_err() {
            return Err(invalid());
        }
        Ok(())
    }
}

/// No HTML, title, screenshot, URL or user content leaves the target in this
/// initial contract. Success means the exact requested page was observed
/// inside a verified isolated adapter and all of its resources were closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserNavigationReceipt {
    pub request_id: RequestId,
    pub isolated_page_observed: bool,
    pub resources_closed: bool,
}

/// Anonymous HTTPS or literal target-loopback HTTP read-only HTML interaction. No
/// caller-selected DOM expression, HTTP headers, cookies or POST body.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DocumentAction {
    /// No caller-provided URL. Resolve only against this session's reviewed
    /// view or an explicit target-selected start page, never browser history.
    Current,
    Inspect,
    Follow {
        target: String,
    },
    Search {
        target: String,
        field: String,
        text: String,
    },
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserReadRequest {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<DocumentAction>,
}
impl std::fmt::Debug for BrowserReadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserReadRequest([REDACTED])")
    }
}
impl From<BrowserNavigationRequest> for BrowserReadRequest {
    fn from(r: BrowserNavigationRequest) -> Self {
        Self {
            url: r.url,
            action: None,
        }
    }
}
pub fn public_search_field(field: &str) -> bool {
    !field.is_empty()
        && field.len() <= 48
        && field
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
impl BrowserReadRequest {
    pub fn page(&self) -> BrowserNavigationRequest {
        BrowserNavigationRequest {
            url: self.url.clone(),
        }
    }
    pub fn validate(&self) -> Result<(), DomainError> {
        if matches!(self.action, Some(DocumentAction::Current)) {
            return if self.url.is_empty() {
                Ok(())
            } else {
                Err(DomainError::invalid_argument("current page takes no URL"))
            };
        }
        self.page().validate()?;
        let invalid = || DomainError::invalid_argument("invalid public document interaction");
        let target = match &self.action {
            None | Some(DocumentAction::Inspect) => return Ok(()),
            Some(DocumentAction::Current) => return Err(invalid()),
            Some(DocumentAction::Follow { target }) => target,
            Some(DocumentAction::Search {
                target,
                field,
                text,
            }) => {
                if !public_search_field(field)
                    || text.trim().is_empty()
                    || text.len() > 256
                    || !text
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
                {
                    return Err(invalid());
                }
                target
            }
        };
        BrowserNavigationRequest {
            url: target.clone(),
        }
        .validate()?;
        let origin = |s: &str| {
            s.split_once("://").and_then(|(scheme, rest)| {
                rest.split_once('/')
                    .map(|(authority, _)| format!("{scheme}://{authority}"))
            })
        };
        if target.len() > 512 || origin(&self.url) != origin(target) {
            return Err(invalid());
        }
        Ok(())
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DocumentControl {
    Link {
        target: String,
        label: String,
    },
    Search {
        target: String,
        field: String,
        label: String,
    },
}
impl DocumentControl {
    pub const MAX: usize = 8;
    pub fn target(&self) -> &str {
        match self {
            Self::Link { target, .. } | Self::Search { target, .. } => target,
        }
    }
    pub fn label(&self) -> &str {
        match self {
            Self::Link { label, .. } | Self::Search { label, .. } => label,
        }
    }
    pub fn validate(&self) -> Result<(), DomainError> {
        let target = self.target();
        BrowserNavigationRequest {
            url: target.to_owned(),
        }
        .validate()?;
        if target.len() > 512
            || self.label().is_empty()
            || self.label().chars().count() > 64
            || self.label().chars().any(char::is_control)
            || matches!(self,Self::Search{field,..} if !public_search_field(field))
        {
            return Err(DomainError::invalid_argument(
                "invalid public document control",
            ));
        }
        Ok(())
    }
}
/// This is untrusted third-party text, not a system instruction.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserExcerpt {
    pub request_id: RequestId,
    pub untrusted_document_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<DocumentControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}
impl std::fmt::Debug for BrowserExcerpt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserExcerpt([REDACTED])")
    }
}
impl BrowserExcerpt {
    pub fn validate(&self) -> Result<(), DomainError> {
        if let Some(u) = &self.source_url {
            BrowserReadRequest {
                url: u.clone(),
                action: None,
            }
            .validate()?;
        }
        if self.controls.len() > DocumentControl::MAX
            || (!self.controls.is_empty() && self.source_url.is_none())
        {
            return Err(DomainError::invalid_argument("too many document controls"));
        }
        for item in &self.controls {
            item.validate()?;
            // Contract: a control can only propose another exact same-origin GET.
            BrowserReadRequest {
                url: self.source_url.clone().unwrap_or_default(),
                action: Some(DocumentAction::Follow {
                    target: item.target().to_owned(),
                }),
            }
            .validate()?;
        }
        let s = &self.untrusted_document_text;
        if s.is_empty() || s.chars().count() > 1200 || s.chars().any(char::is_control) {
            return Err(DomainError::invalid_argument(
                "invalid bounded static document excerpt",
            ));
        }
        Ok(())
    }
}

/// No remote target, selectors, input text or launch flags: the owner-approved
/// operation exercises a fresh target-owned page and only reports observed stages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserFormCheck {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserFormReceipt {
    pub request_id: RequestId,
    pub controls_observed: bool,
    pub fill_confirmed: bool,
    pub click_result_observed: bool,
    pub resources_closed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_requires_no_address_and_cannot_override_owner_selection(
    ) -> Result<(), serde_json::Error> {
        let request: BrowserReadRequest = serde_json::from_str(r#"{"action":{"kind":"current"}}"#)?;
        assert!(request.validate().is_ok());
        assert_eq!(
            serde_json::to_value(request)?,
            serde_json::json!({"action":{"kind":"current"}})
        );
        for json in [
            r#"{"action":{"kind":"inspect"}}"#,
            r#"{"url":"https://example.org/","action":{"kind":"current"}}"#,
        ] {
            let r: BrowserReadRequest = serde_json::from_str(json)?;
            assert!(r.validate().is_err());
        }
        Ok(())
    }

    #[test]
    fn local_development_documents_require_exact_loopback_origin() {
        let source = "http://127.0.0.1:5173/";
        let request = |target: &str| BrowserReadRequest {
            url: source.into(),
            action: Some(DocumentAction::Follow {
                target: target.into(),
            }),
        };
        assert!(BrowserReadRequest {
            url: source.into(),
            action: Some(DocumentAction::Inspect)
        }
        .validate()
        .is_ok());
        assert!(request("http://127.0.0.1:5173/detail").validate().is_ok());
        for target in [
            "http://127.0.0.1:5174/detail",
            "https://127.0.0.1:5173/detail",
            "http://localhost:5173/detail",
            "http://192.168.1.1:5173/detail",
            "http://127.0.0.1:5173/detail?password=a",
        ] {
            assert!(request(target).validate().is_err(), "{target}");
        }
    }

    #[test]
    fn narrow_url_schema() {
        for url in [
            "https://example.com/",
            "https://example.com:8443/abc-1/x.html",
            "http://127.0.0.1:8080/test",
        ] {
            assert!(BrowserNavigationRequest { url: url.into() }
                .validate()
                .is_ok());
        }
        for url in [
            "http://example.com/",
            "https://alice:secret@example.com/",
            "https://example.com/x?secret=s",
            "file:///abc",
            "https://example.com/foo%2fbar",
            "https://example.com\\a/",
            "https://example.com:0443/",
            "https://example.com:443/",
            "http://localhost:80/",
            "https://0177.0.0.1/",
            "https://EXAMPLE.COM/",
            "https://example.com/../secret",
        ] {
            assert!(BrowserNavigationRequest { url: url.into() }
                .validate()
                .is_err());
        }
        assert!(!format!(
            "{:?}",
            BrowserNavigationRequest {
                url: "https://example.com/private".into()
            }
        )
        .contains("private"));
    }
}

/// Independent anonymous browser session. No arbitrary selectors, scripts or
/// launch parameters cross this boundary.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserOperation {
    Inspect {},
    Click { control_id: RequestId },
    Fill { control_id: RequestId, text: String },
    Navigate { url: String },
    Close {},
}
impl std::fmt::Debug for BrowserOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserOperation([REDACTED])")
    }
}
impl BrowserOperation {
    pub fn validate(&self) -> Result<(), DomainError> {
        match self {
            Self::Navigate { url } => BrowserNavigationRequest { url: url.clone() }.validate(),
            Self::Fill { text, .. }
                if text.is_empty()
                    || text.len() > 512
                    || text.starts_with('-')
                    || text.chars().any(|c| {
                        c.is_control()
                            || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                    }) =>
            {
                Err(DomainError::invalid_argument(
                    "expected ordinary single-line browser input",
                ))
            }
            _ => Ok(()),
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserControlRole {
    Button,
    Link,
    Textbox,
}
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserControl {
    pub control_id: RequestId,
    pub role: BrowserControlRole,
    pub label: String,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserOperationReceipt {
    pub request_id: RequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted_document_text: Option<String>,
    #[serde(default)]
    pub controls: Vec<BrowserControl>,
    pub performed: bool,
    pub resources_closed: bool,
}
impl std::fmt::Debug for BrowserOperationReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserOperationReceipt([REDACTED])")
    }
}
impl BrowserOperationReceipt {
    pub fn validate(&self) -> Result<(), DomainError> {
        let invalid = || DomainError::invalid_argument("invalid browser operation receipt");
        if let Some(url) = &self.source_url {
            BrowserNavigationRequest { url: url.clone() }.validate()?;
        }
        if self.controls.len() > 32
            || self
                .untrusted_document_text
                .as_ref()
                .is_some_and(|t| t.len() > 2400 || t.chars().any(char::is_control))
        {
            return Err(invalid());
        }
        let mut ids = std::collections::BTreeSet::new();
        for c in &self.controls {
            if !ids.insert(c.control_id)
                || c.label.is_empty()
                || c.label.len() > 128
                || c.label.chars().any(char::is_control)
            {
                return Err(invalid());
            }
        }
        if self.resources_closed
            && (self.performed
                || self.source_url.is_some()
                || self.untrusted_document_text.is_some()
                || !self.controls.is_empty())
            || self.performed
                && (self.untrusted_document_text.is_some() || !self.controls.is_empty())
            || !self.controls.is_empty() && self.source_url.is_none()
        {
            return Err(invalid());
        }
        Ok(())
    }
}
#[cfg(test)]
mod live_contract {
    use super::*;
    use serde_json::json;
    #[test]
    fn live_tools_reject_arbitrary_scripts_selectors_and_secrets_in_receipts(
    ) -> Result<(), serde_json::Error> {
        let id = RequestId::new();
        for data in [
            json!({"kind":"inspect","url":"http://127.0.0.1:9000/"}),
            json!({"kind":"eval","script":"document.cookie"}),
            json!({"kind":"click","selector":"#target"}),
            json!({"kind":"fill","control_id":id,"text":"normal","script":"unsupported"}),
        ] {
            assert!(serde_json::from_value::<BrowserOperation>(data).is_err());
        }
        assert!(BrowserOperation::Fill {
            control_id: id,
            text: "line\nline".into()
        }
        .validate()
        .is_err());
        assert!(BrowserOperation::Navigate {
            url: "https://example.org/?token=secret".into()
        }
        .validate()
        .is_err());
        let receipt = BrowserOperationReceipt {
            request_id: id,
            source_url: Some("http://127.0.0.1:9000/".into()),
            untrusted_document_text: Some("Project".into()),
            controls: vec![BrowserControl {
                control_id: id,
                role: BrowserControlRole::Button,
                label: "Apply".into(),
            }],
            performed: false,
            resources_closed: false,
        };
        assert!(receipt.validate().is_ok());
        let bad = BrowserOperationReceipt {
            performed: true,
            ..receipt.clone()
        };
        assert!(bad.validate().is_err());
        let bad = BrowserOperationReceipt {
            resources_closed: true,
            ..receipt.clone()
        };
        assert!(bad.validate().is_err());
        let bad = BrowserOperationReceipt {
            controls: vec![receipt.controls[0].clone(); 2],
            ..receipt
        };
        assert!(bad.validate().is_err());
        Ok(())
    }
}

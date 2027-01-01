//! Short-lived control references for an *already admitted, owned document*.
//! Selection and browser/network confinement are separate gates. Accessibility
//! roles alone do not prove a foreign textbox is safe to operate.
use super::{unknown, DomainError};
use devbridge_domain::RequestId;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Role {
    Field,
    Button,
}
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Node {
    role: Role,
    name: String,
    engine_id: String,
}

#[derive(PartialEq, Eq)]
pub(super) struct Observed(Vec<Node>);

impl Observed {
    pub(super) fn parse(raw: &Value) -> Result<Self, DomainError> {
        let refs = raw["refs"].as_object().ok_or_else(unknown)?;
        if refs.len() > 64 {
            return Err(unknown());
        }
        let mut nodes = Vec::new();
        let mut seen = BTreeSet::new();
        for (key, item) in refs {
            let role = match item["role"].as_str() {
                Some("textbox" | "searchbox") => Role::Field,
                Some("button") => Role::Button,
                _ => continue,
            };
            let id = key
                .strip_prefix('e')
                .filter(|n| {
                    !n.is_empty()
                        && n.len() <= 4
                        && !n.starts_with('0')
                        && n.bytes().all(|c| c.is_ascii_digit())
                })
                .ok_or_else(unknown)?;
            let name = item["name"]
                .as_str()
                .filter(|s| {
                    !s.trim().is_empty() && s.len() <= 128 && s.chars().all(|c| !c.is_control())
                })
                .ok_or_else(unknown)?;
            if !seen.insert((role, name)) {
                return Err(unknown());
            }
            nodes.push(Node {
                role,
                name: name.into(),
                engine_id: format!("@e{id}"),
            });
        }
        nodes.sort();
        Ok(Self(nodes))
    }
    pub(super) fn issue(self, page: &str) -> View {
        let handles = self
            .0
            .iter()
            .map(|n| (RequestId::new(), n.clone()))
            .collect();
        View {
            page: page.into(),
            snapshot: self,
            handles,
            observed: Instant::now(),
        }
    }
}

pub(super) struct View {
    page: String,
    snapshot: Observed,
    handles: BTreeMap<RequestId, Node>,
    observed: Instant,
}
impl View {
    pub(super) fn control(&self, role: Role, name: &str) -> Result<RequestId, DomainError> {
        self.handles
            .iter()
            .find_map(|(id, n)| (n.role == role && n.name == name).then_some(*id))
            .ok_or_else(unknown)
    }
    /// Consumes the entire observation on *any* attempt, including a role
    /// mismatch, an unknown handle, a changed page or an unconfirmed outcome.
    pub(super) fn resolve(
        self,
        page: &str,
        current: &Observed,
        id: RequestId,
        role: Role,
    ) -> Result<String, DomainError> {
        if self.page != page
            || self.observed.elapsed() > Duration::from_secs(30)
            || self.snapshot != *current
        {
            return Err(unknown());
        }
        self.handles
            .get(&id)
            .filter(|n| n.role == role)
            .map(|n| n.engine_id.clone())
            .ok_or_else(unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn snapshot(name: &str) -> Result<Observed, DomainError> {
        Observed::parse(
            &json!({"refs":{"e1":{"role":"textbox","name":"Project query"},"e2":{"role":"button","name":name}}}),
        )
    }
    #[test]
    fn handle_bound_to_view_role_page_and_control_tree() -> Result<(), DomainError> {
        for mode in 0..6 {
            let mut view = snapshot("Preview")?.issue("owned/page1");
            let id = view.control(Role::Button, "Preview")?;
            let current = if mode == 1 {
                snapshot("Submit")?
            } else {
                snapshot("Preview")?
            };
            if mode == 4 {
                view.observed = Instant::now() - Duration::from_secs(31);
            }
            let result = view.resolve(
                if mode == 2 {
                    "owned/page2"
                } else {
                    "owned/page1"
                },
                &current,
                if mode == 5 { RequestId::new() } else { id },
                if mode == 3 { Role::Field } else { Role::Button },
            );
            assert_eq!(result.is_ok(), mode == 0);
            if let Ok(engine) = result {
                assert_eq!(engine, "@e2");
            }
        }
        let a = snapshot("OK")?.issue("same");
        let b = snapshot("OK")?.issue("same");
        assert!(b
            .resolve(
                "same",
                &snapshot("OK")?,
                a.control(Role::Button, "OK")?,
                Role::Button
            )
            .is_err());
        Ok(())
    }
    #[test]
    fn ambiguous_labels_malformed_refs_or_names_refused() {
        for bad in [
            json!({"e1":{"role":"button","name":"Go"},"e7":{"role":"button","name":"Go"}}),
            json!({"e3 foo":{"role":"button","name":"Go"}}),
            json!({"e3":{"role":"button","name":"Go\nNext"}}),
            json!({"e3":{"role":"textbox","name":""}}),
        ] {
            assert!(Observed::parse(&json!({"refs":bad})).is_err())
        }
    }
}

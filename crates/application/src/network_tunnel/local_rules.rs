//! Local routing policy is not remote authorization. Rules express preferences
//! for exact destinations and a particular live, owner-approved proxy grant.
//! No intercepting platform adapter or application identity proof is provided
//! here, and PAC must never infer an application from HTTP metadata.
use super::{
    scope::{Destination, Scope},
    NetworkRule, PreparedSystemProxy,
};
use agentlink_domain::{RequestId, SessionId};
use serde::{de, Deserialize, Deserializer, Serialize};
use std::io;

const MAX_LOCAL_RULES: usize = 64;

/// Both IDs matter: reconnecting the same peer or granting another rule never
/// silently activates a stale local preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyBinding {
    pub session: SessionId,
    pub grant: RequestId,
}
impl ProxyBinding {
    fn valid(&self) -> bool {
        !self.session.as_uuid().is_nil() && !self.grant.as_uuid().is_nil()
    }
}

/// An expected stable digest of a future native OS-authenticated application
/// identity. This is a selector, not evidence: a JSON rule, file path, process
/// name, user agent or HTTP header cannot create a VerifiedApplicationIdentity.
/// The platform-specific canonical evidence format and OS verifier must be
/// reviewed together before a production attestor is implemented.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "platform", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplicationSelector {
    Macos { identity_sha256: [u8; 32] },
    Windows { identity_sha256: [u8; 32] },
}
impl ApplicationSelector {
    fn valid(&self) -> bool {
        let digest = match self {
            Self::Macos { identity_sha256 } | Self::Windows { identity_sha256 } => identity_sha256,
        };
        *digest != [0; 32]
    }
}

/// Deliberately opaque and not deserializable. Only a future reviewed native
/// attestor may construct this. Today no production route has such a proof.
pub struct VerifiedApplicationIdentity(ApplicationSelector);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalRouteAction {
    Direct,
    Proxy { via: ProxyBinding },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalProxyRule {
    pub destination: Destination,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application: Option<ApplicationSelector>,
    pub route: LocalRouteAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalRouteDecision {
    Direct,
    Proxy(ProxyBinding),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LocalProxyRules {
    // Immutable while a proxy lease is active; a different selection must
    // close the old listener/lease before creating a new exact grant.
    rules: Vec<LocalProxyRule>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid local proxy rule")
}
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "PAC cannot enforce application or multiple proxy bindings",
    )
}

fn bounded_rules<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<LocalProxyRule>, D::Error> {
    struct Rules;
    impl<'de> de::Visitor<'de> for Rules {
        type Value = Vec<LocalProxyRule>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "up to {MAX_LOCAL_RULES} local proxy rules")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut rules = Vec::new();
            while let Some(rule) = seq.next_element()? {
                if rules.len() == MAX_LOCAL_RULES {
                    return Err(de::Error::custom("too many local proxy rules"));
                }
                rules.push(rule);
            }
            Ok(rules)
        }
    }
    d.deserialize_seq(Rules)
}
impl<'de> Deserialize<'de> for LocalProxyRules {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            // Old/no preferences are DIRECT, never auto-start an old service
            // bookmark or reinterpret it as an authorization.
            #[serde(default, deserialize_with = "bounded_rules")]
            rules: Vec<LocalProxyRule>,
        }
        Self::new(Wire::deserialize(d)?.rules).map_err(de::Error::custom)
    }
}

impl LocalProxyRules {
    pub fn new(mut rules: Vec<LocalProxyRule>) -> io::Result<Self> {
        if rules.len() > MAX_LOCAL_RULES {
            return Err(invalid());
        }
        for rule in &mut rules {
            rule.destination = Destination::new(&rule.destination.host, rule.destination.port)?;
            if rule.application.as_ref().is_some_and(|app| !app.valid())
                || matches!(rule.route, LocalRouteAction::Proxy { via } if !via.valid())
            {
                return Err(invalid());
            }
        }
        Ok(Self { rules })
    }

    pub fn rules(&self) -> &[LocalProxyRule] {
        &self.rules
    }

    // Ordered, exact-match evaluation. An applicable app rule with unknown
    // identity fails DIRECT rather than falling through to a broader proxy
    // rule. An explicitly chosen but dead/unapproved grant also fails DIRECT
    // rather than silently falling through to another grant.
    fn select(
        &self,
        destination: &Destination,
        app: Option<&VerifiedApplicationIdentity>,
    ) -> LocalRouteDecision {
        let Ok(destination) = Destination::new(&destination.host, destination.port) else {
            return LocalRouteDecision::Direct;
        };
        for rule in &self.rules {
            if rule.destination != destination {
                continue;
            }
            if let Some(expected) = &rule.application {
                match app {
                    None => return LocalRouteDecision::Direct,
                    Some(identity) if &identity.0 != expected => continue,
                    Some(_) => {}
                }
            }
            return match rule.route {
                LocalRouteAction::Direct => LocalRouteDecision::Direct,
                LocalRouteAction::Proxy { via } => LocalRouteDecision::Proxy(via),
            };
        }
        LocalRouteDecision::Direct
    }

    /// Routing decisions do not expose a local proxy listener or open a
    /// connection. The only live authority inputs are actual approved guards,
    /// never separately deserialized status or a caller-supplied boolean.
    pub fn evaluate(
        &self,
        destination: &Destination,
        app: Option<&VerifiedApplicationIdentity>,
        live_proxies: &[&PreparedSystemProxy],
    ) -> LocalRouteDecision {
        let selected = self.select(destination, app);
        if let LocalRouteDecision::Proxy(binding) = selected {
            let mut matches = live_proxies.iter().filter(|p| p.binding() == binding);
            if let Some(proxy) = matches.next() {
                if matches.next().is_none() && proxy.permits(destination) {
                    return selected;
                }
            }
        }
        LocalRouteDecision::Direct
    }

    /// A single system PAC cannot identify the calling application and this
    /// frontend can represent exactly ONE approved session grant. Reject
    /// unrepresentable preferences instead of compiling surprising semantics.
    pub(super) fn project_pac(
        &self,
        binding: ProxyBinding,
        approved: &Scope,
    ) -> io::Result<Vec<Destination>> {
        if !binding.valid() {
            return Err(invalid());
        }
        if self.rules.iter().any(|r| {
            r.application.is_some()
                || matches!(r.route, LocalRouteAction::Proxy { via } if via != binding)
        }) {
            return Err(unsupported());
        }
        if self.rules.iter().any(|r| {
            matches!(r.route, LocalRouteAction::Proxy { .. }) && !approved.allows(&r.destination)
        }) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(approved
            .rules()
            .iter()
            .filter(|destination| {
                self.select(destination, None) == LocalRouteDecision::Proxy(binding)
            })
            .cloned()
            .collect())
    }

    /// Pure projection of policy for an already live grant. This does not
    /// reconfigure an existing running listener. To apply a different selection,
    /// stop the old lease and start another explicit scoped approval using the
    /// exact selected destinations.
    pub fn pac_targets(&self, proxy: &PreparedSystemProxy) -> io::Result<Vec<NetworkRule>> {
        if !proxy.is_live() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let targets = self.project_pac(proxy.binding(), &proxy.scope)?;
        if targets.iter().any(|d| !proxy.permits(d)) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(targets
            .into_iter()
            .map(|d| NetworkRule {
                host: d.host,
                port: d.port,
            })
            .collect())
    }

    /// Default local policy for an actual explicitly approved proxy is the
    /// exact destination set chosen for that grant (everything else DIRECT).
    /// No app-specific or subsequent grant rule is inferred or persisted.
    pub(super) fn for_grant(binding: ProxyBinding, scope: &Scope) -> Self {
        Self {
            rules: scope
                .rules()
                .iter()
                .cloned()
                .map(|destination| LocalProxyRule {
                    destination,
                    application: None,
                    route: LocalRouteAction::Proxy { via: binding },
                })
                .collect(),
        }
    }

    // The actual HTTP frontend checks this same immutable binding/selection
    // even when a local caller bypasses PAC. Independently, the Noise worker
    // enforces session lifetime and target's pinned ApprovedScope.
    pub(super) fn selects_exact_proxy(
        &self,
        binding: ProxyBinding,
        destination: &Destination,
    ) -> bool {
        self.select(destination, None) == LocalRouteDecision::Proxy(binding)
    }
}

/// The initial local preference must be a nonempty SUBSET of the requested
/// exact service scope. The eventual target approval is narrowed to that
/// selection; this function neither authorizes nor resolves any destination.
pub(super) fn narrow_requested_scope(requested: &Scope, selected: Scope) -> io::Result<Scope> {
    if selected.rules().iter().all(|d| requested.rules().contains(d)||requested.allows(d)) {
        Ok(selected)
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network_tunnel::{NetworkMode, NetworkStatus};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tokio::sync::watch;

    fn target(name: &str, port: u16) -> Destination {
        Destination {
            host: name.into(),
            port,
        }
    }
    fn binding() -> ProxyBinding {
        ProxyBinding {
            session: SessionId::new(),
            grant: RequestId::new(),
        }
    }
    fn rule(
        destination: Destination,
        application: Option<ApplicationSelector>,
        route: LocalRouteAction,
    ) -> LocalProxyRule {
        LocalProxyRule {
            destination,
            application,
            route,
        }
    }
    fn fixture(
        binding: ProxyBinding,
        scope: Scope,
        selected: LocalProxyRules,
    ) -> (PreparedSystemProxy, Arc<AtomicBool>) {
        // Test-only authority witness. Production construction requires the
        // exact approved receipt, authenticated Noise lane and worker lifecycle.
        let live = Arc::new(AtomicBool::new(true));
        let check = live.clone();
        let (stop, _) = watch::channel(false);
        let status = NetworkStatus {
            id: binding.grant,
            mode: NetworkMode::BrowserSocks5,
            targets: scope
                .rules()
                .iter()
                .map(|d| NetworkRule {
                    host: d.host.clone(),
                    port: d.port,
                })
                .collect(),
            local_port: 32123,
            path: "fixture".into(),
            active_connections: 0,
            bytes_sent: 0,
            bytes_received: 0,
            state: "active".into(),
            stop_reason: None,
            socks_username: None,
            socks_password: None,
        };
        (
            PreparedSystemProxy {
                status,
                binding,
                scope,
                rules: selected,
                live: Arc::new(move || check.load(Ordering::Acquire)),
                pac_url: "http://127.0.0.1:32123/fixture.pac".into(),
                stop,
            },
            live,
        )
    }
    fn proxy_for(
        binding: ProxyBinding,
        destinations: Vec<Destination>,
    ) -> io::Result<(PreparedSystemProxy, Arc<AtomicBool>)> {
        let scope = Scope::new(destinations)?;
        let rules = LocalProxyRules::for_grant(binding, &scope);
        Ok(fixture(binding, scope, rules))
    }

    #[test]
    fn exact_destination_and_order_default_direct() -> io::Result<()> {
        let via = binding();
        let first = target("api.fixture.invalid", 443);
        let second = target("api.fixture.invalid", 8443);
        let (proxy, _) = proxy_for(via, vec![first.clone(), second.clone()])?;
        let rules = LocalProxyRules::new(vec![
            rule(first.clone(), None, LocalRouteAction::Direct),
            rule(first.clone(), None, LocalRouteAction::Proxy { via }),
            rule(second.clone(), None, LocalRouteAction::Proxy { via }),
        ])?;
        assert_eq!(
            rules.evaluate(&first, None, &[&proxy]),
            LocalRouteDecision::Direct
        );
        assert_eq!(
            rules.evaluate(&target("API.FIXTURE.INVALID.", 8443), None, &[&proxy]),
            LocalRouteDecision::Proxy(via)
        );
        for other in [
            target("api.fixture.invalid", 80),
            target("other.fixture.invalid", 8443),
            target("127.0.0.1", 8443),
        ] {
            assert_eq!(
                rules.evaluate(&other, None, &[&proxy]),
                LocalRouteDecision::Direct
            );
        }
        let selected = rules.pac_targets(&proxy)?;
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].host, second.host);
        assert_eq!(selected[0].port, second.port);
        Ok(())
    }

    #[test]
    fn app_condition_never_guesses_identity_or_falls_through_unknown() -> io::Result<()> {
        let via = binding();
        let destination = target("service.fixture.invalid", 443);
        let (proxy, _) = proxy_for(via, vec![destination.clone()])?;
        let selector = ApplicationSelector::Macos {
            identity_sha256: [1; 32],
        };
        let expected = VerifiedApplicationIdentity(selector.clone());
        let other = VerifiedApplicationIdentity(ApplicationSelector::Macos {
            identity_sha256: [2; 32],
        });
        let diff_platform = VerifiedApplicationIdentity(ApplicationSelector::Windows {
            identity_sha256: [1; 32],
        });
        let rules = LocalProxyRules::new(vec![
            rule(
                destination.clone(),
                Some(selector),
                LocalRouteAction::Direct,
            ),
            rule(destination.clone(), None, LocalRouteAction::Proxy { via }),
        ])?;
        assert_eq!(
            rules.evaluate(&destination, None, &[&proxy]),
            LocalRouteDecision::Direct
        );
        assert_eq!(
            rules.evaluate(&destination, Some(&expected), &[&proxy]),
            LocalRouteDecision::Direct
        );
        assert_eq!(
            rules.evaluate(&destination, Some(&other), &[&proxy]),
            LocalRouteDecision::Proxy(via)
        );
        assert_eq!(
            rules.evaluate(&destination, Some(&diff_platform), &[&proxy]),
            LocalRouteDecision::Proxy(via)
        );
        assert!(matches!(rules.pac_targets(&proxy),Err(e) if e.kind()==io::ErrorKind::Unsupported));
        let only_app = LocalProxyRules::new(vec![rule(
            destination.clone(),
            Some(expected.0.clone()),
            LocalRouteAction::Proxy { via },
        )])?;
        assert_eq!(
            only_app.evaluate(&destination, None, &[&proxy]),
            LocalRouteDecision::Direct
        );
        assert_eq!(
            only_app.evaluate(&destination, Some(&expected), &[&proxy]),
            LocalRouteDecision::Proxy(via)
        );
        Ok(())
    }

    #[test]
    fn dead_expired_or_stale_grant_never_falls_through_other_grant() -> io::Result<()> {
        let via = binding();
        let other = ProxyBinding {
            session: via.session,
            grant: RequestId::new(),
        };
        let destination = target("service.fixture.invalid", 8080);
        let (proxy, live) = proxy_for(via, vec![destination.clone()])?;
        let (alternate, _) = proxy_for(other, vec![destination.clone()])?;
        let rules = LocalProxyRules::new(vec![
            rule(destination.clone(), None, LocalRouteAction::Proxy { via }),
            rule(
                destination.clone(),
                None,
                LocalRouteAction::Proxy { via: other },
            ),
        ])?;
        assert_eq!(
            rules.evaluate(&destination, None, &[&proxy, &alternate]),
            LocalRouteDecision::Proxy(via)
        );
        assert_eq!(
            rules.evaluate(&destination, None, &[&alternate]),
            LocalRouteDecision::Direct
        );
        assert_eq!(
            rules.evaluate(&destination, None, &[&proxy, &proxy]),
            LocalRouteDecision::Direct
        );
        assert!(matches!(rules.pac_targets(&proxy),Err(e) if e.kind()==io::ErrorKind::Unsupported));
        live.store(false, Ordering::Release);
        assert_eq!(
            rules.evaluate(&destination, None, &[&proxy, &alternate]),
            LocalRouteDecision::Direct
        );
        live.store(true, Ordering::Release);
        proxy.stop.send_replace(true);
        assert_eq!(
            rules.evaluate(&destination, None, &[&proxy, &alternate]),
            LocalRouteDecision::Direct
        );
        assert!(
            matches!(rules.pac_targets(&proxy),Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        );
        Ok(())
    }

    #[test]
    fn approved_but_locally_direct_service_cannot_be_reactivated_by_saved_rule() -> io::Result<()> {
        let via = binding();
        let selected = target("api.fixture.invalid", 443);
        let local_direct = target("direct.fixture.invalid", 443);
        let scope = Scope::new(vec![selected.clone(), local_direct.clone()])?;
        let immutable = LocalProxyRules::new(vec![
            rule(selected.clone(), None, LocalRouteAction::Proxy { via }),
            rule(local_direct.clone(), None, LocalRouteAction::Direct),
        ])?;
        let (proxy, _) = fixture(via, scope, immutable);
        let attempting = LocalProxyRules::new(vec![rule(
            local_direct.clone(),
            None,
            LocalRouteAction::Proxy { via },
        )])?;
        assert_eq!(
            attempting.evaluate(&local_direct, None, &[&proxy]),
            LocalRouteDecision::Direct
        );
        assert!(
            matches!(attempting.pac_targets(&proxy),Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        );
        let unknown = target("outside.fixture.invalid", 443);
        let rogue = LocalProxyRules::new(vec![rule(
            unknown.clone(),
            None,
            LocalRouteAction::Proxy { via },
        )])?;
        assert_eq!(
            rogue.evaluate(&unknown, None, &[&proxy]),
            LocalRouteDecision::Direct
        );
        assert!(
            matches!(rogue.pac_targets(&proxy),Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        );
        Ok(())
    }

    #[test]
    fn preapproval_selection_is_exact_nonempty_subset() -> io::Result<()> {
        let first = target("api.fixture.invalid", 443);
        let second = target("127.0.0.1", 8080);
        let requested = Scope::new(vec![first.clone(), second.clone()])?;
        let selection = narrow_requested_scope(&requested, Scope::new(vec![first.clone()])?)?;
        assert_eq!(selection.rules(), std::slice::from_ref(&first));
        assert!(Scope::new(vec![]).is_err());
        assert!(
            matches!(narrow_requested_scope(&requested,Scope::new(vec![target("api.fixture.invalid",8080)])?),Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        );
        assert!(Destination::new("*.fixture.invalid", 443).is_err());
        assert!(Destination::new("10.0.0.0/8", 443).is_err());
        assert!(Destination::new("api.fixture.invalid", 0).is_err());
        Ok(())
    }

    #[test]
    fn untrusted_rule_serialization_never_adopts_old_authority(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let old: LocalProxyRules = serde_json::from_str("{}")?;
        assert!(old.rules().is_empty());
        assert_eq!(
            old.evaluate(&target("service.fixture.invalid", 443), None, &[]),
            LocalRouteDecision::Direct
        );
        let via = binding();
        let destination = target("service.fixture.invalid", 443);
        let rules = LocalProxyRules::new(vec![rule(
            destination.clone(),
            None,
            LocalRouteAction::Proxy { via },
        )])?;
        let serialized = serde_json::to_string(&rules)?;
        let read: LocalProxyRules = serde_json::from_str(&serialized)?;
        assert_eq!(read, rules);
        assert_eq!(
            read.evaluate(&destination, None, &[]),
            LocalRouteDecision::Direct
        );
        assert!(
            serde_json::from_str::<LocalProxyRules>(r#"{"automatic":true,"rules":[]}"#).is_err()
        );
        assert!(LocalProxyRules::new(vec![rule(
            destination.clone(),
            Some(ApplicationSelector::Macos {
                identity_sha256: [0; 32]
            }),
            LocalRouteAction::Direct
        )])
        .is_err());
        let too_many =
            serde_json::json!({"rules":vec![rules.rules()[0].clone();MAX_LOCAL_RULES+1]});
        assert!(serde_json::from_value::<LocalProxyRules>(too_many).is_err());
        Ok(())
    }
}

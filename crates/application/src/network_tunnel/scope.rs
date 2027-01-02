//! Only the target owner can turn a proposed list of services into a session grant.
//! Store `ApprovedScope` in the current session, not in a profile or protocol frame.

use agentlink_protocol::{canonical_network_host, canonical_network_scope_host, usable_network_ip, NetworkSubnet};
use serde::{de, Deserialize, Deserializer, Serialize};
use std::{
    collections::BTreeMap,
    fmt, io,
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{sync::Semaphore, time::timeout};

const MAX_SERVICES: usize = 16;
const MAX_ANSWERS: usize = 16;
const DNS_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_DNS_WORK: usize = 4;
static DNS_SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid network service")
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "destination not approved")
}

/// Validated at both wire input and use; constructing the struct never confers access.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Destination {
    pub host: String,
    pub port: u16,
}

/// Only Scope stores rule-form destinations; the stream Destination parser above
/// continues to reject CIDRs, so no CIDR can ever reach a socket dial as a host.
pub type ServiceRule = Destination;
fn normalize_rule(rule:&ServiceRule)->io::Result<ServiceRule>{
    if rule.port==0{return Err(invalid());}
    Ok(ServiceRule{host:canonical_network_scope_host(&rule.host)?,port:rule.port})
}
fn subnet_covers(rule:&ServiceRule,destination:&Destination)->bool {
    rule.port==destination.port && NetworkSubnet::parse(&rule.host).ok().flatten().zip(destination.host.parse::<Ipv4Addr>().ok()).is_some_and(|(subnet,ip)|subnet.contains(ip))
}

impl Destination {
    pub fn new(host: impl AsRef<str>, port: u16) -> io::Result<Self> {
        if port == 0 {
            return Err(invalid());
        }
        let host = canonical_network_host(host.as_ref())?;
        Ok(Self { host, port })
    }

    fn normalized(&self) -> io::Result<Self> {
        Self::new(&self.host, self.port)
    }
}

impl<'de> Deserialize<'de> for Destination {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            host: String,
            port: u16,
        }
        let w = Wire::deserialize(d)?;
        Self::new(w.host, w.port).map_err(de::Error::custom)
    }
}

fn bounded_rules<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<ServiceRule>, D::Error> {
    struct Services;
    impl<'de> de::Visitor<'de> for Services {
        type Value = Vec<ServiceRule>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "one to {MAX_SERVICES} services")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut rules = Vec::new();
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct WireRule {host:String,port:u16}
            while let Some(rule) = seq.next_element::<WireRule>()? {
                if rules.len() == MAX_SERVICES {
                    return Err(de::Error::custom("too many services"));
                }
                rules.push(ServiceRule{host:rule.host,port:rule.port});
            }
            Ok(rules)
        }
    }
    d.deserialize_seq(Services)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Scope {
    services: Vec<ServiceRule>,
}

impl<'de> Deserialize<'de> for Scope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            #[serde(deserialize_with = "bounded_rules")]
            services: Vec<ServiceRule>,
        }
        Self::new(Wire::deserialize(d)?.services).map_err(de::Error::custom)
    }
}

impl Scope {
    pub fn new(services: Vec<ServiceRule>) -> io::Result<Self> {
        if services.is_empty() || services.len() > MAX_SERVICES {
            return Err(invalid());
        }
        let mut rules = Vec::with_capacity(services.len());
        for item in services {
            let rule = normalize_rule(&item)?;
            if rules.contains(&rule) {
                return Err(invalid());
            }
            rules.push(rule);
        }
        Ok(Self { services: rules })
    }

    pub fn rules(&self) -> &[ServiceRule] {
        &self.services
    }

    pub fn allows(&self, d: &Destination) -> bool {
        d.normalized().is_ok_and(|d| self.services.contains(&d)||self.services.iter().any(|rule|subnet_covers(rule,&d)))
    }

    /// Target only. Called after owner accepts this exact service list; abort on any invalid answer.
    pub async fn pin(&self) -> io::Result<ApprovedScope> {
        let mut entries = BTreeMap::new();
        let mut subnets=Vec::new();
        for d in &self.services {
            if let Some(subnet)=NetworkSubnet::parse(&d.host)? {
                // No DNS or discovery of subnet hosts, even during approval.
                subnets.push((subnet,d.port));
            }else{
                entries.insert(d.clone(), resolve(d).await?);
            }
        }
        Ok(ApprovedScope { entries,subnets })
    }
}

async fn resolve(d: &Destination) -> io::Result<Vec<SocketAddr>> {
    if let Ok(ip) = d.host.parse::<IpAddr>() {
        return checked_answers(d, [SocketAddr::new(ip, d.port)]);
    }
    // Absolute names: a target machine's DNS search suffix may not widen the requested service.
    let name = format!("{}.", d.host);
    let port = d.port;
    // getaddrinfo may outlive an async timeout or aborted TCP stream. Hold
    // the slot inside the blocking resolver closure until it really returns.
    let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "service resolution timed out");
    let slot = timeout(
        DNS_TIMEOUT,
        DNS_SLOTS
            .get_or_init(|| Arc::new(Semaphore::new(MAX_DNS_WORK)))
            .clone()
            .acquire_owned(),
    )
    .await
    .map_err(|_| timed_out())?
    .map_err(|_| denied())?;
    let resolver = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        (name.as_str(), port)
            .to_socket_addrs()
            .map(|answers| answers.take(MAX_ANSWERS + 1).collect::<Vec<_>>())
    });
    let answers = timeout(DNS_TIMEOUT, resolver)
        .await
        .map_err(|_| timed_out())?
        .map_err(|_| denied())??;
    checked_answers(d, answers)
}

fn checked_answers(
    d: &Destination,
    answers: impl IntoIterator<Item = SocketAddr>,
) -> io::Result<Vec<SocketAddr>> {
    let mut list = Vec::new();
    for (i, addr) in answers.into_iter().enumerate() {
        // Do not silently filter a forbidden or excessive answer then dial another.
        if i >= MAX_ANSWERS
            || addr.port() != d.port
            || !usable_network_ip(addr.ip())
            || matches!(addr,SocketAddr::V6(v6) if v6.scope_id()!=0)
        {
            return Err(denied());
        }
        // Only exact numeric services can opt into the target's loopback.
        if addr.ip().is_loopback() && d.host.parse::<IpAddr>().ok() != Some(addr.ip()) {
            return Err(denied());
        }
        if !list.contains(&addr) {
            list.push(addr);
        }
    }
    if list.is_empty() {
        return Err(denied());
    }
    Ok(list)
}

/// Live target-local grant; intentionally neither serializable nor constructable from peer inputs.
pub struct ApprovedScope {
    entries: BTreeMap<Destination, Vec<SocketAddr>>,
    subnets: Vec<(NetworkSubnet,u16)>,
}

impl ApprovedScope {
    /// Caller must connect to a returned SocketAddr, never to the name a second time.
    pub async fn resolve_allowed(&self, d: &Destination) -> io::Result<Vec<SocketAddr>> {
        let d = d.normalized()?;
        if let Some(pins)=self.entries.get(&d){
            return restrict_pins(pins,resolve(&d).await?);
        }
        // Subnet grants authorize only literal IPv4 destinations, not names,
        // alternate representations, ports, or any DNS-resolved expansion.
        let ip=d.host.parse::<Ipv4Addr>().map_err(|_|denied())?;
        if self.subnets.iter().any(|(subnet,port)|*port==d.port&&subnet.contains(ip)){
            return Ok(vec![SocketAddr::new(IpAddr::V4(ip),d.port)]);
        }
        Err(denied())
    }
}

fn restrict_pins(pins: &[SocketAddr], fresh: Vec<SocketAddr>) -> io::Result<Vec<SocketAddr>> {
    if fresh.is_empty() || !fresh.iter().all(|a| pins.contains(a)) {
        return Err(denied());
    }
    Ok(fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_services_and_wire_limits() -> Result<(), Box<dyn std::error::Error>> {
        let d = Destination::new("Map.Example.", 443)?;
        assert_eq!(d.host, "map.example");
        let s = Scope::new(vec![d.clone()])?;
        assert!(s.allows(&Destination::new("MAP.EXAMPLE", 443)?));
        assert!(!s.allows(&Destination::new("map.example", 80)?));
        assert_eq!(
            serde_json::from_str::<Scope>(&serde_json::to_string(&s)?)?,
            s
        );
        assert!(Scope::new(vec![d.clone(), d.clone()]).is_err());
        assert!(serde_json::from_str::<Scope>(
            r#"{"services":[{"host":"foo","port":80,"range":true}]}"#
        )
        .is_err());
        assert!(serde_json::from_str::<Scope>(r#"{"services":[],"default":"allow"}"#).is_err());
        assert!(serde_json::from_str::<Scope>(
            &serde_json::json!({"services":vec![d;17]}).to_string()
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn rejects_dangerous_addresses_and_ambiguous_inputs() {
        for h in [
            "*.example",
            "host/24",
            "0177.1",
            "127.1",
            "[::1]",
            "foo%30",
            "a:b",
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "::",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "fe80::1",
            "0x7f000001",
            "100.100.100.200",
            "fd00:ec2::254",
            "255.255.255.255",
            ".",
            "a..",
        ] {
            assert!(Destination::new(h, 80).is_err(), "{h}");
        }
        assert!(Destination::new("example.test", 0).is_err());
    }

    #[tokio::test]
    async fn subnet_grant_pins_no_names_and_allows_only_literal_hosts_and_exact_port() -> Result<(),Box<dyn std::error::Error>> {
        let rule=ServiceRule{host:"192.168.14.0/24".into(),port:443};
        // Rule syntax never becomes a stream destination.
        assert!(Destination::new(&rule.host,rule.port).is_err());
        assert!(serde_json::from_str::<Destination>(&serde_json::to_string(&rule)?).is_err());
        let scope=Scope::new(vec![rule])?;
        assert_eq!(serde_json::from_str::<Scope>(&serde_json::to_string(&scope)?)?,scope);
        let approved=scope.pin().await?; // no DNS or scanning for CIDR-only rules
        let allowed=Destination::new("192.168.14.42",443)?;
        assert!(scope.allows(&allowed));
        assert_eq!(approved.resolve_allowed(&allowed).await?,vec!["192.168.14.42:443".parse::<SocketAddr>()?]);
        for (host,port) in [("192.168.14.42",80),("192.168.15.42",443),("192.168.14.0",443),("192.168.14.255",443),("example.invalid",443),("127.0.0.1",443)] {
          let destination=Destination::new(host,port)?;
          assert!(!scope.allows(&destination));
          assert_eq!(approved.resolve_allowed(&destination).await.err().map(|e|e.kind()),Some(io::ErrorKind::PermissionDenied));
        }
        assert!(Scope::new(vec![ServiceRule{host:"192.168.0.0/16".into(),port:443}]).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn exact_loopback_service_not_whole_interface() -> io::Result<()> {
        let d = Destination::new("127.0.0.1", 10001)?;
        let scope = Scope::new(vec![d.clone()])?.pin().await?;
        assert_eq!(
            scope.resolve_allowed(&d).await?,
            vec![SocketAddr::from(([127, 0, 0, 1], 10001))]
        );
        for other in [
            Destination::new("127.0.0.2", 10001)?,
            Destination::new("127.0.0.1", 10002)?,
            Destination::new("unapproved.invalid", 10001)?,
        ] {
            assert_eq!(
                scope.resolve_allowed(&other).await.err().map(|e| e.kind()),
                Some(io::ErrorKind::PermissionDenied)
            );
        }
        Ok(())
    }

    #[test]
    fn dns_answers_are_all_checked_and_new_addresses_require_a_new_grant() -> io::Result<()> {
        let d = Destination::new("service.example", 443)?;
        let pin = SocketAddr::from(([192, 0, 2, 10], 443));
        let alt = SocketAddr::from(([192, 0, 2, 11], 443));
        let local = SocketAddr::from(([127, 0, 0, 1], 443));
        assert!(checked_answers(&d, [pin, local]).is_err());
        assert!(checked_answers(&d, [pin; 17]).is_err());
        assert!(restrict_pins(&[pin], vec![pin, alt]).is_err());
        assert!(restrict_pins(&[pin, alt], vec![alt]).is_ok());
        Ok(())
    }
}

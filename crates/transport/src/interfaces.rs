//! A snapshot of active addresses on this host, not a probe of any peer.
//! Call from a blocking worker. No interface name or platform handle escapes.
use if_addrs::{IfAddr, IfOperStatus};
use std::io;
use std::net::{IpAddr, Ipv4Addr};
#[derive(Clone, Copy)]
struct Entry {
    addr: IpAddr,
    p2p: bool,
    v4: Option<(Ipv4Addr, u8, Option<Ipv4Addr>)>,
}
pub struct LocalInterfaces(Vec<Entry>);
impl LocalInterfaces {
    pub fn read() -> io::Result<Self> {
        let entries = if_addrs::get_if_addrs()?
            .into_iter()
            .filter(|i| i.oper_status == IfOperStatus::Up)
            .map(|i| {
                let (addr, v4) = match i.addr {
                    IfAddr::V4(a) => (
                        IpAddr::V4(a.ip),
                        Some((a.netmask, a.prefixlen, a.broadcast)),
                    ),
                    IfAddr::V6(a) => (IpAddr::V6(a.ip), None),
                };
                Entry {
                    addr,
                    p2p: i.is_p2p,
                    v4,
                }
            })
            .collect();
        Ok(Self(entries))
    }
    pub fn bindable_ips(&self) -> impl Iterator<Item = IpAddr> + '_ {
        self.0.iter().filter(|i| !i.p2p).map(|i| i.addr)
    }
    pub fn lan_ipv4(&self) -> impl Iterator<Item = (Ipv4Addr, Ipv4Addr)> + '_ {
        self.0
            .iter()
            .filter(|i| !i.p2p)
            .filter_map(|i| match (i.addr, i.v4) {
                (IpAddr::V4(ip), Some((mask, _, _))) => Some((ip, mask)),
                _ => None,
            })
    }
    /// Include even point-to-point interfaces here: an address being ineligible
    /// for listening is not grounds to forget its network/broadcast exclusion.
    pub fn ipv4_network_edges(&self) -> Vec<IpAddr> {
        let mut edges = Vec::new();
        for i in &self.0 {
            if let (IpAddr::V4(ip), Some((mask, prefix, broadcast))) = (i.addr, i.v4) {
                if prefix <= 30 {
                    edges.push(IpAddr::V4((u32::from(ip) & u32::from(mask)).into()));
                    edges.push(IpAddr::V4((u32::from(ip) | !u32::from(mask)).into()));
                }
                if let Some(addr) = broadcast {
                    edges.push(IpAddr::V4(addr));
                }
            }
        }
        edges
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn point_to_point_is_never_a_listener_but_its_edges_remain_excluded() {
        let ip = Ipv4Addr::new(10, 1, 2, 3);
        let mask = Ipv4Addr::new(255, 255, 255, 0);
        let fixture = LocalInterfaces(vec![Entry {
            addr: IpAddr::V4(ip),
            p2p: true,
            v4: Some((mask, 24, None)),
        }]);
        assert_eq!(fixture.bindable_ips().count(), 0);
        assert_eq!(fixture.lan_ipv4().count(), 0);
        assert_eq!(
            fixture.ipv4_network_edges(),
            vec![
                IpAddr::V4(Ipv4Addr::new(10, 1, 2, 0)),
                IpAddr::V4(Ipv4Addr::new(10, 1, 2, 255))
            ]
        );
    }
}

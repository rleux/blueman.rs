//! AirDrop discovery shared by the applet's outgoing worker.
use owly_airdrop::{
    driver::{mdns::Mdns, sender::Sender},
    proto::mdns::{BrowseEvent, RECEIVER_FLAGS, SUPPORTS_DVZIP},
};
use owly_awdl::MacAddr;
use owlyd::api::{self, LinkInfo, RadioProxy};
use std::{
    collections::BTreeSet,
    io,
    net::{Ipv6Addr, SocketAddrV6},
    time::Duration,
};
const AIRDROP_PORT: u16 = 8770;
pub(in crate::daemon) struct Interface {
    pub index: u32,
    pub address: Ipv6Addr,
}

impl Interface {
    /// The interface's index and IPv6 link-local address (NET-1, NET-2).
    pub fn lookup(name: &str) -> io::Result<Self> {
        let index = nix::net::if_::if_nametoindex(name)
            .map_err(|e| io::Error::other(format!("{name}: {e}")))?;
        let address = nix::ifaddrs::getifaddrs()?
            .filter(|a| a.interface_name == name)
            .filter_map(|a| a.address?.as_sockaddr_in6().map(|s| s.ip()))
            .find(|ip| ip.segments()[0] & 0xffc0 == 0xfe80)
            .ok_or_else(|| io::Error::other(format!("{name} has no IPv6 link-local address")))?;
        Ok(Interface { index, address })
    }
}

/// The radio service lease on the active AWDL interface.
pub(in crate::daemon) struct Lease {
    radio: RadioProxy<'static>,
}

impl Lease {
    pub async fn find(iface: &str) -> Result<Lease, String> {
        let conn = api::connect(None).await.map_err(|e| e.to_string())?;
        let radio = api::radio(&conn).await.map_err(|e| e.to_string())?;
        let link = radio.link().await.map_err(|e| e.to_string())?;
        let link = LinkInfo::from_dict(&link).ok_or("the radio isn't up")?;
        if link.interface != iface {
            return Err(format!(
                "the radio is up on {}, not {iface}",
                link.interface
            ));
        }
        Ok(Lease { radio })
    }

    /// The AWDL peers the radio hears now.
    async fn peers(&self) -> Vec<MacAddr> {
        let peers = self.radio.peers().await.unwrap_or_default();
        peers
            .iter()
            .filter_map(|p| p.get("mac")?.downcast_ref::<String>().ok()?.parse().ok())
            .collect()
    }
}

pub(in crate::daemon) async fn find_receiver(
    iface: &Interface,
    sender: &Sender,
    lease: &Lease,
    to: &str,
    limit: Duration,
) -> io::Result<Listed> {
    let deadline = tokio::time::Instant::now() + limit;
    let by_mdns = browse_receiver(iface, sender, to, limit);
    let by_peers = find_peer(iface, sender, lease, to, deadline);
    tokio::pin!(by_mdns, by_peers);
    let (mut mdns_done, mut peers_failed) = (false, None);
    loop {
        tokio::select! {
            r = &mut by_mdns, if !mdns_done => match r {
                Ok(found) => return Ok(found),
                Err(e) => {
                    if e.kind() != io::ErrorKind::TimedOut {
                        eprintln!("not browsing mDNS: {e}");
                    }
                    mdns_done = true;
                }
            },
            r = &mut by_peers, if peers_failed.is_none() => match r {
                Ok(found) => return Ok(found),
                Err(e) => peers_failed = Some(e),
            },
        }
        // Both gave up: the AWDL peers' error says more about why a phone
        // wasn't found.
        if mdns_done {
            if let Some(e) = peers_failed {
                return Err(e);
            }
        }
    }
}

/// Try each AWDL peer until the selected phone responds or the deadline expires.
async fn find_peer(
    iface: &Interface,
    sender: &Sender,
    lease: &Lease,
    to: &str,
    deadline: tokio::time::Instant,
) -> io::Result<Listed> {
    let mut others = BTreeSet::new();
    let mut tried = std::collections::HashSet::new();
    let mut answered = std::collections::HashSet::new();
    while tokio::time::Instant::now() < deadline {
        for mac in lease.peers().await {
            if answered.contains(&mac) {
                continue;
            }
            if tried.insert(mac) {
                eprintln!("trying AWDL peer {mac}");
            }
            let addr = SocketAddrV6::new(mac.link_local(), AIRDROP_PORT, 0, iface.index);
            if *addr.ip() == iface.address {
                continue;
            }
            // A peer that refuses fails at once; one that's silent mustn't
            // hold up the others for long.
            let wait = deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .min(Duration::from_secs(3));
            let Ok(Ok(Some(receiver))) = tokio::time::timeout(wait, sender.discover(addr)).await
            else {
                continue;
            };
            answered.insert(mac);
            if same_name(to, &receiver.computer_name) {
                return Ok(Listed {
                    name: receiver.computer_name,
                    addr,
                    flags: RECEIVER_FLAGS | SUPPORTS_DVZIP,
                });
            }
            say_other(&mut others, to, &receiver.computer_name);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        no_peer(to, &others),
    ))
}

/// Whether `to` is this name, with a straight and a curly apostrophe alike:
/// an iPhone's name can have either, and whoever types it may use the other.
pub(super) fn same_name(to: &str, name: &str) -> bool {
    let plain = |c| if matches!(c, '‘' | '’') { '\'' } else { c };
    to.chars().map(plain).eq(name.chars().map(plain))
}

/// Says, once for each name, that a receiver answered as someone other than
/// `to`. A name that's nearly right looks the same as a phone that's asleep.
fn say_other(others: &mut BTreeSet<String>, to: &str, name: &str) {
    if others.insert(name.to_string()) {
        eprintln!("{name:?} answered, not {to:?}");
    }
}

fn no_peer(to: &str, others: &BTreeSet<String>) -> String {
    if others.is_empty() {
        "no AWDL peer answered /Discover; is the receiver unlocked, with AirDrop on?".into()
    } else {
        let names: Vec<String> = others.iter().map(|n| format!("{n:?}")).collect();
        format!("no AWDL peer answered as {to:?}; {} did", names.join(", "))
    }
}

#[derive(Clone, Debug)]
pub(in crate::daemon) struct Listed {
    pub name: String,
    pub addr: SocketAddrV6,
    pub flags: u32,
}

async fn browse_receiver(
    iface: &Interface,
    sender: &Sender,
    to: &str,
    limit: Duration,
) -> io::Result<Listed> {
    let mut browse = Mdns::new(iface.index).browse().await?;
    let deadline = tokio::time::Instant::now() + limit;
    let mut others = BTreeSet::new();
    loop {
        let event = tokio::select! {
            event = browse.events.recv() => event,
            () = tokio::time::sleep_until(deadline) => return Err(io::Error::new(io::ErrorKind::TimedOut, "no such receiver found")),
        };
        let Some(BrowseEvent::Found(found)) = event else {
            continue;
        };
        let addr = SocketAddrV6::new(found.addr, found.port, 0, iface.index);
        if *addr.ip() == iface.address {
            continue;
        }
        match sender.discover(addr).await {
            Ok(Some(receiver)) if same_name(to, &receiver.computer_name) => {
                return Ok(Listed {
                    name: receiver.computer_name,
                    addr,
                    flags: found.flags,
                })
            }
            Ok(Some(receiver)) => say_other(&mut others, to, &receiver.computer_name),
            Ok(None) => eprintln!("{} doesn't list us", found.instance),
            Err(e) => eprintln!("{}: /Discover failed: {e}", found.instance),
        }
    }
}

/// List services advertising AirDrop, and verify support with /Discover.
pub(in crate::daemon) async fn list_receivers(
    iface: &Interface,
    sender: &Sender,
) -> io::Result<Vec<Listed>> {
    let mut browse = Mdns::new(iface.index).browse().await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut tried = BTreeSet::new();
    let mut receivers = Vec::new();
    while receivers.len() < 12 {
        let Ok(Some(event)) = tokio::time::timeout_at(deadline, browse.events.recv()).await else {
            break;
        };
        let BrowseEvent::Found(found) = event else {
            continue;
        };
        let addr = SocketAddrV6::new(found.addr, found.port, 0, iface.index);
        if *addr.ip() == iface.address || !tried.insert(addr) {
            continue;
        }
        let limit = deadline.min(tokio::time::Instant::now() + Duration::from_secs(2));
        if let Ok(Ok(Some(peer))) = tokio::time::timeout_at(limit, sender.discover(addr)).await {
            receivers.push(Listed {
                name: peer.computer_name,
                addr,
                flags: found.flags,
            });
        }
    }
    if receivers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "No AirDrop receivers answered discovery",
        ));
    }
    receivers.sort_by(|a, b| (&a.name, a.addr).cmp(&(&b.name, b.addr)));
    Ok(receivers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_and_curly_apostrophes_name_the_same_receiver() {
        assert!(same_name("Jane's iPhone", "Jane's iPhone"));
        assert!(same_name("Jane's iPhone", "Jane’s iPhone"));
        assert!(same_name("Jane’s iPhone", "Jane's iPhone"));
        assert!(same_name("Jane‘s iPhone", "Jane’s iPhone"));
        assert!(!same_name("Jane's iPhone", "Janes iPhone"));
        assert!(!same_name("Jane's iPhone", "Jane's iPad"));
    }

    #[test]
    fn the_error_says_who_answered() {
        let silent = "no AWDL peer answered /Discover; is the receiver unlocked, with AirDrop on?";
        assert_eq!(no_peer("Jane", &BTreeSet::new()), silent);
        let others = BTreeSet::from(["Sam's Mac".to_string(), "Jane's iPhone".to_string()]);
        assert_eq!(
            no_peer("Jane", &others),
            r#"no AWDL peer answered as "Jane"; "Jane's iPhone", "Sam's Mac" did"#
        );
    }
}

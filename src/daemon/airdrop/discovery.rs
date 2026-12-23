//! AirDrop discovery shared by the applet's outgoing worker.
use futures_util::{stream, StreamExt};
use owly_airdrop::{
    driver::{mdns::Mdns, sender::Sender},
    proto::mdns::{BrowseEvent, RECEIVER_FLAGS, SUPPORTS_DVZIP},
};
use owly_awdl::MacAddr;
use owlyd::api::{self, LinkInfo, RadioProxy};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{Ipv6Addr, SocketAddrV6},
    time::Duration,
};
const AIRDROP_PORT: u16 = 8770;
pub(super) const APPLET_PORT: u16 = 8771;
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

/// Whether `to` is this name, with a straight and a curly apostrophe alike:
/// an iPhone's name can have either, and whoever types it may use the other.
fn same_name(to: &str, name: &str) -> bool {
    let plain = |c| if matches!(c, '‘' | '’') { '\'' } else { c };
    to.chars().map(plain).eq(name.chars().map(plain))
}

#[derive(Clone, Debug)]
pub(in crate::daemon) struct Listed {
    pub name: String,
    pub addr: SocketAddrV6,
    pub flags: u32,
}

pub(super) fn matches_device(names: &[String], receiver: &str) -> bool {
    names.iter().any(|name| {
        same_name(name, receiver)
            || name
                .strip_suffix(" BLE")
                .is_some_and(|name| same_name(name, receiver))
    })
}

const BROWSE_LIMIT: usize = 12;

/// Combine mDNS with direct discovery, keeping mDNS transfer flags when both succeed.
pub(in crate::daemon) async fn list_receivers(
    iface: &Interface,
    sender: &Sender,
    interface: &str,
    names: &[String],
) -> io::Result<Vec<Listed>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let direct = async {
        let Ok(Ok(lease)) = tokio::time::timeout_at(deadline, Lease::find(interface)).await else {
            return BTreeMap::new();
        };
        probe_receivers(iface, sender, &lease, names, deadline).await
    };
    let (mdns, mut receivers) =
        tokio::join!(browse_receivers(iface, sender, names, deadline), direct);
    match mdns {
        Ok(peers) => receivers.extend(peers.into_iter().map(|peer| (peer.addr, peer))),
        Err(error) if receivers.is_empty() => return Err(error),
        Err(_) => {}
    }
    if receivers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "The selected device did not answer AirDrop discovery under its Bluetooth name",
        ));
    }
    let mut receivers: Vec<_> = receivers.into_values().collect();
    receivers.sort_by(|a, b| (&a.name, a.addr).cmp(&(&b.name, b.addr)));
    receivers.truncate(BROWSE_LIMIT);
    Ok(receivers)
}

async fn probe_receivers(
    iface: &Interface,
    sender: &Sender,
    lease: &Lease,
    names: &[String],
    deadline: tokio::time::Instant,
) -> BTreeMap<SocketAddrV6, Listed> {
    let mut receivers = BTreeMap::new();
    while receivers.len() < BROWSE_LIMIT && tokio::time::Instant::now() < deadline {
        let Ok(peers) = tokio::time::timeout_at(deadline, lease.peers()).await else {
            break;
        };
        let targets = peers
            .into_iter()
            .map(|mac| mac.link_local())
            .filter(|ip| *ip != iface.address)
            .flat_map(|ip| {
                [APPLET_PORT, AIRDROP_PORT].map(|port| SocketAddrV6::new(ip, port, 0, iface.index))
            })
            .filter(|addr| !receivers.contains_key(addr))
            .collect::<BTreeSet<_>>();
        let mut probes = stream::iter(targets)
            .map(|addr| async move {
                verify_receiver(sender, addr, fallback_flags(addr.port()), deadline).await
            })
            .buffer_unordered(8);
        while let Some(peer) = probes.next().await {
            if let Some(peer) = peer.filter(|peer| matches_device(names, &peer.name)) {
                receivers.insert(peer.addr, peer);
                if receivers.len() == BROWSE_LIMIT {
                    return receivers;
                }
            }
        }
        tokio::time::sleep_until(
            deadline.min(tokio::time::Instant::now() + Duration::from_millis(500)),
        )
        .await;
    }
    receivers
}

fn fallback_flags(port: u16) -> u32 {
    if port == APPLET_PORT {
        RECEIVER_FLAGS
    } else {
        RECEIVER_FLAGS | SUPPORTS_DVZIP
    }
}

async fn verify_receiver(
    sender: &Sender,
    addr: SocketAddrV6,
    flags: u32,
    deadline: tokio::time::Instant,
) -> Option<Listed> {
    let limit = deadline.min(tokio::time::Instant::now() + Duration::from_secs(2));
    let peer = tokio::time::timeout_at(limit, sender.discover(addr))
        .await
        .ok()?
        .ok()??;
    Some(Listed {
        name: peer.computer_name,
        addr,
        flags,
    })
}

async fn browse_receivers(
    iface: &Interface,
    sender: &Sender,
    names: &[String],
    deadline: tokio::time::Instant,
) -> io::Result<Vec<Listed>> {
    let mut browse = Mdns::new(iface.index).browse().await?;
    let mut tried = BTreeSet::new();
    let mut receivers = Vec::new();
    while receivers.len() < BROWSE_LIMIT {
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
        if let Some(peer) = verify_receiver(sender, addr, found.flags, deadline)
            .await
            .filter(|peer| matches_device(names, &peer.name))
        {
            receivers.push(peer);
        }
    }
    Ok(receivers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_discovery_verifies_a_linux_receiver_without_mdns() {
        use owly_airdrop::{
            driver::{
                receiver::{Options, Receiver},
                tls::Identity,
            },
            proto::{receiver, sender},
        };

        let _ = rustls::crypto::ring::default_provider().install_default();
        let identity = Identity::generate().unwrap();
        let mut config = receiver::Config::new("Other Linux laptop");
        config.model_name = "Linux".into();
        let (receiver, _events) = Receiver::bind(
            "[::1]:0".parse().unwrap(),
            &identity,
            Options::new(config, std::env::temp_dir()),
        )
        .await
        .unwrap();
        let address = receiver.local_addr().unwrap();
        let task = tokio::spawn(receiver.run());
        let sender = Sender::new(sender::Config::new("ThinkPad", "test")).unwrap();
        let found = verify_receiver(
            &sender,
            address,
            fallback_flags(APPLET_PORT),
            tokio::time::Instant::now() + Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(found.name, "Other Linux laptop");
        assert_eq!(found.addr, address);
        assert_eq!(found.flags, RECEIVER_FLAGS);
        task.abort();
    }

    #[tokio::test]
    async fn a_wrong_bluetooth_pin_rejects_the_transfer_connection() {
        use owly_airdrop::{
            driver::{
                receiver::{Options, Receiver, ReceiverEvent},
                sender::Payload,
                tls::{fingerprint, Identity},
            },
            proto::{receiver, sender},
        };

        let _ = rustls::crypto::ring::default_provider().install_default();
        let identity = Identity::generate().unwrap();
        let (receiver, mut events) = Receiver::bind(
            "[::1]:0".parse().unwrap(),
            &identity,
            Options::new(receiver::Config::new("Paired Linux"), std::env::temp_dir()),
        )
        .await
        .unwrap();
        let address = receiver.local_addr().unwrap();
        let task = tokio::spawn(receiver.run());

        let pin = fingerprint(&identity.cert);
        let config = sender::Config::new("ThinkPad", "test");
        let sender = Sender::new(config.clone()).unwrap().with_receiver_pin(pin);

        let mut wrong_pin = pin;
        wrong_pin[0] ^= 1;
        let wrong = Sender::new(config).unwrap().with_receiver_pin(wrong_pin);
        let error = wrong
            .send(
                address,
                &Payload::Urls(vec!["https://example.com".into()]),
                RECEIVER_FLAGS,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            events.try_recv().is_err(),
            "a mismatched certificate reached the receiver"
        );
        let payload = Payload::Urls(vec!["https://example.com".into()]);
        let (outcome, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                sender.send(address, &payload, RECEIVER_FLAGS, None),
                async {
                    let Some(ReceiverEvent::Request(request)) = events.recv().await else {
                        panic!("the pinned connection did not reach the receiver");
                    };
                    request.decline();
                },
            )
        })
        .await
        .unwrap();
        assert_eq!(outcome.unwrap(), sender::Outcome::Declined);
        task.abort();
    }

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
    fn temporary_ble_name_matches_airdrop_name() {
        let names = ["ThinkPad_P16s BLE".into()];
        assert!(matches_device(&names, "ThinkPad_P16s"));
        assert!(matches_device(&names, "ThinkPad_P16s BLE"));
        assert!(!matches_device(&names, "ThinkPad_P16s 2"));
    }
}

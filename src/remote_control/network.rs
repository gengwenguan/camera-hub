use ipnet::IpNet;
use std::net::IpAddr;

pub(super) fn trusted(peer: IpAddr, configured: &[IpNet]) -> bool {
    let peer = peer.to_canonical();
    peer.is_loopback() || configured.iter().any(|net| net.contains(&peer)) || on_link(peer)
}

fn same_lan(peer: IpAddr, local: IpAddr, mask: IpAddr) -> bool {
    match (peer, local) {
        (IpAddr::V4(peer), IpAddr::V4(local)) if peer.is_private() && local.is_private() => {}
        (IpAddr::V6(_), IpAddr::V6(local))
            if local.is_unique_local()
                || local.is_unicast_link_local()
                || local.segments()[0] & 0xe000 == 0x2000 => {}
        _ => return false,
    }
    IpNet::with_netmask(local, mask).is_ok_and(|net| {
        // A public IPv6 LAN normally uses a /64. A wider routed prefix is not
        // evidence the peer is on this link.
        net.prefix_len() >= if local.is_ipv4() { 8 } else { 64 } && net.contains(&peer)
    })
}

#[cfg(unix)]
fn on_link(peer: IpAddr) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};

    unsafe fn address(ptr: *const libc::sockaddr) -> Option<IpAddr> {
        // SAFETY: getifaddrs supplies a socket address of the stated family.
        unsafe {
            match ptr.as_ref()?.sa_family as libc::c_int {
                libc::AF_INET => Some(
                    Ipv4Addr::from(
                        (*ptr.cast::<libc::sockaddr_in>())
                            .sin_addr
                            .s_addr
                            .to_ne_bytes(),
                    )
                    .into(),
                ),
                libc::AF_INET6 => Some(
                    Ipv6Addr::from((*ptr.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr).into(),
                ),
                _ => None,
            }
        }
    }

    let mut head = std::ptr::null_mut();
    // SAFETY: walk the OS-owned list before freeing it with freeifaddrs.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return false;
        }
        let mut current = head;
        let mut matched = false;
        while let Some(interface) = current.as_ref() {
            current = interface.ifa_next;
            if interface.ifa_flags & libc::IFF_UP as u32 == 0
                || interface.ifa_flags & (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) as u32 != 0
            {
                continue;
            }
            if let (Some(local), Some(mask)) =
                (address(interface.ifa_addr), address(interface.ifa_netmask))
                && same_lan(peer, local, mask)
            {
                matched = true;
                break;
            }
        }
        libc::freeifaddrs(head);
        matched
    }
}

#[cfg(not(unix))]
fn on_link(_: IpAddr) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_subnet_comparison_uses_the_interface_mask() {
        let same = |peer: &str, local: &str, mask: &str| {
            same_lan(
                peer.parse().unwrap(),
                local.parse().unwrap(),
                mask.parse().unwrap(),
            )
        };
        assert!(same("192.168.40.83", "192.168.40.31", "255.255.255.128"));
        assert!(!same("192.168.40.190", "192.168.40.31", "255.255.255.128"));
        assert!(same(
            "2001:db8:1:2::83",
            "2001:db8:1:2::31",
            "ffff:ffff:ffff:ffff::"
        ));
        assert!(!same(
            "2001:db8:1:3::83",
            "2001:db8:1:2::31",
            "ffff:ffff:ffff:ffff::"
        ));
        assert!(!same(
            "2001:db8:1:3::83",
            "2001:db8:1:2::31",
            "ffff:ffff:ffff:ff00::"
        ));
    }

    #[test]
    fn trusted_handles_loopback_and_explicit_vpn_cidrs() {
        let vpn = [
            "100.72.5.0/24".parse().unwrap(),
            "fd01::abcd:0/112".parse().unwrap(),
        ];
        assert!(trusted("::ffff:127.0.0.1".parse().unwrap(), &[]));
        assert!(trusted("::ffff:100.72.5.3".parse().unwrap(), &vpn));
        assert!(trusted("fd01::abcd:12".parse().unwrap(), &vpn));
        assert!(!trusted("100.72.6.3".parse().unwrap(), &vpn));
    }
}

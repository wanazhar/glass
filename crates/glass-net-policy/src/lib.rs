use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_ipv4(ip),
        IpAddr::V6(ip) => is_public_ipv6(ip),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || octets[0] == 0
        || is_cgnat(octets)
        || is_ipv4_protocol_or_transition(octets)
        || is_ipv4_benchmarking(octets)
        || octets[0] >= 240)
}

fn is_cgnat(octets: [u8; 4]) -> bool {
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

fn is_ipv4_protocol_or_transition(octets: [u8; 4]) -> bool {
    (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
}

fn is_ipv4_benchmarking(octets: [u8; 4]) -> bool {
    octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        || ip.is_multicast()
    {
        return false;
    }

    if let Some(ipv4) = ip.to_ipv4() {
        return is_public_ipv4(ipv4);
    }

    let segments = ip.segments();
    let octets = ip.octets();

    if is_ipv4_translated(segments) || is_nat64(segments) {
        return is_public_ipv4(embedded_ipv4(octets));
    }

    if is_ipv6_reserved_or_transition(segments) {
        return false;
    }

    (octets[0] & 0xe0) == 0x20
}

fn embedded_ipv4(octets: [u8; 16]) -> Ipv4Addr {
    Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15])
}

fn is_ipv4_translated(segments: [u16; 8]) -> bool {
    segments[..4] == [0, 0, 0, 0] && segments[4] == 0xffff && segments[5] == 0
}

fn is_nat64(segments: [u16; 8]) -> bool {
    segments[..6] == [0x0064, 0xff9b, 0, 0, 0, 0]
}

fn is_ipv6_reserved_or_transition(segments: [u16; 8]) -> bool {
    (segments[0] == 0x2001 && (segments[1] & 0xfe00) == 0)
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        || segments[0] == 0x2002
        || (segments[0] == 0x3fff && (segments[1] & 0xf000) == 0)
        || segments[0] == 0x5f00
}

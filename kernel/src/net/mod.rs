//! Networking: sockets of every family, and the TCP/IP stack.
//!
//! `iface.rs` (interfaces, Ethernet, ARP, routing, the network thread),
//! `ip.rs` (IPv4, ICMP), `ip6.rs` (IPv6), `tcp.rs`, `udp.rs`, `dhcp.rs`; `inet.rs` and
//! `netlink.rs` are the socket faces of AF_INET and AF_NETLINK; `unix.rs`
//! is AF_UNIX.

pub mod dhcp;
pub mod iface;
pub mod inet;
pub mod ip;
pub mod ip6;
pub mod isolated;
pub mod netlink;
pub mod socket;
pub mod tcp;
pub mod udp;
pub mod unix;

use crate::abi::{Errno, KResult};
use alloc::sync::Arc;
use socket::*;

/// An AF_INET or (`v6`) AF_INET6 socket.
pub fn inet_socket(v6: bool, ty: u32, protocol: u32) -> KResult<Arc<dyn Socket>> {
    let icmp = if v6 { ip6::PROTO_ICMPV6 as u32 } else { 1 };
    match (ty, protocol) {
        (SOCK_STREAM, 0 | 6) => Ok(inet::TcpSocket::new(v6)),
        (SOCK_DGRAM, 0 | 17) => Ok(udp::UdpSocket::new(v6)),
        (SOCK_DGRAM, p) if p == icmp => Ok(ip::IcmpSocket::new(v6, false)),
        (SOCK_RAW, p) if p == icmp => Ok(ip::IcmpSocket::new(v6, true)),
        (SOCK_STREAM | SOCK_DGRAM | SOCK_RAW, _) => Err(Errno::EPROTONOSUPPORT),
        _ => Err(Errno::ESOCKTNOSUPPORT),
    }
}

/// An AF_NETLINK socket.
pub fn netlink_socket(ty: u32, protocol: u32) -> KResult<Arc<dyn Socket>> {
    netlink::new_socket(ty, protocol)
}

/// Brings networking up: `lo`, the cards the drivers found, DHCP.
pub fn init() {
    crate::drivers::virtio_net::init();
    crate::drivers::e1000::init();
    crate::drivers::realtek::init();
    iface::init();
}

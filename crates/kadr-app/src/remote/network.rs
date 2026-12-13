use std::{
    collections::BTreeMap,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
};

/// A usable interface and its unscoped LAN addresses. The stable preference key is its OS name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkInterface {
    pub key: String,
    pub name: String,
    pub addresses: Vec<IpAddr>,
    pub preferred_address: IpAddr,
}

/// Lists active interfaces. Explicit selection can include VPNs and bridges.
/// IPv6 link-local addresses require zone identifiers that browsers do not reliably accept.
pub fn interfaces() -> io::Result<Vec<NetworkInterface>> {
    let hints = route_hints();
    Ok(interface_addresses()?
        .into_iter()
        .map(|(name, mut addresses)| {
            addresses.sort_by_key(|address| {
                (address_rank(*address), !hints.contains(address), *address)
            });
            addresses.dedup();
            NetworkInterface {
                key: name.clone(),
                name,
                preferred_address: addresses[0],
                addresses,
            }
        })
        .collect())
}

/// Recommends a physical Wi-Fi or Ethernet interface. A physical default-route interface
/// wins when available. VPNs, bridges, and link-local-only interfaces require explicit selection.
pub fn recommended_interface(interfaces: &[NetworkInterface]) -> Option<&NetworkInterface> {
    let hints = route_hints();
    interfaces
        .iter()
        .filter(|interface| {
            physical(&interface.key) && address_rank(interface.preferred_address) < 2
        })
        .min_by_key(|interface| {
            (
                !interface.addresses.iter().any(|ip| hints.contains(ip)),
                address_rank(interface.preferred_address),
                &interface.key,
            )
        })
}

pub(crate) fn interface_key(address: IpAddr) -> io::Result<Option<String>> {
    Ok(interface_addresses()?
        .iter()
        .find(|(_, addresses)| addresses.contains(&address))
        .map(|(name, _)| name.clone()))
}

pub(crate) fn usable(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            !address.is_unspecified()
                && !address.is_loopback()
                && !address.is_multicast()
                && !address.is_broadcast()
                && (1..224).contains(&address.octets()[0])
        }
        IpAddr::V6(address) => {
            matches!(address.segments()[0], 0x2000..=0x3fff | 0xfc00..=0xfdff)
        }
    }
}

fn address_rank(address: IpAddr) -> u8 {
    match address {
        IpAddr::V4(address) if address.is_link_local() => 2,
        IpAddr::V4(_) => 0,
        IpAddr::V6(_) => 1,
    }
}

fn route_hints() -> Vec<IpAddr> {
    // UDP connect performs a local route lookup. No datagrams are sent.
    [
        (
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            SocketAddr::from(([1, 1, 1, 1], 443)),
        ),
        (
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
            SocketAddr::from(([0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111], 443)),
        ),
    ]
    .into_iter()
    .filter_map(|(bind, target)| {
        let socket = UdpSocket::bind(bind).ok()?;
        socket.connect(target).ok()?;
        Some(socket.local_addr().ok()?.ip())
    })
    .collect()
}

#[cfg(target_os = "linux")]
fn physical(name: &str) -> bool {
    // Kernel network devices backed by a bus or hardware have a device link in sysfs.
    let directory = std::path::Path::new("/sys/class/net");
    if directory.join(name).exists() {
        return directory.join(name).join("device").exists();
    }
    // Interface names can still identify familiar hardware when sysfs is unavailable.
    ["eth", "eno", "ens", "enp", "enx", "wl"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

#[cfg(target_os = "macos")]
fn physical(name: &str) -> bool {
    name.strip_prefix("en")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn physical(_name: &str) -> bool {
    false
}

#[cfg(unix)]
fn interface_addresses() -> io::Result<BTreeMap<String, Vec<IpAddr>>> {
    use std::{ffi::CStr, ptr};

    struct IfAddrs(*mut libc::ifaddrs);

    impl Drop for IfAddrs {
        fn drop(&mut self) {
            // SAFETY: this pointer was returned by getifaddrs and is owned by this guard.
            unsafe { libc::freeifaddrs(self.0) };
        }
    }

    let mut head = ptr::null_mut();
    // SAFETY: head is a valid out parameter; on success libc owns each entry until freeifaddrs.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let guard = IfAddrs(head);
    let mut cursor = guard.0;
    let mut result = BTreeMap::<String, Vec<IpAddr>>::new();
    let required = (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_uint;
    while !cursor.is_null() {
        // SAFETY: cursor is a nonnull entry in the live getifaddrs list.
        let entry = unsafe { &*cursor };
        cursor = entry.ifa_next;
        if entry.ifa_flags & required != required || entry.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: a nonnull address is a valid sockaddr, specialized by sa_family.
        let address = unsafe {
            match i32::from((*entry.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let inet = &*entry.ifa_addr.cast::<libc::sockaddr_in>();
                    IpAddr::from(inet.sin_addr.s_addr.to_ne_bytes())
                }
                libc::AF_INET6 => {
                    let inet = &*entry.ifa_addr.cast::<libc::sockaddr_in6>();
                    if inet.sin6_scope_id != 0 {
                        continue;
                    }
                    IpAddr::from(inet.sin6_addr.s6_addr)
                }
                _ => continue,
            }
        };
        if !usable(address) || entry.ifa_name.is_null() {
            continue;
        }
        // SAFETY: libc supplies a nul-terminated name owned by the live list.
        if let Ok(name) = unsafe { CStr::from_ptr(entry.ifa_name) }.to_str() {
            result.entry(name.to_owned()).or_default().push(address);
        }
    }
    Ok(result)
}

#[cfg(not(unix))]
fn interface_addresses() -> io::Result<BTreeMap<String, Vec<IpAddr>>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "remote interface enumeration is unavailable on this platform",
    ))
}

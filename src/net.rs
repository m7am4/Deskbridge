// Facts about this computer's network.
use std::net::Ipv4Addr;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::NetworkListManager::*;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Com::*;
use windows::core::Result;

#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    pub name: String,
    pub guid: String,
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub has_router: bool,
}

pub fn broadcast(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    if prefix == 0 || prefix > 30 {
        return None;
    }
    Some(Ipv4Addr::from(u32::from(ip) | (u32::MAX >> prefix)))
}

pub fn same_network(a: &Adapter, ip: Ipv4Addr) -> bool {
    if a.prefix == 0 || a.prefix > 32 {
        return false;
    }
    let mask = u32::MAX << (32 - a.prefix as u32);
    u32::from(a.ip) & mask == u32::from(ip) & mask
}

pub fn adapters() -> Vec<Adapter> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    let mut found = Vec::new();
    for _ in 0..4 {
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let code = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(first), &mut size) };
        if code == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if code != NO_ERROR.0 {
            break;
        }
        let mut next = first as *const IP_ADAPTER_ADDRESSES_LH;
        while let Some(a) = unsafe { next.as_ref() } {
            next = a.Next;
            if a.OperStatus != IfOperStatusUp || a.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
                continue;
            }
            let mut unicast = a.FirstUnicastAddress as *const IP_ADAPTER_UNICAST_ADDRESS_LH;
            while let Some(u) = unsafe { unicast.as_ref() } {
                unicast = u.Next;
                let Some(sock) = (unsafe { (u.Address.lpSockaddr as *const SOCKADDR_IN).as_ref() }) else { continue };
                if sock.sin_family != AF_INET {
                    continue;
                }
                found.push(Adapter {
                    name: unsafe { a.FriendlyName.to_string() }.unwrap_or_default(),
                    guid: unsafe { a.AdapterName.to_string() }.unwrap_or_default(),
                    ip: Ipv4Addr::from(u32::from_be(unsafe { sock.sin_addr.S_un.S_addr })),
                    prefix: u.OnLinkPrefixLength,
                    has_router: !a.FirstGatewayAddress.is_null(),
                });
            }
        }
        break;
    }
    found
}

// The adapters that lead to a real network. Virtual ones have no router.
pub fn real_adapters() -> Vec<Adapter> {
    let all = adapters();
    let routed: Vec<_> = all.iter().filter(|a| a.has_router).cloned().collect();
    if routed.is_empty() { all } else { routed }
}

pub fn computer_name() -> String {
    crate::clean_name(&std::env::var("COMPUTERNAME").unwrap_or_default())
}

// Answers even when a firewall blocks everything else, but only on the same network.
pub fn arp_answers(ip: Ipv4Addr) -> bool {
    let (mut mac, mut len) = ([0u8; 8], 6u32);
    unsafe { SendARP(u32::from(ip).to_be(), 0, mac.as_mut_ptr() as *mut _, &mut len) == NO_ERROR.0 && len > 0 }
}

pub fn ping_answers(ip: Ipv4Addr) -> bool {
    unsafe {
        let Ok(handle) = IcmpCreateFile() else { return false };
        let data = [0u8; 8];
        let mut reply = [0u64; 32];
        let n = IcmpSendEcho(handle, u32::from(ip).to_be(), data.as_ptr() as *const _, 8, None, reply.as_mut_ptr() as *mut _, 256, 1000);
        let ok = n > 0 && (*(reply.as_ptr() as *const ICMP_ECHO_REPLY)).Status == 0;
        let _ = IcmpCloseHandle(handle);
        ok
    }
}

pub struct Com;
impl Com {
    pub fn start() -> Com {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        Com
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Category {
    Public,
    Private,
    Domain,
}

// Windows' own Public / Private label for the networks we really use.
fn windows_networks() -> Result<Vec<INetwork>> {
    let guids: Vec<String> = real_adapters().into_iter().map(|a| a.guid.to_uppercase()).collect();
    let mut found = Vec::new();
    unsafe {
        let manager: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
        let list = manager.GetNetworkConnections()?;
        loop {
            let (mut item, mut n) = ([None], 0u32);
            if list.Next(&mut item, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(c) = item[0].take() else { break };
            if guids.contains(&format!("{{{:?}}}", c.GetAdapterId()?).to_uppercase()) {
                found.push(c.GetNetwork()?);
            }
        }
    }
    Ok(found)
}

pub fn networks() -> Vec<(String, Category)> {
    let Ok(list) = windows_networks() else { return vec![] };
    list.iter()
        .filter_map(|n| unsafe {
            let category = match n.GetCategory().ok()? {
                NLM_NETWORK_CATEGORY_PUBLIC => Category::Public,
                NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED => Category::Domain,
                _ => Category::Private,
            };
            Some((String::from_utf16_lossy(&n.GetName().ok()?), category))
        })
        .collect()
}

// Needs administrator rights, so only the elevated helper calls it.
pub fn make_private() -> Result<()> {
    for n in windows_networks()? {
        unsafe {
            if n.GetCategory()? == NLM_NETWORK_CATEGORY_PUBLIC {
                n.SetCategory(NLM_NETWORK_CATEGORY_PRIVATE)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_addresses() {
        assert_eq!(broadcast(Ipv4Addr::new(192, 168, 8, 14), 24), Some(Ipv4Addr::new(192, 168, 8, 255)));
        assert_eq!(broadcast(Ipv4Addr::new(172, 29, 240, 1), 20), Some(Ipv4Addr::new(172, 29, 255, 255)));
        assert_eq!(broadcast(Ipv4Addr::new(10, 0, 0, 1), 32), None);
    }
}

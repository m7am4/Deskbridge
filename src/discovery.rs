// Small "I am here" messages on the local network. They hold only the computer's name, id and port.
use crate::{DISCOVERY_PORT, DeviceId, clean_name, net};
use std::net::{Ipv4Addr, UdpSocket};

const MAGIC: &[u8; 5] = b"DKBD\x01";
const ASKING: u8 = 1;
const SHOWING_CODE: u8 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Hello {
    pub id: DeviceId,
    pub port: u16,
    pub name: String,
    pub asking: bool,
    pub showing_code: bool,
}

impl Hello {
    pub fn encode(&self) -> Vec<u8> {
        let flags = if self.asking { ASKING } else { 0 } | if self.showing_code { SHOWING_CODE } else { 0 };
        let mut out = MAGIC.to_vec();
        out.push(flags);
        out.extend_from_slice(&self.id);
        out.extend_from_slice(&self.port.to_be_bytes());
        out.extend_from_slice(self.name.as_bytes());
        out
    }

    pub fn decode(data: &[u8]) -> Option<Hello> {
        let rest = data.strip_prefix(MAGIC.as_slice())?;
        if rest.len() < 19 || rest.len() > 19 + 160 {
            return None;
        }
        Some(Hello {
            asking: rest[0] & ASKING != 0,
            showing_code: rest[0] & SHOWING_CODE != 0,
            id: rest[1..17].try_into().ok()?,
            port: u16::from_be_bytes([rest[17], rest[18]]),
            name: clean_name(&String::from_utf8_lossy(&rest[19..])),
        })
    }
}

// Sends on every adapter by its own address. A plain 255.255.255.255 broadcast can leave
// through a VirtualBox or Hyper-V adapter only, and then the other computer never hears it.
pub fn shout(socket: &UdpSocket, hello: &Hello) {
    let data = hello.encode();
    let mut targets: Vec<Ipv4Addr> = net::adapters().iter().filter_map(|a| net::broadcast(a.ip, a.prefix)).collect();
    targets.sort();
    targets.dedup();
    for t in targets {
        let _ = socket.send_to(&data, (t, DISCOVERY_PORT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_round_trip_and_junk() {
        let h = Hello { id: [7; 16], port: 47811, name: "Laptop ü".into(), asking: true, showing_code: false };
        assert_eq!(Hello::decode(&h.encode()), Some(h.clone()));
        assert_eq!(Hello::decode(b"junk"), None);
        assert_eq!(Hello::decode(&h.encode()[..12]), None);
        assert_eq!(Hello::decode(&[h.encode(), vec![b'x'; 500]].concat()), None);
    }
}

pub mod audio;
pub mod clipboard;
pub mod control;
pub mod diagnose;
pub mod discovery;
pub mod engine;
pub mod files;
pub mod firewall;
pub mod input;
pub mod net;
pub mod secure;
pub mod share;
pub mod sound;
pub mod store;
pub mod wire;

pub const APP_NAME: &str = "Deskbridge";
pub const DISCOVERY_PORT: u16 = 47810;
// The first free one is used. Normally that is always 47811.
pub const TCP_PORTS: [u16; 3] = [47811, 47812, 47813];

pub type DeviceId = [u8; 16];

// Names come from the network, so keep them short and free of control characters.
pub fn clean_name(raw: &str) -> String {
    let name: String = raw.chars().filter(|c| !c.is_control()).take(40).collect();
    let name = name.trim().to_string();
    if name.is_empty() { "Unnamed computer".into() } else { name }
}

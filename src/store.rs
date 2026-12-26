// Settings on disk. The private key is locked to this Windows account (DPAPI).
use crate::control::Side;
use crate::{DeviceId, clean_name, secure};
use sha2::{Digest, Sha256};
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::{fs, io};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::*;
use windows::core::w;
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub key: [u8; 32],
    pub name: String,
    pub addr: Option<SocketAddrV4>,
}

impl Peer {
    pub fn id(&self) -> DeviceId {
        device_id(&self.key)
    }
}

// The small choices made in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub share_clipboard: bool,
    pub tray_tip_shown: bool,
    pub hear: bool,
}

pub struct Store {
    dir: PathBuf,
    pub keys: secure::Keys,
    pub peer: Option<Peer>,
    pub firewall_asked: bool,
    // Where the other computer stands, and how often that was changed (the newest choice wins).
    pub layout_rev: u32,
    pub side: Side,
    pub settings: Settings,
    // Speakers that Deskbridge muted. Kept on disk, so they come back even after a crash.
    pub hushed: Option<String>,
}

pub fn device_id(key: &[u8; 32]) -> DeviceId {
    Sha256::digest(key)[..16].try_into().unwrap()
}

pub fn default_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(crate::APP_NAME)
}

impl Store {
    pub fn open(dir: &Path) -> io::Result<Store> {
        fs::create_dir_all(dir)?;
        let path = dir.join("settings.txt");
        match fs::read_to_string(&path) {
            Ok(text) => {
                if let Some(store) = parse(dir, &text) {
                    return Ok(store);
                }
                // Unreadable (damaged, or copied from another PC): keep it aside and start fresh.
                let _ = fs::rename(&path, dir.join("settings.damaged.txt"));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let store = Store { dir: dir.into(), keys: secure::new_keys(), peer: None, firewall_asked: false, layout_rev: 0, side: Side::Right, settings: Settings { share_clipboard: true, tray_tip_shown: false, hear: false }, hushed: None };
        store.save()?;
        Ok(store)
    }

    pub fn save(&self) -> io::Result<()> {
        let sealed = protect(&self.keys.private)?;
        let mut text = format!(
            "version=1\nprivate={}\npublic={}\nfirewall_asked={}\nlayout_rev={}\nside={}\nshare_clipboard={}\ntray_tip_shown={}\nhear={}\n",
            hex(&sealed), hex(&self.keys.public), self.firewall_asked as u8, self.layout_rev, self.side.code(),
            self.settings.share_clipboard as u8, self.settings.tray_tip_shown as u8, self.settings.hear as u8
        );
        if let Some(id) = &self.hushed {
            text += &format!("hushed={id}\n");
        }
        if let Some(p) = &self.peer {
            text += &format!("peer_key={}\npeer_name={}\n", hex(&p.key), clean_name(&p.name));
            if let Some(a) = p.addr {
                text += &format!("peer_addr={a}\n");
            }
        }
        // Write a new file first, so a power cut cannot leave half a file.
        let temp = self.dir.join("settings.new");
        fs::write(&temp, text)?;
        fs::rename(&temp, self.dir.join("settings.txt"))
    }
}

fn parse(dir: &Path, text: &str) -> Option<Store> {
    let get = |key: &str| text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v));
    let private = unprotect(&unhex(get("private")?)?).ok().filter(|k| k.len() == 32)?;
    let peer = get("peer_key").and_then(unhex).and_then(|k| k.try_into().ok()).map(|key| Peer {
        key,
        name: clean_name(get("peer_name").unwrap_or("")),
        addr: get("peer_addr").and_then(|a| a.parse().ok()),
    });
    Some(Store {
        dir: dir.into(),
        keys: secure::Keys { private, public: unhex(get("public")?)?.try_into().ok()? },
        peer,
        firewall_asked: get("firewall_asked") == Some("1"),
        layout_rev: get("layout_rev").and_then(|v| v.parse().ok()).unwrap_or(0),
        side: get("side").and_then(|v| v.parse().ok()).and_then(Side::from_code).unwrap_or(Side::Right),
        settings: Settings { share_clipboard: get("share_clipboard") != Some("0"), tray_tip_shown: get("tray_tip_shown") == Some("1"), hear: get("hear") == Some("1") },
        hushed: get("hushed").map(String::from),
    })
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let t = text.trim().as_bytes();
    if t.len() % 2 != 0 {
        return None;
    }
    t.chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect()
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

unsafe fn take_blob(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let slice = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = slice.to_vec();
        zeroize::Zeroize::zeroize(slice);
        LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        copy
    }
}

fn protect(secret: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&blob(secret), w!("Deskbridge"), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            .map_err(io::Error::other)?;
        Ok(take_blob(out))
    }
}

fn unprotect(sealed: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&blob(sealed), None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            .map_err(io::Error::other)?;
        Ok(Zeroizing::new(take_blob(out)))
    }
}

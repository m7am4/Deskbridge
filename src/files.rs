// File lists and the small question-and-answer language used on the extra connections.
use crate::secure::Link;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const DATA: u8 = 1;
const END: u8 = 2;
const FAIL: u8 = 3;
const ASK_BLOB: u8 = 1;
const ASK_LIST: u8 = 2;
const ASK_FILE: u8 = 3;

const PIECE: usize = 60 * 1024;
// A file that is only in the cloud can need a while before its first bytes.
const PATIENCE: Duration = Duration::from_secs(45);
// Listing a folder with thousands of files can take a while on a slow disk.
const LIST_PATIENCE: Duration = Duration::from_secs(60);
pub const MAX_FILES: usize = 20_000;
const MAX_LIST: usize = 16 << 20;
const REPARSE: u32 = 0x400;

pub type OfferId = [u8; 8];

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String, // With \ between folders.
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64, // Windows file time
}

// Uses a list instead of calling itself, so very deep folders cannot crash the app.
pub fn walk(roots: &[PathBuf]) -> io::Result<Vec<(Entry, PathBuf)>> {
    let mut out: Vec<(Entry, PathBuf)> = Vec::new();
    let mut todo: Vec<(PathBuf, String)> = Vec::new();
    for root in roots.iter().rev() {
        let name = root.file_name().ok_or_else(|| io::Error::other("a whole drive cannot be sent"))?;
        todo.push((root.clone(), name.to_string_lossy().into_owned()));
    }
    while let Some((path, name)) = todo.pop() {
        let meta = fs::symlink_metadata(&path)?;
        // Links to other folders could lead anywhere, or in circles. Cloud files are fine to read.
        if meta.file_type().is_symlink() || (meta.is_dir() && meta.file_attributes() & REPARSE != 0 && fs::read_link(&path).is_ok()) {
            continue;
        }
        if out.len() >= MAX_FILES {
            return Err(io::Error::other(format!("more than {MAX_FILES} files")));
        }
        if !safe_name(&name) {
            return Err(io::Error::other("a file or folder name is too long or not allowed"));
        }
        let is_dir = meta.is_dir();
        if is_dir {
            for child in fs::read_dir(&path)? {
                let child = child?;
                todo.push((child.path(), format!("{name}\\{}", child.file_name().to_string_lossy())));
            }
        }
        out.push((Entry { name, is_dir, size: if is_dir { 0 } else { meta.len() }, modified: meta.last_write_time() }, path));
    }
    if out.is_empty() {
        return Err(io::Error::other("there is nothing to send"));
    }
    Ok(out)
}

// Names come from the network: they must stay inside the folder they are put in.
pub fn safe_name(name: &str) -> bool {
    const TAKEN: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3",
        "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    // Longer names do not fit in the list that Explorer reads.
    name.encode_utf16().count() < 259
        && name.split('\\').all(|part| {
            let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|c| c.is_control() || "<>:\"/|?*".contains(c))
                && !TAKEN.contains(&stem.as_str())
        })
}

fn pack(list: &[Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in list {
        out.extend((e.name.len() as u16).to_be_bytes());
        out.extend(e.name.as_bytes());
        out.push(e.is_dir as u8);
        out.extend(e.size.to_be_bytes());
        out.extend(e.modified.to_be_bytes());
    }
    out
}

fn unpack(mut data: &[u8]) -> Option<Vec<Entry>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let len = u16::from_be_bytes(data.get(..2)?.try_into().ok()?) as usize;
        let name = std::str::from_utf8(data.get(2..2 + len)?).ok()?.to_string();
        let rest = data.get(2 + len..2 + len + 17)?;
        let number = |r: &[u8]| u64::from_be_bytes(r.try_into().unwrap());
        if !safe_name(&name) || out.len() >= MAX_FILES {
            return None;
        }
        out.push(Entry { name, is_dir: rest[0] != 0, size: number(&rest[1..9]), modified: number(&rest[9..17]) });
        data = &data[2 + len + 17..];
    }
    Some(out)
}

// ---- The side that asks ----

pub struct Asker {
    link: Link,
    pub used: Instant,
}

impl Drop for Asker {
    fn drop(&mut self) {
        self.link.sender.close();
    }
}

impl Asker {
    pub fn new(link: Link) -> Asker {
        Asker { link, used: Instant::now() }
    }

    // One piece of the answer, or None when it is complete.
    pub fn next(&mut self, patience: Duration) -> io::Result<Option<Vec<u8>>> {
        let mut m = self.link.receiver.read_before(Instant::now() + patience)?;
        self.used = Instant::now();
        match m.first() {
            Some(&DATA) => Ok(Some(m.split_off(1))),
            Some(&END) => Ok(None),
            _ => Err(io::Error::other("the other computer could not read it")),
        }
    }

    pub fn piece(&mut self) -> io::Result<Option<Vec<u8>>> {
        self.next(PATIENCE)
    }

    fn whole(&mut self, ask: u8, id: OfferId, limit: usize) -> io::Result<Vec<u8>> {
        self.link.sender.send(&[&[ask], id.as_slice()].concat())?;
        let mut all = Vec::new();
        while let Some(piece) = self.next(LIST_PATIENCE)? {
            if all.len() + piece.len() > limit {
                return Err(ErrorKind::InvalidData.into());
            }
            all.extend(piece);
        }
        Ok(all)
    }

    pub fn blob(&mut self, id: OfferId, limit: usize) -> io::Result<Vec<u8>> {
        self.whole(ASK_BLOB, id, limit)
    }

    pub fn list(&mut self, id: OfferId) -> io::Result<Vec<Entry>> {
        let data = self.whole(ASK_LIST, id, MAX_LIST)?;
        unpack(&data).ok_or_else(|| ErrorKind::InvalidData.into())
    }

    // Says which version is expected, so a file that changed since it was listed is noticed.
    pub fn start_file(&mut self, id: OfferId, index: u32, from: u64, e: &Entry) -> io::Result<()> {
        let version = [e.size.to_be_bytes(), e.modified.to_be_bytes()].concat();
        self.link.sender.send(&[&[ASK_FILE], id.as_slice(), &index.to_be_bytes(), &from.to_be_bytes(), &version, e.name.as_bytes()].concat())
    }
}

// ---- The side that answers ----

pub trait Shelf {
    fn blob(&self, id: OfferId) -> Option<std::sync::Arc<Vec<u8>>>;
    // Only things the user copied or sent can be asked for, never a path chosen by the other computer.
    fn files(&self, id: OfferId, look_again: bool) -> io::Result<std::sync::Arc<Vec<(Entry, PathBuf)>>>;
}

pub fn answer(mut link: Link, first: Vec<u8>, shelf: &dyn Shelf) {
    link.sender.allow_slow_reader();
    let mut next = Some(first);
    while let Some(ask) = next.take().or_else(|| link.receiver.read_before(Instant::now() + Duration::from_secs(30)).ok()) {
        let (Some(&kind), Some(id)) = (ask.first(), ask.get(1..9)) else { break };
        let id: OfferId = id.try_into().unwrap();
        let send = |data: &[u8]| -> io::Result<()> {
            for piece in data.chunks(PIECE) {
                link.sender.send(&[&[DATA], piece].concat())?;
            }
            Ok(())
        };
        let done = match kind {
            ASK_BLOB => shelf.blob(id).ok_or(io::Error::from(ErrorKind::NotFound)).and_then(|b| send(&b)),
            ASK_LIST => shelf.files(id, true).and_then(|f| send(&pack(&f.iter().map(|x| x.0.clone()).collect::<Vec<_>>()))),
            ASK_FILE => (|| {
                let index = u32::from_be_bytes(ask.get(9..13).ok_or(ErrorKind::InvalidData)?.try_into().unwrap());
                let from = u64::from_be_bytes(ask.get(13..21).ok_or(ErrorKind::InvalidData)?.try_into().unwrap());
                let files = shelf.files(id, false)?;
                let (entry, path) = files.get(index as usize).ok_or(ErrorKind::NotFound)?;
                let mut file = File::open(path)?;
                let version = [entry.size.to_be_bytes(), entry.modified.to_be_bytes()].concat();
                let same = |f: &File| f.metadata().map(|m| m.len() == entry.size && m.last_write_time() == entry.modified);
                if ask.get(21..37) != Some(&version) || &ask[37..] != entry.name.as_bytes() || !same(&file)? {
                    return Err(io::Error::other("the file changed"));
                }
                file.seek(SeekFrom::Start(from))?;
                let mut left = entry.size.saturating_sub(from);
                let mut buf = vec![0u8; PIECE + 1];
                buf[0] = DATA;
                while left > 0 {
                    let want = left.min(PIECE as u64) as usize;
                    file.read_exact(&mut buf[1..=want])?;
                    link.sender.send(&buf[..=want])?;
                    left -= want as u64;
                }
                if same(&file)? { Ok(()) } else { Err(io::Error::other("the file changed")) }
            })(),
            _ => break,
        };
        if link.sender.send(&[if done.is_ok() { END } else { FAIL }]).is_err() {
            break;
        }
    }
    link.sender.close();
}

// ---- Writing arrived files into a folder ----

fn long(path: &Path) -> Vec<u16> {
    let text = path.as_os_str().to_string_lossy().into_owned();
    // This form allows more than 260 letters.
    let full = if text.as_bytes().get(1) == Some(&b':') { format!("\\\\?\\{text}") } else { text };
    full.encode_utf16().chain([0]).collect()
}

// Fails when something with that name already exists, unlike a normal rename.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::PCWSTR;
    let (from, to) = (long(from), long(to));
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

// Tries "name", "name (2)", "name (3)" and so on until one is free.
fn claim(folder: &Path, name: &str, take: impl Fn(&Path) -> io::Result<()>) -> io::Result<String> {
    let (stem, dot, end) = match name.rfind('.') {
        Some(at) if at > 0 => (&name[..at], ".", &name[at + 1..]),
        _ => (name, "", ""),
    };
    for n in 1..10_000 {
        let try_name = if n == 1 { name.to_string() } else { format!("{stem} ({n}){dot}{end}") };
        match take(&folder.join(&try_name)) {
            Ok(()) => return Ok(try_name),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

const PART: &str = ".deskbridge-";

fn part_name(id: OfferId) -> String {
    format!("{PART}{:016x}.part", u64::from_be_bytes(id))
}

// Leftovers of transfers that a power cut or a crash stopped.
pub fn sweep(folder: &Path) {
    for f in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let middle = name.strip_prefix(PART).and_then(|n| n.strip_suffix(".part"));
        if middle.is_some_and(|m| m.len() == 16 && m.bytes().all(|b| b.is_ascii_hexdigit())) {
            let _ = fs::remove_file(f.path());
        }
    }
}

// Existing files are never replaced. Returns the first name as it was saved.
pub fn save_all(
    asker: &mut Asker, id: OfferId, list: &[Entry], folder: &Path, progress: &mut dyn FnMut(u64) -> io::Result<()>,
) -> io::Result<String> {
    fs::create_dir_all(folder)?;
    let temp = folder.join(part_name(id));
    let mut unfinished = None;
    let result = save_each(asker, id, list, folder, &temp, progress, &mut unfinished);
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        // A folder that stopped halfway looks complete, so it goes. It was made here a moment ago.
        if let Some(made) = unfinished {
            let _ = fs::remove_dir_all(made);
        }
    }
    result
}

fn save_each(
    asker: &mut Asker, id: OfferId, list: &[Entry], folder: &Path, temp: &Path, progress: &mut dyn FnMut(u64) -> io::Result<()>,
    unfinished: &mut Option<PathBuf>,
) -> io::Result<String> {
    let mut first = String::new();
    let mut root = (String::new(), String::new()); // The name it had, and the name it got here.
    let mut total = 0u64;
    for (index, e) in list.iter().enumerate() {
        let (top, rest) = e.name.split_once('\\').unwrap_or((&e.name, ""));
        if !rest.is_empty() && (root.0 != top || unfinished.is_none()) {
            return Err(ErrorKind::InvalidData.into());
        }
        let place = |root: &str| folder.join(root).join(rest);
        let mut saved = String::new();
        if e.is_dir {
            if rest.is_empty() {
                saved = claim(folder, top, |p| fs::create_dir(p))?;
                *unfinished = Some(folder.join(&saved));
            } else {
                fs::create_dir(place(&root.1))?;
            }
        } else {
            // Until it is complete it carries another name, so half a file is never mistaken for a whole one.
            let mut out = File::create(temp)?;
            asker.start_file(id, index as u32, 0, e)?;
            let mut got = 0u64;
            while let Some(piece) = asker.piece()? {
                got += piece.len() as u64;
                if got > e.size {
                    return Err(ErrorKind::InvalidData.into());
                }
                out.write_all(&piece)?;
                progress(total + got)?;
            }
            if got != e.size {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            let since_1970 = Duration::from_secs((e.modified / 10_000_000).saturating_sub(11_644_473_600));
            if let Some(time) = std::time::SystemTime::UNIX_EPOCH.checked_add(since_1970) {
                let _ = out.set_modified(time);
            }
            drop(out);
            if rest.is_empty() {
                *unfinished = None;
                saved = claim(folder, top, |p| move_new(temp, p))?;
            } else {
                move_new(temp, &place(&root.1))?;
            }
        }
        if rest.is_empty() {
            root = (top.into(), saved);
            if first.is_empty() {
                first = root.1.clone();
            }
        }
        total += e.size;
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_escape_the_folder() {
        for good in ["photo.jpg", "a\\b\\c.txt", ".gitignore", "name with space.txt", "ملف.txt", "CONTRACT.txt"] {
            assert!(safe_name(good), "{good}");
        }
        for bad in ["", "..", "..\\x", "a\\..\\b", "C:\\x", "\\x", "a/b", "a:stream", "nul", "COM1.txt", "a.", "a ", "a\\\\b", "x\ny"] {
            assert!(!safe_name(bad), "{bad}");
        }
        assert!(!safe_name(&"x".repeat(259)));
    }

    #[test]
    fn lists_survive_the_trip_and_bad_ones_are_refused() {
        let e = |n: &str| Entry { name: n.into(), is_dir: false, size: 5_000_000_000, modified: 7 };
        let list = vec![e("a.txt"), e("d\\ü.txt")];
        assert_eq!(unpack(&pack(&list)), Some(list));
        assert_eq!(unpack(&pack(&[e("..\\evil.exe")])), None);
        assert_eq!(unpack(&[0, 200, 1]), None);
    }

    #[test]
    fn very_deep_folders_and_whole_drives_are_refused_calmly() {
        let base = std::env::temp_dir().join(format!("dkb-deep-{}", std::process::id()));
        let deep = (0..400).fold(base.clone(), |p, _| p.join("a"));
        fs::create_dir_all(&deep).unwrap();
        let root = base.clone();
        let found = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || walk(&[root]).is_err()).unwrap().join().unwrap();
        let _ = fs::remove_dir_all(&base);
        assert!(found);
        assert!(walk(&["C:\\".into()]).is_err());
        assert!(walk(&[]).is_err());
    }
}

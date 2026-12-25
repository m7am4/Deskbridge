// The Windows clipboard, on a thread of its own.
use crate::files::{Asker, Entry, OfferId};
use crate::share::{Copied, MAX_PICTURE, MAX_TEXT, Share};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const WAKE: u32 = WM_APP + 1;
const PNG_START: &[u8] = b"\x89PNG\r\n\x1a\n";

pub enum Job {
    Text(String),
    Picture(Vec<u8>),
    Files(OfferId),
    Stop(Sender<()>),
}

pub struct Clipboard {
    jobs: Sender<Job>,
    thread: Arc<AtomicU32>,
}

impl Clipboard {
    pub fn start(share: Weak<Share>) -> Clipboard {
        let (jobs, todo) = mpsc::channel();
        let (ready, wait) = mpsc::channel();
        let thread = Arc::new(AtomicU32::new(0));
        let id = thread.clone();
        let _ = std::thread::Builder::new().name("clipboard".into()).spawn(move || unsafe { run(share, todo, &id, ready) });
        let _ = wait.recv();
        Clipboard { jobs, thread }
    }

    // For tests: what would go on the clipboard goes to the test instead.
    pub fn pretend(jobs: Sender<Job>) -> Clipboard {
        Clipboard { jobs, thread: Arc::new(AtomicU32::new(0)) }
    }

    pub fn job(&self, job: Job) {
        let _ = self.jobs.send(job);
        let thread = self.thread.load(SeqCst);
        if thread != 0 {
            unsafe { let _ = PostThreadMessageW(thread, WAKE, WPARAM(0), LPARAM(0)); }
        }
    }

    pub fn stop(&self) {
        let (done, wait) = mpsc::channel();
        self.job(Job::Stop(done));
        let _ = wait.recv_timeout(Duration::from_secs(1));
    }
}

unsafe fn run(share: Weak<Share>, todo: Receiver<Job>, id: &AtomicU32, ready: Sender<()>) {
    unsafe {
        let _ = OleInitialize(None);
        let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
            .unwrap_or_default();
        let _ = AddClipboardFormatListener(window);
        id.store(GetCurrentThreadId(), SeqCst);
        let _ = ready.send(());
        // The change number of what we put there ourselves, so it is not sent back.
        let mut ours = 0;
        let mut virtual_files: Option<IDataObject> = None;
        let mut timer = 0usize;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            match msg.message {
                // Programs often change the clipboard several times in a row. Wait until it is quiet.
                WM_CLIPBOARDUPDATE if GetClipboardSequenceNumber() != ours => {
                    if timer != 0 {
                        let _ = KillTimer(None, timer as _);
                    }
                    timer = SetTimer(None, 0, 80, None) as usize;
                }
                WM_TIMER if msg.wParam.0 == timer => {
                    let _ = KillTimer(None, timer as _);
                    timer = 0;
                    if GetClipboardSequenceNumber() == ours {
                        continue;
                    }
                    ours = 0;
                    virtual_files = None;
                    if let Some(share) = share.upgrade().filter(|s| s.wants_copies()) {
                        if let Some(copied) = read(window) {
                            share.copied(copied);
                        }
                    }
                }
                WAKE => {
                    for job in todo.try_iter() {
                        let done = match job {
                            Job::Text(t) => write(window, vec![(CF_UNICODETEXT.0 as u32, text_bytes(&t)), no_cloud()]),
                            Job::Picture(p) => match picture_to_dib(&p) {
                                Ok(dib) => write(window, vec![(RegisterClipboardFormatW(w!("PNG")), p), (CF_DIB.0 as u32, dib), no_cloud()]),
                                Err(_) => false,
                            },
                            Job::Files(offer) => match share.upgrade() {
                                Some(share) => {
                                    let object: IDataObject = RemoteFiles::new(share, offer).into();
                                    let set = (0..10).any(|_| OleSetClipboard(&object).is_ok() || { std::thread::sleep(Duration::from_millis(30)); false });
                                    virtual_files = Some(object);
                                    set
                                }
                                None => false,
                            },
                            Job::Stop(done) => {
                                // The files can no longer be fetched once the app is closed.
                                if virtual_files.is_some() && GetClipboardSequenceNumber() == ours {
                                    let _ = OleSetClipboard(None);
                                }
                                let _ = RemoveClipboardFormatListener(window);
                                let _ = DestroyWindow(window);
                                drop(virtual_files);
                                OleUninitialize();
                                let _ = done.send(());
                                return;
                            }
                        };
                        if done {
                            ours = GetClipboardSequenceNumber();
                        }
                    }
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

// ---- Reading ----

struct Open;
impl Open {
    // Another program may hold the clipboard for a moment.
    unsafe fn new(window: HWND) -> Option<Open> {
        for _ in 0..12 {
            if unsafe { OpenClipboard(Some(window)) }.is_ok() {
                return Some(Open);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        None
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe { let _ = CloseClipboard(); }
    }
}

unsafe fn bytes(format: u32, limit: usize) -> Option<Vec<u8>> {
    unsafe {
        let h = HGLOBAL(GetClipboardData(format).ok()?.0);
        let size = GlobalSize(h);
        if size > limit {
            return None;
        }
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let copy = std::slice::from_raw_parts(p, size).to_vec();
        let _ = GlobalUnlock(h);
        Some(copy)
    }
}

// Password managers mark what they copy as private. That never leaves this computer.
unsafe fn is_private() -> bool {
    unsafe {
        let has = |name: PCWSTR| IsClipboardFormatAvailable(RegisterClipboardFormatW(name)).is_ok();
        let says_no = |name: PCWSTR| bytes(RegisterClipboardFormatW(name), 64).is_some_and(|b| b.len() >= 4 && b[..4] == [0; 4]);
        has(w!("ExcludeClipboardContentFromMonitorProcessing"))
            || has(w!("Clipboard Viewer Ignore"))
            || says_no(w!("CanIncludeInClipboardHistory"))
            || says_no(w!("CanUploadToCloudClipboard"))
    }
}

unsafe fn read(window: HWND) -> Option<Copied> {
    unsafe {
        let _open = Open::new(window)?;
        if is_private() {
            return None;
        }
        let has = |f: CLIPBOARD_FORMAT| IsClipboardFormatAvailable(f.0 as u32).is_ok();
        if has(CF_HDROP) {
            let drop = HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0);
            let files = dropped(drop);
            return (!files.is_empty()).then_some(Copied::Files(files));
        }
        if has(CF_UNICODETEXT) {
            let raw = bytes(CF_UNICODETEXT.0 as u32, MAX_TEXT)?;
            let wide: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
            return (!wide.is_empty()).then(|| Copied::Text(String::from_utf16_lossy(&wide)));
        }
        let png = RegisterClipboardFormatW(w!("PNG"));
        if IsClipboardFormatAvailable(png).is_ok() {
            if let Some(p) = bytes(png, MAX_PICTURE).filter(|p| p.starts_with(PNG_START)) {
                return Some(Copied::Picture(p));
            }
        }
        if has(CF_BITMAP) {
            let bitmap = HBITMAP(GetClipboardData(CF_BITMAP.0 as u32).ok()?.0);
            return bitmap_to_png(bitmap).ok().filter(|p| p.len() <= MAX_PICTURE).map(Copied::Picture);
        }
        None
    }
}

pub unsafe fn dropped(drop: HDROP) -> Vec<PathBuf> {
    unsafe {
        (0..DragQueryFileW(drop, u32::MAX, None))
            .map(|i| {
                let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                let n = DragQueryFileW(drop, i, Some(&mut name));
                PathBuf::from(String::from_utf16_lossy(&name[..n as usize]))
            })
            .collect()
    }
}

// ---- Writing ----

// Windows can sync the clipboard through the internet. Not with what Deskbridge puts there.
fn no_cloud() -> (u32, Vec<u8>) {
    (unsafe { RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")) }, vec![0; 4])
}

fn text_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

unsafe fn global(data: &[u8]) -> Result<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

unsafe fn write(window: HWND, formats: Vec<(u32, Vec<u8>)>) -> bool {
    unsafe {
        let Some(_open) = Open::new(window) else { return false };
        if EmptyClipboard().is_err() {
            return false;
        }
        for (format, data) in formats {
            if let Ok(h) = global(&data) {
                if SetClipboardData(format, Some(HANDLE(h.0))).is_err() {
                    let _ = GlobalFree(Some(h));
                }
            }
        }
        true
    }
}

// ---- Pictures ----

unsafe fn factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

unsafe fn bitmap_to_png(bitmap: HBITMAP) -> Result<Vec<u8>> {
    unsafe {
        let factory = factory()?;
        let source = factory.CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha)?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame: IWICBitmapFrameEncode = frame.ok_or(E_FAIL)?;
        frame.Initialize(None)?;
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h)?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut end = 0;
        stream.Seek(0, STREAM_SEEK_CUR, Some(&mut end))?;
        let memory = GetHGlobalFromStream(&stream)?;
        let p = GlobalLock(memory) as *const u8;
        let copy = std::slice::from_raw_parts(p, (end as usize).min(GlobalSize(memory))).to_vec();
        let _ = GlobalUnlock(memory);
        Ok(copy)
    }
}

// The plain picture format that every Windows program understands.
unsafe fn picture_to_dib(png: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let factory = factory()?;
        let stream = CreateStreamOnHGlobal(global(png)?, true)?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h)?;
        let size = w as u64 * h as u64 * 4;
        if size == 0 || size > 400 << 20 {
            return Err(E_OUTOFMEMORY.into());
        }
        let pixels = factory.CreateFormatConverter()?;
        pixels.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let row = w as usize * 4;
        let head = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: h as i32,
            biPlanes: 1,
            biBitCount: 32,
            biSizeImage: size as u32,
            ..Default::default()
        };
        let mut out = Vec::with_capacity(40 + size as usize);
        out.extend_from_slice(std::slice::from_raw_parts(&head as *const _ as *const u8, 40));
        out.resize(40 + size as usize, 0);
        // This format stores the bottom row first.
        for (i, line) in out[40..].chunks_exact_mut(row).enumerate() {
            let rect = WICRect { X: 0, Y: (h as usize - 1 - i) as i32, Width: w as i32, Height: 1 };
            pixels.CopyPixels(&rect, row as u32, line)?;
            for p in line.chunks_exact_mut(4) {
                // Most programs ignore see-through here, so put the picture on white.
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * a + 255 * (255 - a)) / 255) as u8;
                }
                p[3] = 255;
            }
        }
        Ok(out)
    }
}

// ---- Files that are still on the other computer ----
// Explorer sees a list of files and reads each one only when you paste, with its own progress window.

fn no_format() -> Error {
    DV_E_FORMATETC.into()
}

fn lost() -> Error {
    Error::new(STG_E_READFAULT, "")
}

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct RemoteFiles {
    share: Arc<Share>,
    offer: OfferId,
    list: Mutex<Option<Arc<Vec<Entry>>>>,
    busy: AtomicBool,
    list_format: u16,
    file_format: u16,
    effect_format: u16,
}

impl RemoteFiles {
    fn new(share: Arc<Share>, offer: OfferId) -> RemoteFiles {
        let name = |n| unsafe { RegisterClipboardFormatW(n) as u16 };
        RemoteFiles {
            share,
            offer,
            list: Mutex::new(None),
            busy: AtomicBool::new(false),
            list_format: name(CFSTR_FILEDESCRIPTORW),
            file_format: name(CFSTR_FILECONTENTS),
            effect_format: name(CFSTR_PREFERREDDROPEFFECT),
        }
    }

    fn list(&self) -> Result<Arc<Vec<Entry>>> {
        if let Some(list) = &*self.list.lock().unwrap() {
            return Ok(list.clone());
        }
        self.new_list()
    }

    // Every paste looks again, because the files may have changed since the last one.
    fn new_list(&self) -> Result<Arc<Vec<Entry>>> {
        let mut asker = self.share.asker().map_err(|_| lost())?;
        let list = Arc::new(asker.list(self.offer).map_err(|_| lost())?);
        self.share.give_back(asker);
        *self.list.lock().unwrap() = Some(list.clone());
        Ok(list)
    }

    fn formats(&self) -> [FORMATETC; 3] {
        let make = |f: u16, lindex: i32, tymed: TYMED| FORMATETC {
            cfFormat: f,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex,
            tymed: tymed.0 as u32,
        };
        [make(self.list_format, -1, TYMED_HGLOBAL), make(self.file_format, -1, TYMED_ISTREAM), make(self.effect_format, -1, TYMED_HGLOBAL)]
    }
}

fn describe(list: &[Entry]) -> Vec<u8> {
    let mut out = (list.len() as u32).to_ne_bytes().to_vec();
    for e in list {
        let mut d = FILEDESCRIPTORW {
            dwFlags: (FD_ATTRIBUTES.0 | FD_FILESIZE.0 | FD_WRITESTIME.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32,
            dwFileAttributes: if e.is_dir { FILE_ATTRIBUTE_DIRECTORY.0 } else { FILE_ATTRIBUTE_NORMAL.0 },
            ftLastWriteTime: FILETIME { dwLowDateTime: e.modified as u32, dwHighDateTime: (e.modified >> 32) as u32 },
            nFileSizeHigh: (e.size >> 32) as u32,
            nFileSizeLow: e.size as u32,
            ..Default::default()
        };
        let mut name = [0u16; 260];
        for (to, from) in name.iter_mut().zip(e.name.encode_utf16()) {
            *to = from;
        }
        d.cFileName = name;
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(&d as *const _ as *const u8, size_of::<FILEDESCRIPTORW>()) });
    }
    out
}

impl IDataObject_Impl for RemoteFiles_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        let f = unsafe { format.as_ref() }.ok_or(E_POINTER)?;
        let medium = |tymed: TYMED, u: STGMEDIUM_0| STGMEDIUM { tymed: tymed.0 as u32, u, pUnkForRelease: Default::default() };
        if f.cfFormat == self.list_format && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            let data = describe(&*self.new_list()?);
            return Ok(medium(TYMED_HGLOBAL, STGMEDIUM_0 { hGlobal: unsafe { global(&data)? } }));
        }
        if f.cfFormat == self.effect_format && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            return Ok(medium(TYMED_HGLOBAL, STGMEDIUM_0 { hGlobal: unsafe { global(&DROPEFFECT_COPY.0.to_ne_bytes())? } }));
        }
        if f.cfFormat == self.file_format && f.tymed & TYMED_ISTREAM.0 as u32 != 0 {
            let list = self.list()?;
            let entry = usize::try_from(f.lindex).ok().and_then(|i| list.get(i)).ok_or(DV_E_LINDEX)?;
            let stream: IStream = RemoteFile {
                share: self.share.clone(),
                offer: self.offer,
                index: f.lindex as u32,
                entry: entry.clone(),
                state: Mutex::new(Reading { at: 0, asker: None, waiting: Vec::new(), used: 0 }),
            }
            .into();
            return Ok(medium(TYMED_ISTREAM, STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(stream)) }));
        }
        Err(no_format())
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(no_format())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        let Some(f) = (unsafe { format.as_ref() }) else { return E_POINTER };
        let known = self.formats().iter().any(|k| k.cfFormat == f.cfFormat && k.tymed & f.tymed != 0);
        if known { S_OK } else { DV_E_FORMATETC }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        E_NOTIMPL
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&self.formats()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

// Lets Explorer copy in the background, so its window does not freeze.
impl IDataObjectAsyncCapability_Impl for RemoteFiles_Impl {
    fn SetAsyncMode(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(true.into())
    }
    fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
        self.busy.store(true, SeqCst);
        Ok(())
    }
    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.busy.load(SeqCst).into())
    }
    fn EndOperation(&self, _: HRESULT, _: Ref<IBindCtx>, _: u32) -> Result<()> {
        self.busy.store(false, SeqCst);
        Ok(())
    }
}

struct Reading {
    at: u64,
    asker: Option<Asker>,
    waiting: Vec<u8>,
    used: usize,
}

#[implement(IStream)]
struct RemoteFile {
    share: Arc<Share>,
    offer: OfferId,
    index: u32,
    entry: Entry,
    state: Mutex<Reading>,
}

impl RemoteFile {
    fn fill(&self, out: &mut [u8]) -> std::io::Result<usize> {
        let mut s = self.state.lock().unwrap();
        let from = s.at;
        // After a long pause the connection may be gone. Go on from the same place on a new one.
        for last_try in [false, true] {
            match self.fill_once(&mut s, out) {
                Err(_) if !last_try => {}
                result if result.is_ok() => return result,
                result => {
                    *s = Reading { at: from, asker: None, waiting: Vec::new(), used: 0 };
                    return result;
                }
            }
            *s = Reading { at: from, asker: None, waiting: Vec::new(), used: 0 };
        }
        unreachable!()
    }

    fn fill_once(&self, s: &mut Reading, out: &mut [u8]) -> std::io::Result<usize> {
        let want = (out.len() as u64).min(self.entry.size.saturating_sub(s.at)) as usize;
        let mut done = 0;
        while done < want {
            if s.used == s.waiting.len() {
                if s.asker.is_none() {
                    let mut asker = self.share.asker()?;
                    asker.start_file(self.offer, self.index, s.at, &self.entry)?;
                    s.asker = Some(asker);
                }
                let piece = s.asker.as_mut().unwrap().piece();
                // An error must be reported, never a file that is silently too short.
                match piece {
                    Ok(Some(piece)) => (s.waiting, s.used) = (piece, 0),
                    other => {
                        s.asker = None;
                        other?;
                        return Err(std::io::ErrorKind::UnexpectedEof.into());
                    }
                }
            }
            let n = (want - done).min(s.waiting.len() - s.used);
            out[done..done + n].copy_from_slice(&s.waiting[s.used..s.used + n]);
            s.used += n;
            s.at += n as u64;
            done += n;
        }
        if want > 0 && s.at == self.entry.size {
            if let Some(mut asker) = s.asker.take() {
                // The end mark also says that the file did not change while it was read.
                match asker.piece()? {
                    None => self.share.give_back(asker),
                    Some(_) => return Err(std::io::ErrorKind::InvalidData.into()),
                }
            }
        }
        Ok(done)
    }
}

impl ISequentialStream_Impl for RemoteFile_Impl {
    fn Read(&self, to: *mut core::ffi::c_void, len: u32, read: *mut u32) -> HRESULT {
        if to.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        let out = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, len as usize) };
        let result = self.fill(out);
        if let Some(read) = unsafe { read.as_mut() } {
            *read = *result.as_ref().unwrap_or(&0) as u32;
        }
        if result.is_ok() { S_OK } else { STG_E_READFAULT }
    }
    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for RemoteFile_Impl {
    fn Seek(&self, by: i64, origin: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => s.at as i64,
            _ => self.entry.size as i64,
        };
        let to = base.checked_add(by).and_then(|v| u64::try_from(v).ok()).ok_or(STG_E_INVALIDFUNCTION)?;
        if to != s.at {
            *s = Reading { at: to, asker: None, waiting: Vec::new(), used: 0 };
        }
        if let Some(now) = unsafe { now.as_mut() } {
            *now = to;
        }
        Ok(())
    }

    fn CopyTo(&self, to: Ref<IStream>, len: u64, read: *mut u64, written: *mut u64) -> Result<()> {
        let to = to.ok()?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        while total < len {
            let want = (len - total).min(buf.len() as u64) as usize;
            let n = self.fill(&mut buf[..want]).map_err(|_| lost())?;
            if n == 0 {
                break;
            }
            let mut done = 0;
            unsafe { to.Write(buf.as_ptr() as *const _, n as u32, Some(&mut done)).ok()?; }
            total += done as u64;
            if (done as usize) < n {
                return Err(STG_E_MEDIUMFULL.into());
            }
        }
        for out in [read, written] {
            if let Some(out) = unsafe { out.as_mut() } {
                *out = total;
            }
        }
        Ok(())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        let out = unsafe { out.as_mut() }.ok_or(STG_E_INVALIDPOINTER)?;
        *out = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.entry.size, grfMode: STGM_READ, ..Default::default() };
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

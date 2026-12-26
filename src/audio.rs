// The Windows sound devices: records what this computer plays or hears, and plays what arrives.
// Always 48000 times a second, left and right, 16 bits. Windows converts for the real device.
use std::cell::Cell;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, HSTRING, Interface, Ref, Result, implement, w};

pub const RATE: usize = 48_000;

// Sound that apps play into the "speakers" of such a pair comes out of its "microphone".
const SPARE: [&str; 2] = ["Steam Streaming Microphone", "VB-Audio Virtual Cable"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum From {
    Everything, // All sound on this computer, except what Deskbridge itself plays.
    Mic,
    Spare, // The microphone end of the spare pair. Only tests listen to it.
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum To {
    Speakers,
    Spare,
}

// What the user should know about a device.
pub struct Look {
    pub name: String,
    pub muted: bool,
}

pub enum Next {
    Play,
    Rest, // Nothing to play for a while: lets the sound card sleep. The next question may wait for sound.
    Stop,
}

// Gets a piece of sound, or an empty piece now and then. Answers false to stop.
pub type Give<'a> = &'a mut dyn FnMut(&[i16]) -> bool;
// Fills the whole piece. An empty piece asks whether to go on after a rest.
pub type Take<'a> = &'a mut dyn FnMut(&mut [i16]) -> Next;

pub trait Devices: Send + Sync {
    fn record(&self, from: From, give: Give) -> Result<()>;
    fn play(&self, to: To, take: Take) -> Result<()>;
    // The name that apps show for the spare microphone, if this computer has one.
    fn spare(&self) -> Option<String>;
    // The usual microphone or the speakers.
    fn look(&self, mic: bool) -> Option<Look>;
    // Which speakers are in use now.
    fn speakers(&self) -> Option<String>;
    // Mutes or unmutes them. True when that changed something. Recordings of this computer stay as loud as before.
    fn mute(&self, speakers: &str, on: bool) -> bool;
}

pub struct Windows {
    // For test copies: two of them on one computer would hear each other in an endless echo.
    pub mute_speakers: bool,
}

impl Devices for Windows {
    fn record(&self, from: From, give: Give) -> Result<()> {
        let _com = crate::net::Com::start();
        let _fast = Fast::start();
        let again = Again::default();
        while again.try_it(|| record(from, give))? {}
        Ok(())
    }

    fn play(&self, to: To, take: Take) -> Result<()> {
        let _com = crate::net::Com::start();
        let _fast = Fast::start();
        let again = Again::default();
        let mute = self.mute_speakers && to == To::Speakers;
        let mut quietly = |out: &mut [i16]| {
            let next = take(out);
            if mute {
                out.fill(0);
            }
            next
        };
        while again.try_it(|| play(to, &mut quietly))? {}
        Ok(())
    }

    fn spare(&self) -> Option<String> {
        let _com = crate::net::Com::start();
        spare(eCapture).map(|(_, name)| name)
    }

    fn look(&self, mic: bool) -> Option<Look> {
        let _com = crate::net::Com::start();
        look(mic).ok()
    }

    fn speakers(&self) -> Option<String> {
        let _com = crate::net::Com::start();
        speakers().ok().map(|d| id_of(&d))
    }

    fn mute(&self, speakers: &str, on: bool) -> bool {
        let _com = crate::net::Com::start();
        // Test copies leave the real speakers alone.
        !self.mute_speakers && mute(speakers, on).unwrap_or(false)
    }
}

// Unplugging headphones ends the stream with an error. Trying again finds the new device.
#[derive(Default)]
struct Again(Cell<u32>);
impl Again {
    fn try_it(&self, mut work: impl FnMut() -> Result<bool>) -> Result<bool> {
        let start = Instant::now();
        let result = work();
        if start.elapsed() > Duration::from_secs(5) {
            self.0.set(0);
        }
        if result.is_err() && self.0.replace(self.0.get() + 1) < 4 {
            std::thread::sleep(Duration::from_millis(300));
            return Ok(true);
        }
        result
    }
}

// Asks Windows to run this thread on time, so the sound does not crackle when the computer is busy.
struct Fast(HANDLE);
impl Fast {
    fn start() -> Fast {
        let mut task = 0;
        Fast(unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task) }.unwrap_or_default())
    }
}
impl Drop for Fast {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { let _ = AvRevertMmThreadCharacteristics(self.0); }
        }
    }
}

struct Bell(HANDLE);
impl Bell {
    fn new() -> Result<Bell> {
        Ok(Bell(unsafe { CreateEventW(None, false, false, None)? }))
    }
    fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }
}
impl Drop for Bell {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

// ---- Finding devices ----

fn all() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn name_of(device: &IMMDevice) -> String {
    unsafe {
        device.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default()
    }
}

fn id_of(device: &IMMDevice) -> String {
    unsafe {
        let Ok(id) = device.GetId() else { return String::new() };
        let text = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as *const _));
        text
    }
}

fn working(flow: EDataFlow) -> Vec<(IMMDevice, String)> {
    let list = || unsafe {
        let found = all()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        (0..found.GetCount()?).map(|i| found.Item(i).map(|d| { let n = name_of(&d); (d, n) })).collect::<Result<Vec<_>>>()
    };
    list().unwrap_or_default()
}

fn is_spare(name: &str) -> bool {
    SPARE.iter().any(|s| name.contains(s))
}

fn spare(flow: EDataFlow) -> Option<(IMMDevice, String)> {
    working(flow).into_iter().find(|(_, name)| is_spare(name))
}

fn missing() -> windows::core::Error {
    HRESULT(0x80070490u32 as i32).into() // "Element not found"
}

// Installing a spare pair may make it the usual device. Sound sent there would never be heard, so the first real one is used.
fn speakers() -> Result<IMMDevice> {
    real(eRender, eConsole)
}

// Never the spare one: that would send the other computer's own voice back.
fn microphone() -> Result<IMMDevice> {
    real(eCapture, eCommunications)
}

fn real(flow: EDataFlow, role: ERole) -> Result<IMMDevice> {
    let usual = unsafe { all()?.GetDefaultAudioEndpoint(flow, role) }?;
    if !is_spare(&name_of(&usual)) {
        return Ok(usual);
    }
    working(flow).into_iter().find(|(_, name)| !is_spare(name)).map(|(d, _)| d).ok_or_else(missing)
}

// "Speakers (Realtek Audio)": the part in brackets says which one it is. VB-CABLE has it the other way round.
pub fn short(name: &str) -> &str {
    match name.split_once('(') {
        Some((before, inside)) if inside.starts_with("VB-Audio") => before.trim(),
        Some((_, inside)) => inside.strip_suffix(')').unwrap_or(inside),
        None => name,
    }
}

fn mute(id: &str, on: bool) -> Result<bool> {
    unsafe {
        let volume: IAudioEndpointVolume = all()?.GetDevice(&HSTRING::from(id))?.Activate(CLSCTX_ALL, None)?;
        if volume.GetMute()?.as_bool() == on {
            return Ok(false);
        }
        volume.SetMute(on, std::ptr::null())?;
        Ok(true)
    }
}

fn look(mic: bool) -> Result<Look> {
    unsafe {
        let device = if mic { microphone()? } else { speakers()? };
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        let mut muted = volume.GetMute()?.as_bool() || volume.GetMasterVolumeLevelScalar()? < 0.005;
        if !mic {
            // Windows also has a volume for each app.
            let ours: ISimpleAudioVolume = device.Activate::<IAudioSessionManager>(CLSCTX_ALL, None)?.GetSimpleAudioVolume(None, 0)?;
            muted |= ours.GetMute()?.as_bool() || ours.GetMasterVolume()? < 0.005;
        }
        Ok(Look { name: name_of(&device), muted })
    }
}

// ---- Opening a device ----

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

fn open(client: &IAudioClient, extra: u32) -> Result<Bell> {
    let bell = Bell::new()?;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | extra;
    unsafe {
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 300_000, 0, &format(), None)?;
        client.SetEventHandle(bell.0)?;
    }
    Ok(bell)
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Opened(mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Opened_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

// Leaving out Deskbridge's own sound is what stops an echo between two computers that listen to each other.
fn everything() -> Result<IAudioClient> {
    unsafe {
        let mut wish = AUDIOCLIENT_ACTIVATION_PARAMS { ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, ..Default::default() };
        wish.Anonymous.ProcessLoopbackParams = AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
            TargetProcessId: GetCurrentProcessId(),
            ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        };
        // Never cleaned up by Windows, because it only points at the wish above.
        let mut packed = std::mem::ManuallyDrop::new(PROPVARIANT::default());
        let inside = &mut *packed.Anonymous.Anonymous;
        inside.vt = VT_BLOB;
        inside.Anonymous.blob = BLOB { cbSize: size_of_val(&wish) as u32, pBlobData: &mut wish as *mut _ as *mut u8 };
        let (done, wait) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Opened(done).into();
        let job = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*packed), &handler)?;
        let _ = wait.recv_timeout(Duration::from_secs(5));
        let (mut code, mut client) = (HRESULT(0), None);
        job.GetActivateResult(&mut code, &mut client)?;
        code.ok()?;
        client.ok_or_else(missing)?.cast()
    }
}

// ---- The spare pair ----

#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
    rate: u32,
    channels: u16,
    bytes: u16, // For one number: 2 or 4.
}

fn wave(bytes: &[u8]) -> Option<Shape> {
    let two = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let rate = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
    let whole_numbers = match two(0)? {
        0xFFFE => two(24)? == 1,
        kind => kind == 1,
    };
    let shape = Shape { rate, channels: two(2)?, bytes: two(14)? / 8 };
    (whole_numbers && matches!(shape.bytes, 2 | 4) && (1..=8).contains(&shape.channels) && (8000..=192_000).contains(&rate)).then_some(shape)
}

// Turns our sound into another speed and number format. Good enough for a voice.
struct Turn {
    shape: Shape,
    at: f64,
    last: (f32, f32),
    next: (f32, f32),
    source: Vec<i16>,
}

impl Turn {
    fn new(shape: Shape) -> Turn {
        Turn { shape, at: 1.0, last: (0.0, 0.0), next: (0.0, 0.0), source: Vec::new() }
    }

    fn fill(&mut self, out: &mut [u8], take: Take) -> Next {
        let step = RATE as f64 / self.shape.rate as f64;
        let size = self.shape.channels as usize * self.shape.bytes as usize;
        let frames = out.len() / size;
        // Exactly as many as the loop below uses up.
        let mut at = self.at;
        let mut need = 0;
        for _ in 0..frames {
            while at >= 1.0 {
                at -= 1.0;
                need += 1;
            }
            at += step;
        }
        self.source.resize(need * 2, 0);
        let answer = take(&mut self.source);
        let mut pairs = self.source.chunks_exact(2);
        for frame in out.chunks_exact_mut(size) {
            while self.at >= 1.0 {
                self.at -= 1.0;
                self.last = self.next;
                self.next = pairs.next().map_or((0.0, 0.0), |p| (p[0] as f32, p[1] as f32));
            }
            let mix = |a: f32, b: f32| a + (b - a) * self.at as f32;
            let (left, right) = (mix(self.last.0, self.next.0), mix(self.last.1, self.next.1));
            for (i, one) in frame.chunks_exact_mut(self.shape.bytes as usize).enumerate() {
                let v = if self.shape.channels == 1 { (left + right) / 2.0 } else if i % 2 == 0 { left } else { right };
                if self.shape.bytes == 2 {
                    one.copy_from_slice(&(v as i16).to_le_bytes());
                } else {
                    one.copy_from_slice(&((v * 65536.0) as i32).to_le_bytes());
                }
            }
            self.at += step;
        }
        answer
    }
}

// Steam's pair hands the raw numbers on without converting them. Its two ends often use different formats, and then
// a voice comes out slow and deep. So the sound must go in exactly as the microphone end expects it.
fn open_raw(client: &IAudioClient) -> Result<Shape> {
    unsafe {
        let mic = spare(eCapture).ok_or_else(missing)?.0;
        let value = mic.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_AudioEngine_DeviceFormat)?;
        if value.Anonymous.Anonymous.vt != VT_BLOB {
            return Err(missing());
        }
        let blob = value.Anonymous.Anonymous.Anonymous.blob;
        if blob.pBlobData.is_null() || (blob.cbSize as usize) < size_of::<WAVEFORMATEX>() {
            return Err(missing());
        }
        let shape = wave(std::slice::from_raw_parts(blob.pBlobData, blob.cbSize as usize)).ok_or_else(missing)?;
        client.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, 0, 400_000, 0, blob.pBlobData as *const WAVEFORMATEX, None)?;
        Ok(shape)
    }
}

// ---- Recording and playing. True = the usual device changed, so open it again. ----

fn record(from: From, give: Give) -> Result<bool> {
    unsafe {
        let device = match from {
            From::Everything => None,
            From::Mic => Some(microphone()?),
            From::Spare => Some(spare(eCapture).ok_or_else(missing)?.0),
        };
        let client = match &device {
            Some(d) => d.Activate(CLSCTX_ALL, None)?,
            None => everything()?,
        };
        let bell = open(&client, if device.is_none() { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 })?;
        let reader: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let mut looked = Instant::now();
        loop {
            bell.wait(200);
            if !give(&[]) {
                break;
            }
            while reader.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                reader.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let go_on = if frames == 0 {
                    true
                } else if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    give(&vec![0; frames as usize * 2])
                } else {
                    give(std::slice::from_raw_parts(data as *const i16, frames as usize * 2))
                };
                reader.ReleaseBuffer(frames)?;
                if !go_on {
                    let _ = client.Stop();
                    return Ok(false);
                }
            }
            if from == From::Mic && looked.elapsed() > Duration::from_secs(1) {
                looked = Instant::now();
                if device.as_ref().is_some_and(|d| microphone().is_ok_and(|now| id_of(&now) != id_of(d))) {
                    let _ = client.Stop();
                    return Ok(true);
                }
            }
        }
        let _ = client.Stop();
        Ok(false)
    }
}

fn play(to: To, take: Take) -> Result<bool> {
    unsafe {
        let (device, name) = match to {
            To::Speakers => (speakers()?, String::new()),
            To::Spare => spare(eRender).ok_or_else(missing)?,
        };
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mut turn = if name.contains(SPARE[0]) { Some(Turn::new(open_raw(&client)?)) } else { None };
        // Without its own alarm, the raw way simply looks every few milliseconds.
        let (bell, wait) = if turn.is_some() { (Bell::new()?, 8) } else { (open(&client, 0)?, 200) };
        let writer: IAudioRenderClient = client.GetService()?;
        let size = client.GetBufferSize()?;
        let mut running = false;
        let mut looked = Instant::now();
        loop {
            if !running {
                match take(&mut []) {
                    Next::Play => {}
                    Next::Rest => continue,
                    Next::Stop => return Ok(false),
                }
            }
            if looked.elapsed() > Duration::from_secs(1) {
                looked = Instant::now();
                if to == To::Speakers && speakers().is_ok_and(|now| id_of(&now) != id_of(&device)) {
                    let _ = client.Stop();
                    return Ok(true);
                }
            }
            let room = size - client.GetCurrentPadding()?;
            if room > 0 {
                let data = writer.GetBuffer(room)?;
                let next = match &mut turn {
                    Some(t) => {
                        let size = t.shape.channels as usize * t.shape.bytes as usize;
                        t.fill(std::slice::from_raw_parts_mut(data, room as usize * size), take)
                    }
                    None => take(std::slice::from_raw_parts_mut(data as *mut i16, room as usize * 2)),
                };
                writer.ReleaseBuffer(room, 0)?;
                match next {
                    Next::Play => {}
                    Next::Rest => {
                        let _ = client.Stop();
                        running = false;
                        continue;
                    }
                    Next::Stop => {
                        let _ = client.Stop();
                        return Ok(false);
                    }
                }
            }
            if !running {
                client.Start()?;
                running = true;
            }
            bell.wait(wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_short_and_findable() {
        assert_eq!(short("Microphone (Steam Streaming Microphone)"), "Steam Streaming Microphone");
        assert_eq!(short("Speakers (Realtek(R) Audio)"), "Realtek(R) Audio");
        assert_eq!(short("CABLE Output (VB-Audio Virtual Cable)"), "CABLE Output");
        assert_eq!(short("Headset"), "Headset");
    }

    #[test]
    fn formats_are_understood() {
        let steam = [254, 255, 1, 0, 68, 172, 0, 0, 16, 177, 2, 0, 4, 0, 32, 0, 22, 0, 32, 0, 4, 0, 0, 0, 1, 0, 0, 0];
        assert_eq!(wave(&steam), Some(Shape { rate: 44100, channels: 1, bytes: 4 }));
        let mut float = steam;
        float[24] = 3;
        assert_eq!(wave(&float), None);
        assert_eq!(wave(&steam[..10]), None);
    }

    #[test]
    fn changing_the_speed_keeps_the_note() {
        let mut turn = Turn::new(Shape { rate: 44100, channels: 1, bytes: 4 });
        let mut at = 0;
        let mut out = Vec::new();
        for _ in 0..100 {
            let mut piece = vec![0u8; 441 * 4];
            turn.fill(&mut piece, &mut |p| {
                for pair in p.chunks_mut(2) {
                    pair.fill(((at as f64 * 480.0 * std::f64::consts::TAU / RATE as f64).sin() * 10000.0) as i16);
                    at += 1;
                }
                Next::Play
            });
            out.extend(piece.chunks(4).map(|b| i32::from_le_bytes(b.try_into().unwrap()) >> 16));
        }
        assert!((47_990..=48_010).contains(&at), "{at}");
        let ups = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((478..=481).contains(&ups), "{ups}");
        assert!(out.windows(2).all(|w| (w[0] - w[1]).abs() < 900), "a click");
    }
}

// The real sound devices. Nothing here is heard: the tone goes into the silent spare pair, or is very quiet.
// Run with: cargo test --test audio -- --ignored
use deskbridge_core::audio::{Devices, From, Next, RATE, To, Windows};
use std::time::{Duration, Instant};

const WINDOWS: Windows = Windows { mute_speakers: false };

fn tone(to: To, hertz: f32, loud: f32, seconds: f32) {
    let (start, mut at) = (Instant::now(), 0usize);
    WINDOWS.play(to, &mut |piece| {
        for pair in piece.chunks_mut(2) {
            let v = ((at as f32 * hertz * std::f32::consts::TAU / RATE as f32).sin() * loud * 32767.0) as i16;
            pair.fill(v);
            at += 1;
        }
        if start.elapsed().as_secs_f32() < seconds { Next::Play } else { Next::Stop }
    }).unwrap();
}

fn listen(from: From, seconds: f32) -> Vec<i16> {
    let (start, mut got) = (Instant::now(), Vec::new());
    WINDOWS.record(from, &mut |piece| {
        got.extend(piece.chunks(2).filter_map(|p| p.first().copied()));
        start.elapsed().as_secs_f32() < seconds
    }).unwrap();
    got
}

// How loud one single note is in a recording (0 to 1). Measured in short parts, because no two sound cards run equally fast.
fn strength(sound: &[i16], hertz: f32) -> f32 {
    let parts: Vec<f64> = sound.chunks_exact(RATE / 50).map(|part| {
        let (mut a, mut b) = (0f64, 0f64);
        for (i, v) in part.iter().enumerate() {
            let angle = i as f64 * hertz as f64 * std::f64::consts::TAU / RATE as f64;
            a += *v as f64 * angle.cos();
            b += *v as f64 * angle.sin();
        }
        (a * a + b * b).sqrt() * 2.0 / part.len() as f64 / 32767.0
    }).collect();
    (parts.iter().sum::<f64>() / parts.len().max(1) as f64) as f32
}

// Started by the test below. Windows counts programs that we start as our own sound, so the one that starts it plays the tone.
#[test]
fn child_records() {
    if std::env::var("DESKBRIDGE_CHILD").is_err() {
        return;
    }
    let mine = std::thread::spawn(|| tone(To::Speakers, 1100.0, 0.002, 2.5));
    std::thread::sleep(Duration::from_millis(500));
    let got = listen(From::Everything, 1.5);
    mine.join().unwrap();
    let (theirs, ours) = (strength(&got, 700.0), strength(&got, 1100.0));
    println!("{} samples, other app {theirs}, our own {ours}", got.len());
    assert!(theirs > 0.0005 && ours < theirs / 10.0);
}

#[test]
#[ignore]
fn the_spare_microphone_passes_sound_on() {
    let Some(name) = WINDOWS.spare() else { return println!("this computer has no spare microphone") };
    let player = std::thread::spawn(|| tone(To::Spare, 500.0, 0.25, 2.5));
    std::thread::sleep(Duration::from_millis(500));
    let got = listen(From::Spare, 1.5);
    player.join().unwrap();
    println!("{name}: {} samples, strength {}", got.len(), strength(&got, 500.0));
    assert!(strength(&got[got.len() / 3..], 500.0) > 0.1);
}

#[test]
#[ignore]
fn everything_but_our_own_sound_is_recorded() {
    let player = std::thread::spawn(|| tone(To::Speakers, 700.0, 0.002, 3.5));
    let me = std::env::current_exe().unwrap();
    let done = std::process::Command::new(me).args(["child_records", "--nocapture"]).env("DESKBRIDGE_CHILD", "1").status().unwrap();
    player.join().unwrap();
    assert!(done.success());
}

#[test]
#[ignore]
fn the_microphone_opens() {
    let got = listen(From::Mic, 1.0);
    println!("{} samples", got.len());
    assert!(got.len() > RATE / 2);
}

// Mutes the real speakers for a moment. If they were muted already, they stay that way.
#[test]
#[ignore]
fn speakers_can_be_muted_and_come_back() {
    let id = WINDOWS.speakers().unwrap();
    let before = WINDOWS.look(false).unwrap().muted;
    if WINDOWS.mute(&id, true) {
        assert!(WINDOWS.look(false).unwrap().muted);
        assert!(!WINDOWS.mute(&id, true));
        assert!(WINDOWS.mute(&id, false));
    }
    assert_eq!(WINDOWS.look(false).unwrap().muted, before);
    assert!(!WINDOWS.mute("no such speakers", true));
}

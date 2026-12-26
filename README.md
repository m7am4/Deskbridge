# Deskbridge

Share one mouse, keyboard, clipboard, files and sound between two Windows computers. Small, encrypted, no accounts and no internet servers.

**This is a test version.** Use the same version on both computers.

## Download

**[Download Deskbridge (ZIP)](https://github.com/m7am4/Deskbridge/archive/refs/heads/main.zip)** (0.6 MB, Windows 11)

Open the ZIP, then the **App** folder, then **Deskbridge.exe**. Press **Yes** to install it.

**Updating:** press **Update** at the bottom of the Deskbridge window, on both computers. It fetches the newest version from this page, closes, and opens again. Your pairing stays. Deskbridge only goes to the internet when you press that button. Versions before 0.8.0 do not have it: open the new ZIP once instead.

**Removing:** Windows Settings, Apps, Installed apps, Deskbridge.

[Direct link to Deskbridge.exe](https://github.com/m7am4/Deskbridge/raw/main/App/Deskbridge.exe). Some networks block this one. If it fails, use the ZIP.

The app is not signed, so Windows may show a "protected your PC" box. Press **More info**, then **Run anyway**.

## Pair two computers

1. Open Deskbridge on both computers, on the same Wi-Fi or router.
2. Press **Yes** to the firewall question. It opens private networks only.
3. On one computer, press **Show a code**.
4. On the other, choose the first computer in the list, type the code and press **Connect**.

Not working? Press **Fix connection** on both computers. It says what is wrong and how to fix it.

## Use the mouse and keyboard

1. In the window, drag the other computer's screen to where it stands: left, right, above or below. The other computer follows by itself.
2. Push the mouse past that edge. The keyboard goes with it.

| Keys (left Alt) | What they do |
| --- | --- |
| Ctrl + Alt + S | Switch computers |
| Ctrl + Alt + L | Keep the mouse on one screen |
| Ctrl + Alt + Esc | Emergency: always gives control back |

If the connection drops, control comes back by itself and held keys are released.

Windows does not let a normal app control administrator windows, the "Do you want to allow this app" question, the lock screen or the sign-in screen. Use that computer's own mouse and keyboard there.

## Copy, paste and send files

- Copy text, a picture or files on one computer and paste on the other. Files are fetched when you paste them in a folder.
- Or drop files on the Deskbridge window, or press **Send files**. They arrive in the other computer's Downloads folder. Nothing is ever replaced.
- Text arrives without its formatting.
- What password managers mark as private is not shared.
- Pasting copied files works in folders and on the desktop. Some apps, such as chat apps, only accept files that are already on that computer: send them first.

## Sound

- **Hear the other computer:** turn this on at the computer where you want to listen. The other computer is muted meanwhile, so nothing is heard twice, and gets its sound back when you turn this off. Want both? Unmute it by hand. If both computers listen to each other, neither is muted.
- **Use this microphone:** turn this on at the computer with the microphone. In the app on the other computer, such as Discord, choose the microphone that Deskbridge names. The switch goes off by itself when you press Pause or restart Deskbridge.
- The other computer needs a spare microphone for this, because Windows does not let a normal app add one. Steam brings one along (**Steam Streaming Microphone**), and [VB-CABLE](https://vb-audio.com/Cable/) is another: install it on the computer where the voice should arrive. Deskbridge says so when there is none.
- Both start switched off. Sound is encrypted like everything else and never saved.
- Expect a short delay, about a tenth of a second. It is fine for calls, music and most games, but not for making music.

Closing the window keeps Deskbridge running next to the clock. Right-click its icon to pause or quit.

## Safety

- All traffic is encrypted, and only the paired computer is accepted.
- A code works once, for 3 minutes, with 5 tries.
- The app keeps no log and never saves what you type.

## Build it yourself

- Test: `cargo test`, and `cargo test --test clipboard -- --ignored` for the real clipboard, `cargo test --test audio -- --ignored` for the real sound devices
- Build: `cargo build --release`
- Try two copies on one computer: `Deskbridge.exe --test 1` and `Deskbridge.exe --test 2`

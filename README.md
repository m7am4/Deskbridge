# Deskbridge

Share one mouse and keyboard between two Windows computers. Small, encrypted, no accounts and no internet servers.

**This is an early test version (stage 2 of 5).** It connects two computers and shares one mouse and keyboard. Use the same version on both.

## Download

**[Download Deskbridge (ZIP)](https://github.com/m7am4/Deskbridge/archive/refs/heads/main.zip)** (0.4 MB, Windows 11, nothing to install)

Right-click the ZIP, choose **Extract All**, then open **Deskbridge.exe** in the **App** folder.

[Direct link to Deskbridge.exe](https://github.com/m7am4/Deskbridge/raw/main/App/Deskbridge.exe). Some networks block this one. If it fails, use the ZIP.

The app is not signed, so Windows may show a "protected your PC" box. Press **More info**, then **Run anyway**.

## Pair two computers

1. Open Deskbridge on both computers, on the same Wi-Fi or router.
2. Press **Yes** to the firewall question. It opens private networks only.
3. On one computer, press **Show a code**.
4. On the other, choose the first computer in the list, type the code and press **Connect**.

Not working? Press **Fix connection** on both computers. It says what is wrong and how to fix it.

## Use the mouse and keyboard

1. In the window, choose where the other computer stands: Left, Right, Above or Below. The other computer follows by itself.
2. Push the mouse past that edge. The keyboard goes with it.

| Keys (left Alt) | What they do |
| --- | --- |
| Ctrl + Alt + S | Switch computers |
| Ctrl + Alt + L | Keep the mouse on one screen |
| Ctrl + Alt + Esc | Emergency: always gives control back |

If the connection drops, control comes back by itself and held keys are released.

Windows does not let a normal app control administrator windows, the "Do you want to allow this app" question, the lock screen or the sign-in screen. Use that computer's own mouse and keyboard there.

## Safety

- All traffic is encrypted, and only the paired computer is accepted.
- A code works once, for 3 minutes, with 5 tries.
- The app keeps no log and never saves what you type.

## Stages

1. Connection and pairing
2. Mouse and keyboard (this version)
3. Clipboard
4. Design and tray icon
5. Files

## Build it yourself

- Test: `cargo test`
- Build: `cargo build --release`
- Try two copies on one computer: `Deskbridge.exe --test 1` and `Deskbridge.exe --test 2`

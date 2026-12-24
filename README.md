# Deskbridge

Share one mouse and keyboard between two Windows computers. Small, encrypted, no accounts and no internet servers.

**This is an early test version (stage 1 of 5).** It pairs and connects two computers. It does not move the mouse yet.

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

## Safety

- All traffic is encrypted, and only the paired computer is accepted.
- A code works once, for 3 minutes, with 5 tries.
- The app keeps no log.

## Stages

1. Connection and pairing (this version)
2. Mouse and keyboard
3. Clipboard
4. Design and tray icon
5. Files

## Build it yourself

- Test: `cargo test`
- Build: `cargo build --release`
- Try two copies on one computer: `Deskbridge.exe --test 1` and `Deskbridge.exe --test 2`

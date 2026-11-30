# TeazPlay

AirPlay screen-mirroring receiver for Windows. Mirror your iPhone, iPad or Mac to your PC:
when a device connects, a window with the device's aspect ratio opens and shows its screen.

- **Screen mirroring**
- **Sound** from the device, controlled by the device's volume buttons
- **Access control:** open, on-screen 4-digit code, or password
- **Auto-update** from GitHub Releases (asks before installing; can be turned off)

## Install

Download `TeazPlay_x.y.z_x64-setup.exe` from the [latest release](../../releases/latest) and run it.
Keep **"Allow TeazPlay through Windows Firewall"** checked during setup, or Apple devices won't be able to connect.

Then on your Apple device open **Control Center → Screen Mirroring** and pick TeazPlay.

**Troubleshooting**
- *Receiver not listed:* PC and device must be on the same network. If Windows set the network to *Public*, either switch it to *Private* (Settings → Network → Properties) or allow TeazPlay for public networks in Windows Firewall.
- Logs: `%LOCALAPPDATA%\app.teazplay.receiver\logs\`

## Development

Requirements: [Rust](https://rustup.rs) (stable, MSVC toolchain, which needs the Visual Studio 2022 Build Tools with C++), Node.js 22+, and [MSYS2](https://www.msys2.org) (`winget install MSYS2.MSYS2`).

Build the minimal FFmpeg once per machine. It takes a few minutes, ends up in `src-tauri/third_party/ffmpeg` (git-ignored), and is statically linked into the app:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-ffmpeg.ps1
```

Then:

```sh
npm install
npm run tauri dev        # run with hot reload
cd src-tauri && cargo test
npm run tauri build -- --config src-tauri/tauri.ci.conf.json   # local installer without updater signing
```

Main folders:

```
src/                    Frontend (vanilla TS): HTML pages and scripts for each window
src-tauri/src/          Rust app: tray, windows, settings, updater, audio output
src-tauri/src/airplay/  AirPlay protocol: RTSP, pairing, FairPlay, mirroring, audio, mDNS
scripts/                FFmpeg build scripts
```

## Privacy

TeazPlay collects no data. The only internet connection is the optional update check to GitHub. See [PRIVACY.md](PRIVACY.md).

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). TeazPlay contains code from [UxPlay](https://github.com/FDH2/UxPlay) (playfair, GPL-3.0) and follows the protocol work of UxPlay, RPiPlay and shairport-sync.

TeazPlay statically links [FFmpeg](https://ffmpeg.org) 9.0.3 (LGPL-2.1-or-later). The build options are in `scripts/build-ffmpeg.sh`, and the license text is installed to the `licenses` folder of the installation directory.

AirPlay, iPhone, iPad and Mac are trademarks of Apple Inc. TeazPlay is not affiliated with or endorsed by Apple.

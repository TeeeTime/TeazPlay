# TeazPlay

AirPlay screen-mirroring receiver for Windows. Mirror your iPhone, iPad or Mac to your PC:
when a device connects, a window with the device's aspect ratio opens and shows its screen.

- **Screen mirroring** (H.264, hardware-decoded via WebCodecs in WebView2)
- **Sound** from the device (AAC-ELD, decoded with a built-in minimal FFmpeg), with the device's volume buttons controlling the volume
- **TV-like behavior:** one device at a time; a new device takes over from the previous one
- **Access control:** open, on-screen 4-digit code, or password
- **Tray app** with optional start on sign-in
- **Auto-update** from GitHub Releases (asks before installing; can be turned off)
- No Apple Bonjour service required (built-in mDNS responder)

## Install

Download `TeazPlay_x.y.z_x64-setup.exe` from the [latest release](../../releases/latest) and run it.
Keep **"Allow TeazPlay through Windows Firewall"** checked during setup, or Apple devices won't be able to connect.

Then on your Apple device open **Control Center → Screen Mirroring** and pick TeazPlay.

**Troubleshooting**
- *Receiver not listed:* PC and device must be on the same network. If Windows set the network to *Public*, either switch it to *Private* (Settings → Network → Properties) or allow TeazPlay for public networks in Windows Firewall.
- Logs: `%LOCALAPPDATA%\app.teazplay.receiver\logs\`

## Development

Requirements: [Rust](https://rustup.rs) (stable, MSVC toolchain, which needs the Visual Studio 2022 Build Tools with C++), Node.js 22+, [MSYS2](https://www.msys2.org) (`winget install MSYS2.MSYS2`), and WebView2 (preinstalled on Windows 10/11).

Build the minimal FFmpeg once per machine. It takes a few minutes, ends up in `src-tauri/third_party/ffmpeg` (git-ignored), and is statically linked into the app:

```powershell
powershell -ExecutionPolicy Bypass -File scriptsuild-ffmpeg.ps1
```

Then:

```sh
npm install
npm run tauri dev        # run with hot reload
cd src-tauri && cargo test   # protocol tests (incl. an end-to-end simulated iOS client)
npm run tauri build -- --config src-tauri/tauri.ci.conf.json   # local installer without updater signing
```

### Project layout

```
src/                       Frontend (vanilla TS): settings, viewer (WebCodecs), access-code windows
src-tauri/src/airplay/     AirPlay protocol: RTSP, pairing, FairPlay, mirroring stream, mDNS
src-tauri/src/viewer.rs    Bridges video to the viewer window (binary IPC channel), window sizing
src-tauri/src/app.rs       Tray, windows, settings, commands
src-tauri/src/updater.rs   Update checks against GitHub Releases
src-tauri/windows/hooks.nsh  Installer: firewall page, uninstall cleanup
src-tauri/src/airplay/audio.rs  Audio: RTP, decryption, AAC decoding (via native/teaz_audio.c + FFmpeg)
src-tauri/src/audio_out.rs Speaker output (WASAPI via cpal) with a small jitter buffer
src-tauri/vendor/          Vendored playfair (FairPlay) code from UxPlay, see vendor/README.md
scripts/build-ffmpeg.*     Builds the minimal static FFmpeg (AAC decoder + resampler only)
assets/                    App icon master (SVG) and the original artwork
```

## Releases & CI

- **CI** (`.github/workflows/ci.yml`) runs on every pull request and push to `main`: frontend type-check/build, `cargo fmt`, `clippy`, `cargo test`, and builds an installer, which is uploaded as a workflow artifact.
- **Release** (`.github/workflows/release.yml`) runs when a `v*` tag is pushed. It runs CI, takes the version from the tag, builds the signed update artifacts and publishes a GitHub Release with the `setup.exe` and `latest.json`.

```sh
git tag v0.1.0
git push origin v0.1.0
```

### One-time setup: updater signing (required)

Tauri only installs updates that are signed with your private key. The matching public key is embedded in the app.

1. Generate a key pair (choose a password when prompted):
   ```sh
   npx tauri signer generate -w ~/.tauri/teazplay.key
   ```
2. Put the contents of `~/.tauri/teazplay.key.pub` into `plugins.updater.pubkey` in `src-tauri/tauri.conf.json` (it is public and committed).
3. In GitHub go to **Settings → Secrets and variables → Actions → Secrets** and add `TAURI_SIGNING_PRIVATE_KEY` (contents of `~/.tauri/teazplay.key`) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
4. **Back up the private key and password.** If they are lost, installed copies can no longer be updated automatically.

The release workflow sets the update URL from the repository name, so no file needs to be edited.

### Optional: Windows code signing (Azure Trusted Signing)

Releases are currently not Authenticode-signed, so SmartScreen shows "Unknown publisher" on first install. The release workflow includes an inactive Azure Trusted Signing step. The instructions for enabling it are in the comments in `release.yml`.

## Code signing policy

Updates are signed with the project's updater key. Windows installers are currently unsigned.

## Privacy

TeazPlay collects no data. The only internet connection is the optional update check to GitHub. See [PRIVACY.md](PRIVACY.md).

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). TeazPlay contains code from [UxPlay](https://github.com/FDH2/UxPlay) (playfair, GPL-3.0) and follows the protocol work of UxPlay, RPiPlay and shairport-sync.

TeazPlay statically links [FFmpeg](https://ffmpeg.org) 9.0.3 (LGPL-2.1-or-later), built from the unmodified release source with only the AAC decoder and libswresample enabled. The exact build options are in `scripts/build-ffmpeg.sh`. The license text and build information are installed to the `licenses` folder of the installation directory.

AirPlay, iPhone, iPad and Mac are trademarks of Apple Inc. TeazPlay is not affiliated with or endorsed by Apple.

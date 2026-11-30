# Privacy Policy

_Last updated: 2026-11-30_

TeazPlay is an AirPlay screen-mirroring receiver that runs entirely on your PC.

## What TeazPlay does not do

- It does **not** collect, store or send any personal data, usage statistics, crash reports or telemetry.
- Mirrored screen content and audio are received from devices on your local network and shown on this PC only. They are **never recorded, stored or forwarded** anywhere.

## Network connections

| Connection | Purpose | Can be turned off |
|---|---|---|
| Local network: mDNS/Bonjour (UDP 5353) | Announces the receiver so Apple devices can find it | No (required for AirPlay) |
| Local network: AirPlay (TCP 7000 and dynamic ports) | Receives the mirroring stream from devices you connect | No (required for AirPlay) |
| Internet: `github.com` / `objects.githubusercontent.com` | Update check: downloads `latest.json` with the latest version number, and the installer when you agree to update | Yes: Settings → "Check for updates automatically" |

The update check is a plain HTTPS download. Like any web request, it reveals your IP address and a generic user agent to GitHub. TeazPlay sends no identifiers or other data with it. See [GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement).

In short: this program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

## Data stored on your PC

TeazPlay stores the following in `%APPDATA%\app.teazplay.receiver\`:

- `settings.json`: your settings, including the receiver password if you set one (stored in plain text).
- `identity.json`: a random receiver ID and pairing key, so Apple devices recognize this receiver after a restart.
- Log files in `%LOCALAPPDATA%\app.teazplay.receiver\logs\`, which contain connection events (device names and IP addresses on your local network) for troubleshooting.

The uninstaller can remove this data ("Delete the application data").

## Changes to your system

The installer optionally (opt-out checkbox) adds a Windows Firewall rule named "TeazPlay AirPlay Receiver" for Private/Domain networks. "Start with Windows" adds an entry under `HKCU\...\CurrentVersion\Run` only when you enable it. Both are removed when you uninstall TeazPlay.

<div align="center">

<img src="icons/icon.png" width="110" alt="Oxitrack" />

# Oxitrack

**Lightweight native Telegram presence & typing activity tracker built in Rust + Slint.**

Track when selected Telegram users go online or offline, measure session durations, log real-time chat actions (typing, recording voice/video notes, sending files/stickers), and stay connected with built-in WebSocket bypass, SOCKS5, or HTTP proxies.

[English](README.md) · [Русский](README.ru.md) · [Report a Bug](https://github.com/Timon2306/oxitrack/issues)

</div>

---

## Features

- **Online / Offline History** — records every `Online` and `Offline` transition into a persistent local SQLite database (`oxitrack.db`) with exact timestamps, session duration, and daily totals.
- **Chat Activity Logging** — tracks live and logged actions (`typing`, `recording voice`, `recording video note`, `uploading photo/video/file`, `choosing sticker`) in direct messages and shared groups, noting which chat each action happened in.
- **Smart User Discovery** — pick people directly from your Telegram chats & contacts list, search by `@username`, or look up cached accounts by numeric user ID.
- **Built-in WebSocket Bypass & Proxies** — connect directly, route through `SOCKS5` / `HTTP CONNECT`, or enable the built-in **WebSocket bypass** (`wss://kws*.web.telegram.org/apiws`) without needing external VPNs or proxies.
- **Lightweight Background Mode** — native Slint UI with low memory footprint (downloads only tiny user avatars — no media/files), system tray minimization, optional desktop notifications, and OS autostart (`Windows` Registry, `Linux` XDG `.desktop`, `macOS` LaunchAgent).
- **Export Logs** — one-click export of filtered or complete activity logs to `.csv` or `.json` in your Downloads folder.
- **Multilingual UI** — English, Русский, Українська.

## Limitations (Telegram MTProto Rules)

1. **User Account Required:** Bot tokens cannot receive `UserStatus` or typing updates; Oxitrack uses standard MTProto user login (`Phone + Code`, `QR code`, `2FA`) with your own keys from [my.telegram.org](https://my.telegram.org).
2. **Privacy Settings:** If a contact hides their Last Seen status (`Recently`, `Last week`, `Last month`, `Hidden`) — or if your own account hides Last Seen — Telegram does not transmit exact online/offline timestamps.
3. **Numeric User IDs:** MTProto only allows resolving a numeric ID if your session has already encountered that user in a dialog, contact list, or shared group. Use `@username` for unknown public accounts.

## Quick Start

1. Obtain `api_id` and `api_hash` at [my.telegram.org](https://my.telegram.org).
2. Launch **Oxitrack** (configure **Proxy / Bypass** first if Telegram is restricted in your network).
3. Sign in via phone number or QR code.
4. Click **`+ Add`** to pick users from your chats or search by `@username` / ID.

## Building from Source

```bash
git clone https://github.com/Timon2306/oxitrack.git
cd oxitrack
cargo build --release
```

### Linux Build Dependencies

```bash
sudo apt-get install -y build-essential pkg-config \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-dev libxcb1-dev \
  libfontconfig1-dev libfreetype6-dev libgtk-3-dev libayatana-appindicator3-dev \
  libdbus-1-dev libssl-dev
```

## License

[MIT](LICENSE) © 2026 [Timon2306](https://github.com/Timon2306)

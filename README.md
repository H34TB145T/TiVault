<p align="center">
  <img src="public/assets/tivault-wordmark.png" width="260" alt="TiVault" />
</p>

<p align="center">
  A private desktop vault that stores your files in your own Telegram Saved Messages.
</p>

## What is TiVault?

TiVault is a free, open-source app for Windows, macOS, and Linux. It uploads files to your own Telegram account, keeps a local catalogue of them, and can optionally encrypt files before upload.

| You get | What it means |
| --- | --- |
| Your Telegram account | Files are sent to your Saved Messages, not a TiVault server. |
| Large-file support | Files are streamed in 1 GB chunks and rebuilt automatically. |
| Optional encryption | Files can be encrypted locally before they leave your computer. |
| Cross-platform app | Native desktop builds for macOS, Windows, and Linux. |

```mermaid
flowchart LR
    A[Your computer] -->|Upload, optionally encrypted| B[TiVault]
    B -->|Chunks + recovery manifest| C[Your Telegram Saved Messages]
    C -->|Download and verify| B
    B --> D[Your restored file]
```

## Start here

1. Download TiVault from [Releases](../../releases).
2. Open **Accounts → Connect account**.
3. Create a Telegram application at [my.telegram.org](https://my.telegram.org/) and enter its API ID and API hash.
4. Upload a file or folder. TiVault handles chunking, progress, and verification.
5. Export and store your recovery key somewhere safe.

> TiVault is alpha software. Start with non-critical files and test recovery before relying on it.

## Main features

| Area | Included |
| --- | --- |
| Files and folders | Drag and drop, folder upload/download, create folders, rename, move, copy, favorites, tags, sorting, and duplicate detection. |
| Transfers | Upload/download queue, pause, resume, retries, FLOOD_WAIT handling, speed/progress reporting, and notifications. |
| Viewing | Local previews and thumbnails for images, videos, audio, PDFs, text, and supported documents. |
| Privacy | Optional XChaCha20-Poly1305 encryption, recovery key, OS Keychain storage, app lock, and local-only preview cache. |
| Recovery | Telegram manifest scan, recovery test wizard, vault health checks, and Recycle Bin. |
| Sharing | Send a readable file or folder copy to a confirmed Telegram user or chat. |
| Devices | Automatic incremental catalogue sync, resumable scans, and encrypted recovery-key linking. |
| Disk space | Storage breakdown, clear-cache control, and upload-space checks before queuing and chunking. |

## Use the same vault on another device

1. Use this version of TiVault on both devices and connect the **same Telegram account**.
2. Open **Storage & sync**. The first scan runs in batches; later scans fetch new changes while the app is open and unlocked.
3. For encrypted files and organization changes, choose **Show account sync key** on an already working device, then connect that key on the second device. TiVault verifies it against Telegram metadata before accepting it. Keep it private.
4. Files appear in the second device's catalogue without downloading their contents. Open or download a file when needed.

Uploads, renames, moves, copies, favorites, tags, folders and Recycle Bin changes can sync. Changes to the same field use the latest Telegram message. This is eventual sync, not a shared-drive lock: wait for both devices to be up to date before conflicting edits or permanent deletion. Existing files encrypted with different device keys are not automatically re-encrypted into one key.

**Storage & sync** separates cloud file size from preview cache, temporary chunks, browser staging, catalogue/session data and free disk space. Clearing cache does not delete originals, completed downloads or Telegram files. Upload checks include concurrent chunk reservations and a 256 MiB safety margin; other applications can still consume disk space during a transfer.

## Security and recovery

| Item | Where it lives |
| --- | --- |
| Telegram files | Your Telegram Saved Messages |
| Telegram API hash and recovery key | macOS Keychain, Windows Credential Manager, or Linux Secret Service |
| Catalogue, session, and transfer history | Private local application data |
| Preview cache | Local disk; clear it anytime in Settings |

- Encryption is optional. When enabled, TiVault encrypts the file locally before uploading it.
- The recovery key is essential for encrypted files. Keep an offline backup.
- Deleting a file first moves it to the Recycle Bin. Telegram chunks are deleted only after permanent deletion or the selected retention period.
- Sharing an encrypted vault file creates a separately readable Telegram copy after confirmation. It never shares the recovery key.

Never post your API hash, login code, two-step password, Telegram session, or recovery key in an issue.

## Important limits

TiVault does not impose an application-level maximum file size, but it cannot bypass Telegram limits, network speed, disk space, account limits, or rate limits. Large files are streamed in 1 GB chunks to keep temporary disk use bounded. Telegram may slow a transfer or return `FLOOD_WAIT`; TiVault waits and retries rather than bypassing those controls.

TiVault is not affiliated with Telegram. Use it in accordance with Telegram's terms and local law.

## Install notes

| Platform | Install |
| --- | --- |
| macOS | Drag **TiVault** to Applications. Because alpha builds are not Apple-notarized, Control-click → **Open** on first launch if needed. |
| Windows | Run the NSIS installer. Verify the release checksum before choosing **More info → Run anyway** in SmartScreen. |
| Linux | Use the `.deb`, `.rpm`, or AppImage package. For AppImage: `chmod +x TiVault*.AppImage`. |

Installers are signed for TiVault's updater and include published SHA-256 checksums, but they are not commercially code-signed or Apple-notarized.

## Build from source

Requirements: Node.js 20+, Rust stable, and the platform dependencies listed in the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
npm install
npm run desktop:dev
```

```bash
# Verify
npm run build
npm test
cargo test --manifest-path src-tauri/Cargo.toml

# Build a desktop bundle
npm run desktop:build
```

## Project guide

| Need | Read |
| --- | --- |
| Security model | [docs/SECURITY.md](docs/SECURITY.md) |
| How the app works | [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) |
| Signed updates | [docs/UPDATES.md](docs/UPDATES.md) |
| License | [MIT License](LICENSE) |

## License

MIT © 2026 TiVault contributors.

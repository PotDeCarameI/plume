<div align="center">

<img src="assets/plume.svg" width="88" alt="Plume">

# Plume

Ultra-light screen sharing for Windows. One `.exe` to share, any browser to watch.

[Download](https://github.com/PotDeCarameI/plume/releases/latest) · [Français](README.fr.md)

<img src="assets/screenshot.png" width="820" alt="Plume before and during a share">

</div>

## Usage

1. Start `Plume.exe`, pick a screen or a window, click **Start sharing**.
2. On first launch, accept the Windows Firewall prompt.
3. Send the link, or have the QR code scanned.

While sharing: pause (`Ctrl` + `Shift` + `F9` from any application), mute, and change the source or the sound without changing the link. The interface follows the Windows language; you can switch it in the settings.

Closing the window keeps Plume running next to the clock: click its icon to bring it back, right-click to quit. **Keep Plume running** in the settings turns this off.

On a local network it just works. For remote viewers, choose one:

- turn on **Reachable from the Internet**: Plume opens port 8787 (TCP and UDP) on the router through UPnP and closes it when you stop;
- forward that port to the PC yourself;
- use Tailscale on both sides (replace the address in the link with the Tailscale IP), the only option if your provider shares your IP (CGNAT).

## Sound

Plume shares the sound of **a single application**, never the whole PC: a Discord call does not end up in the stream.

- Shared window: the sound of its application is picked by default.
- Whole screen: no sound by default, pick the application under **Sound**.
- **Boost quiet sound** (settings, on by default) raises quiet applications by up to 18 dB, without clipping and without touching those that are already loud.
- Browsers: Windows cannot separate tabs, so the sound of every tab is shared.

For viewers: volume up to 300%, mute (`M`), full screen (`F`) and mini player (`P`). The browser may require a click on "Turn sound on".

## Updates

On launch, Plume looks for the latest GitHub release, checks its SHA-256 digest and replaces the exe. The new version is used the next time you start it. To turn this off, set the environment variable `PLUME_NO_UPDATE=1`.

## Why it is light

| Step | Technique |
|---|---|
| Capture | Windows Graphics Capture: a frame only when the screen changes |
| Scaling, NV12 | GPU video processor, no copy to system memory |
| Encoding | Hardware H.264 through Media Foundation (NVENC, AMF, Quick Sync), once for all viewers |
| Sound | Per-process WASAPI and Opus at 96 kbit/s, almost nothing during silence |
| Sending | WebRTC (`str0m`), one thread and one socket, Windows cryptography |
| No viewers | GPU released, threads asleep |

Bitrate and frame rate follow the slowest remote viewer's connection. If sending falls behind, Plume skips frames instead of building up latency.

## Limits

- Sound needs Windows 10 version 2004 or later.
- A hardware H.264 encoder is required (no software fallback).
- Upload is multiplied by the number of viewers (10 at most).
- The video is encrypted, but the page and the key travel over HTTP: someone intercepting the network could see the link. The link changes with every share.

## Development

    cargo build --release
    cargo test
    node tests/e2e/run.mjs target/release/plume.exe                     # latency, colours, smoothness
    node tests/e2e/run.mjs target/release/plume.exe --lien 6000,1500    # remote viewer, bandwidth drop
    node tests/e2e/run.mjs target/release/plume.exe --son               # stereo, isolation from other apps
    node tests/e2e/run.mjs target/release/plume.exe --son --puis Parasite --rafale    # source changed every second

Rust GNU + MinGW-w64 (WinLibs, with CMake and Ninja; `CMAKE_GENERATOR=Ninja`) is enough (including `windres` for the icon), no Visual Studio needed. Without a window: `plume --console --source 0 --qualite 2` (`PLUME_LOG=1` for diagnostics). Code comments are in French.

## Credits

[Geist](https://github.com/vercel/geist-font) typeface (OFL 1.1) and [Lucide](https://lucide.dev) icons (ISC), licences in `assets/`.

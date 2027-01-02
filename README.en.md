# Toma

[Português](README.md) · [English](README.en.md) · [Español](README.es.md)

A video and audio recorder for Windows, written in Rust with a GPUI interface. The name comes from the Portuguese word for a film take: every recording is a take, with video and sound on separate tracks so you can edit later without losing anything.

Current version: **1.6.0**

![Toma recording screen](https://github.com/harleybong/toma/releases/latest/download/toma-gravar.png)

*Image from the project's approved interface preview, in the same visual direction as the app.*

## What it does

- Records video from any Windows camera, including a phone connected through the Windows Virtual Camera (for example a Galaxy S25+), a regular webcam, and the NVIDIA Broadcast virtual camera. It also receives the direct phone camera over the local network in H.265 or H.264, paired by QR or a 6 digit code, with an option to keep the pairing so the phone reconnects with no new code, and no Windows Virtual Camera involved.
- Records each audio source on its own lossless FLAC track inside an MKV file: a ready to watch mix track, the guitar track, the raw voice track, and, when used, the NVIDIA Broadcast processed voice track.
- Encodes video in hardware with NVIDIA NVENC, AMD AMF or Intel Quick Sync, H.264 and H.265 where the computer supports it, really testing each one on launch and automatically choosing the best available. A saved manual choice is respected when it still works; with no hardware, software x264 or x265 fallback with a notice.
- Shows a live preview and a vertical mixer with faders, peak meters with clipping warnings, and per track mute.
- Per track audio monitoring, off by default, with its own volume, so you can hear yourself while recording.
- Voice clarity with AI isolation in the mix and the monitor, adjustable amount, raw track intact and guitar outside the processing.
- A recordings library with search, sorting, track details, open, show in folder, rename, and delete.
- Asks for the recording name when you stop, if you want, or uses an automatic name with date and time.
- Only shows devices that are actually connected. Plug one in and it appears without restarting. Unplug it and it disappears from the mixer, the sources panel, and Settings, with its name in the status bar. The Refresh sources button, in the sources panel and the mixer, re-enumerates guitar, voice, output, and camera right away and shows what it found.
- Tuner in its own tab, chromatic or by tuning: acoustic standard, half step down, whole step down, Drop D, DADGAD, Open G, and electric standard. Target string by tapping it or automatic, deviation in cents against the target string, needle with a green zone, adjustable A4 reference, reading the Tank-G input without touching the tracks, with or without recording.
- Take studio: countdown and metronome in the monitor only, numbered takes with mark good, markers that become MKV chapters, export MP4 ready to post with silence cut and vertical, guided gain calibration, global shortcut and pedal, framing guides and mirror in the preview only, and verified backup with SHA-256.
- Free window, with maximize and full screen.
- Three languages: Portuguese, English, and Spanish, following the system with a manual option in Settings.
- Its own installer, in the three languages, which asks whether to install for the current user only or for all users of the computer.
- Updates from GitHub with download inside the app itself.

## Faithful Tank-G signal

Toma treats the M-VAVE Tank-G pedal as a real guitar interface:

- Native capture at 44.1 kHz and 24 bits, from the pedal to the file, with no Windows resampling.
- WASAPI exclusive mode when Windows accepts it, with an on screen notice when it falls back to shared mode. Never unexplained silence.
- Loopback off while recording, so computer playback does not leak into the guitar track.
- No voice enhancement and no correction EQ in the guitar path. The goal is USB sound as close as possible to the pedal's analog output.
- Peak meter with a target zone between -12 and -6 dB and a red clipping warning.
- Recognizes the pedal by the name Windows gives it, including USB-Audio, with a manual selector in the audio settings if automatic matching misses.

## Voice clarity with AI isolation

Voice clarity has two models of the same RNNoise algorithm to compare on your voice: RNNoise Rust, the `nnnoiseless` port, and original RNNoise, the FiltroVoz C code with its weights. Both under the BSD-3-Clause license, embedded model, running locally with no account and no network to isolate the voice from room noise, with presence and light compression after suppression. It acts only on the voice in the mix and the monitor, with adjustable amount in the mixer and in audio settings. The raw microphone track stays intact for later editing and the Tank-G never goes through it. When the voice comes from NVIDIA Broadcast, which already processes and isolates it, clarity pauses on its own so two isolations do not stack. Algorithm latency is 10 ms on the Rust model and 20 ms on the original: in the monitor it adds to the listening path and, in the file mix, it is compensated so the voice does not lag behind the guitar.

## NVIDIA Broadcast on voice only

If you use NVIDIA Broadcast, Toma detects its official virtual devices by name and offers the processed voice and the Broadcast camera as sources. Only the voice goes through Broadcast, never the guitar, so the AI does not try to clean up the pedal. Raw and processed voice stay on separate tracks, and the mix uses the processed one. Turning effects on and off still happens inside the NVIDIA app.

## How to download

On this repository's releases page, download version 1.6.0:

- `Toma-1.6.0.zip`: the complete package, with the installer, the app, and FFmpeg. Extract the whole zip into a folder and open `Toma-Instalador.exe`.
- `Toma-1.6.0-instalador.exe`: the installer on its own. It looks for `Toma.exe` and `ffmpeg.exe` next to it, so for most people the complete zip is the right path.

![Toma installer](https://github.com/harleybong/toma/releases/latest/download/toma-instalador.png)

*Image from the approved installer preview.*

Requirements: 64 bit Windows 10 or 11. An NVIDIA card with NVENC is optional and recommended to encode without loading the CPU.

## How to use

1. Connect the camera or phone, the Tank-G, and the microphone. They appear in the source lists on their own.
2. On the Record screen, pick the video source on the left and check the meters in the mixer on the right. Play a chord and speak into the microphone: guitar peaks sit well between -12 and -6 dB.
3. If automatic matching swaps the roles, use the Set as guitar input and Set as voice input buttons in the audio settings.
4. Press Record, or Ctrl+R. Press again to stop. The MKV file goes to the recordings folder, with a date and time name or the name you type.
5. In the Library, open the recording in your player or editor. The separate tracks are inside the MKV: mix, guitar, and voice, each named after the real device.

Quick tips:

- For zero latency monitoring, plug your headphones straight into the Tank-G. Monitoring through Toma lets you hear the mix, but it goes through the computer and has a small delay.
- If the preview looks dark, check that the phone camera is streaming. Toma records the frames the camera delivers, even in low light, and only warns when the image stays practically black for several seconds.
- The loopback switch in Toma is a recording preference and does not change the state stored inside the pedal. The pedal itself, or its own app, is what really turns Tank-G loopback on and off.

## Privacy

No account, no telemetry, no tracking. Toma does not send your recordings or usage data anywhere. The only network it uses is the GitHub update check, when you ask for it. Everything else happens on your computer.

## Building

You need stable Rust and Windows to build the full app. The testable core builds on any system.

```powershell
cargo test -p toma-core
cargo build --release
```

The executables land in `target\release`: `Toma.exe` and `Toma-Instalador.exe`. To record, `ffmpeg.exe` must sit next to `Toma.exe`. Download an official FFmpeg build for Windows from https://www.gyan.dev/ffmpeg/builds/ and copy `ffmpeg.exe` next to the app. The installer expects the same layout: `Toma.exe`, `ffmpeg.exe`, and `LEIA-ME.txt` next to it, and copies everything to the chosen scope folder.

FFmpeg is a separate project with its own license. This repository does not redistribute its code; release packages include the unmodified official executable.

## Support

If Toma is useful to you, you can support the project on Ko-fi: https://ko-fi.com/harleynascimento

## License

MIT. See the [LICENSE](LICENSE) file.

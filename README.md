# Audio Path

Lightweight sender/receiver prototype for Atmos-preserving raw stream transport.

The MVP targets raw `.eac3` Dolby Digital Plus / Atmos JOC files. The sender serves the original compressed stream and an `.m3u` playlist. The receiver can run as Electron or H5: paste the stream URL, play it, and record raw bytes.

## Current Capabilities

- Rust sidecar indexes raw E-AC-3 frame boundaries.
- Rust sidecar serves a selected file over HTTP with range support.
- Sender generates a simple `.m3u`.
- Receiver UI supports Electron and browser/H5 mode.
- H5 receiver can play a stream URL and start/stop a raw browser recording.
- Time range extraction exists for raw `.eac3` files through the sidecar.

## Important Boundary

Atmos object metadata is preserved only on the raw compressed path.

Good path:

```text
.eac3 source -> HTTP stream -> receiver raw recording -> .eac3 clip
```

Not Atmos-preserving:

```text
system speaker output / WASAPI loopback -> PCM recording
```

## Build Sidecar

```powershell
cargo build -p audio-sidecar
```

## Run Sender Without Electron

```powershell
.\target\debug\audio-sidecar.exe serve C:\path\to\source.eac3 0.0.0.0 7788
```

Open these from another device on the LAN:

```text
http://SENDER_IP:7788/stream.m3u
http://SENDER_IP:7788/stream/source.eac3
```

## Run H5 Receiver

Install Node dependencies when network/package access is available, then:

```powershell
npm run dev
```

Open the Vite URL on the receiver. For mobile devices, expose the dev server on the LAN later with a host address and firewall allowance.

## Electron App

```powershell
npm run dev
npm run electron
```

Electron uses the built sidecar from `target/debug/audio-sidecar.exe`.

## Next Steps

- Add LAN-friendly sender URL display instead of `127.0.0.1`.
- Add H5 receiver route optimized for mobile screens.
- Add recording with byte-range/time-range controls from the receiver.
- Add real E-AC-3 header duration parsing instead of the current 32 ms MVP estimate.
- Add container extraction for MKV/MP4 as a later phase.

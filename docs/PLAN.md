# Audio Path Plan

## Goal

Build a lightweight sender/receiver app for forwarding Atmos-capable audio from a selected source file to another machine, playing it on the receiver, and recording only the desired part while preserving Atmos object metadata whenever the source format allows it.

The first version should avoid bundling FFmpeg. Rust handles the transport and stream slicing logic, while Electron provides the desktop UI.

## Core Principle

Atmos object metadata is preserved only when the compressed source bitstream is preserved.

The app must avoid:

- decoding to PCM;
- recording system loopback audio as the preservation path;
- downmixing;
- channel conversion;
- sample-rate conversion;
- re-encoding;
- audio filters.

The safe path is:

```text
source file / source bitstream
  -> sender HTTP stream or byte-range stream
  -> receiver playback
  -> receiver raw-stream recording
  -> saved E-AC-3 / container segment
```

The unsafe path is:

```text
speaker output / WASAPI loopback PCM
  -> recording
  -> no Atmos objects remain
```

## Product Modes

### 1. Atmos Preserve Mode

Recommended mode.

The sender opens a user-selected source file and exposes it over the network without decoding it. The receiver plays the stream and records raw stream data or frame-aligned slices.

Initial supported source:

- raw `.eac3` containing Dolby Digital Plus / E-AC-3 JOC Atmos.

Later supported sources:

- `.mkv` containing E-AC-3 Atmos;
- `.mp4` containing E-AC-3 Atmos;
- `.m2ts` or other container sources;
- TrueHD Atmos, if a practical passthrough/recording strategy is defined.

### 2. System Sound Mode

Optional convenience mode.

This mode records or forwards what the computer is currently outputting, usually via WASAPI loopback. It is useful for normal audio capture, but it does not preserve Atmos objects because the audio has already been rendered or mixed to PCM.

The UI must label this clearly as non-Atmos-preserving.

### 3. Optional External Tool Mode

FFmpeg, mpv, mpv-omniphony, Harletty Bridge, or other tools may be configured by the user, but they should not be required for the lightweight MVP.

If FFmpeg is used later, it must only be used with copy/remux behavior such as `-c copy`.

## MVP Scope

### Sender

- Select one raw `.eac3` file.
- Inspect enough of the file to validate likely E-AC-3 sync frames.
- Start a Rust HTTP server.
- Generate a simple `.m3u` playlist that points to the source stream.
- Serve the source as a seekable HTTP endpoint with range support.
- Expose basic metadata:
  - file name;
  - file size;
  - stream URL;
  - playlist URL;
  - estimated duration if frame parsing supports it.

Example playlist:

```m3u
#EXTM3U
#EXTINF:-1,Atmos Source
http://192.168.1.10:7788/stream/source.eac3
```

### Receiver

- Accept a sender URL or discover sender on LAN later.
- Load the `.m3u`.
- Play the stream using a receiver-side playback path.
- Record raw stream data from a selected start point to a stop point.
- Save recordings as `.eac3` for the MVP.
- Keep recordings frame-aligned where possible.

### Recording UX

Two recording flows:

- Live manual recording: user clicks Start Recording, then Stop Recording.
- Time range extraction: user enters `00:04:00` to `00:06:00`, receiver requests the matching byte range or sender generates the matching slice.

For MVP, time range extraction should operate on raw E-AC-3 frame parsing rather than decoded timestamps.

## Technical Design

### Rust Backend

Suggested workspace:

```text
crates/
  audio-core/
  audio-sender/
  audio-receiver/
  audio-app-sidecar/
```

`audio-core`:

- E-AC-3 frame sync scanner.
- Frame boundary index builder.
- Approximate duration calculation.
- Time-to-frame mapping.
- Slice writer that copies full frames only.

`audio-sender`:

- HTTP server.
- `.m3u` generation.
- Source file serving.
- Range request support.
- Optional API for slicing by time range.

`audio-receiver`:

- Playlist fetcher/parser.
- Stream downloader.
- Recording state machine.
- Raw stream recording writer.

`audio-app-sidecar`:

- CLI or JSON-RPC process controlled by Electron.
- Commands:
  - `sender.start`;
  - `sender.stop`;
  - `sender.status`;
  - `receiver.connect`;
  - `receiver.record.start`;
  - `receiver.record.stop`;
  - `receiver.extractRange`.

### Electron UI

Two main tabs:

- Sender
- Receiver

Sender controls:

- Choose source file.
- Start sending.
- Stop sending.
- Copy playlist URL.
- Show compatibility warnings.

Receiver controls:

- Paste playlist URL.
- Connect.
- Play.
- Start raw recording.
- Stop raw recording.
- Extract time range.
- Open recordings folder.

The UI must distinguish:

- raw-stream recording, Atmos-preserving;
- system-sound recording, not Atmos-preserving.

## E-AC-3 Handling

For raw `.eac3`, the lightweight implementation can parse frame boundaries directly.

Needed parser behavior:

- scan for sync word `0x0B77`;
- parse enough header bits to determine frame size;
- validate consecutive frames;
- build an index of:
  - frame number;
  - byte offset;
  - frame size;
  - estimated timestamp;
- copy complete frames for recording and extraction.

Open question:

- E-AC-3 frame duration depends on header fields. The implementation should verify the exact mapping from official/public bitstream references before finalizing time-to-frame math.

## Playback Strategy

The receiver can initially hand the stream URL to the platform/default player or an embedded web/media element if it supports the stream.

Atmos playback depends on the receiver environment:

- the output device must support Dolby Digital Plus / Atmos passthrough or decoding;
- the playback path must not decode and downmix to normal PCM unless the user accepts that.

The app preserves the stream. It cannot guarantee that every receiver playback chain renders Atmos.

## Container Roadmap

### Phase 1

Raw `.eac3`.

This is the cleanest lightweight path.

### Phase 2

Read E-AC-3 from containers without FFmpeg.

Options:

- use Rust crates for Matroska/MP4 parsing;
- implement minimal container extraction;
- save extracted recordings as `.eac3` first.

### Phase 3

Container-preserving recordings.

Save `.mka`, `.mkv`, or `.mp4` slices with correct timing metadata.

### Phase 4

Optional FFmpeg backend.

Not bundled by default. If configured, use only copy/remux operations.

## Risks

- Raw E-AC-3 parsing must be correct enough to avoid cutting in the middle of a frame.
- Playback compatibility varies heavily by receiver device and software.
- TrueHD Atmos is harder than E-AC-3 for lightweight streaming and recording.
- System audio capture cannot preserve Atmos objects.
- Container support can become large if the first version tries to support every file type.

## First Implementation Milestone

1. Create Rust workspace and `audio-core`.
2. Implement raw E-AC-3 frame scanning and frame-aligned slicing.
3. Add tests with synthetic frame-like data and later real sample files.
4. Implement sender HTTP server with m3u generation and range support.
5. Implement receiver raw recording from URL.
6. Add Electron UI to start sender and receiver flows.
7. Add clear compatibility labels in the UI.

## Definition Of Done For MVP

- User can select a raw `.eac3` file on the sender.
- Sender exposes a playable `.m3u` URL.
- Receiver can connect to the playlist URL.
- Receiver can record a chosen segment to `.eac3`.
- Saved segment is copied from original compressed frames, not decoded PCM.
- Documentation clearly states the difference between raw-stream recording and system-sound recording.

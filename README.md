# lyrsync

`lyrsync` is a macOS GUI audio player built with `gpui-component` that plays `.m4a` files and shows synced lyrics from matching `.lrc` files.
It also includes a macOS app-audio capture panel that can record a selected app's active output to a `.wav` file.

## Features

- Open a single `.m4a` file with a native file picker.
- Automatically load a sibling `.lrc` file with the same filename stem.
- Play/pause and seek audio playback.
- Show current filename and playback progress.
- Show current lyric line plus a faded preview of the next line.
- Show lyric transition progress until the next line appears.
- Retime the current lyric line with a dedicated slider (writes back to the loaded `.lrc` file).
- List apps with active audio output and record a selected app to a `.wav` file.

## Requirements

- macOS
- Rust toolchain (`cargo`)

## Run

```bash
cargo run --release
```

## Notes

- Missing `.lrc` files are allowed; the app will display a fallback message.
- The retimer rewrites the `.lrc` file from parsed lyric cues.
- App capture is macOS-only and depends on Core Audio process taps.
- Packaged builds should include `NSAudioCaptureUsageDescription` so macOS can grant app-audio capture access.

# lyrsync

`lyrsync` is a macOS GUI audio player built with `gpui-component` that plays `.m4a` files and shows synced lyrics from matching `.lrc` files.

## Features

- Open a single `.m4a` file with a native file picker.
- Automatically load a sibling `.lrc` file with the same filename stem.
- Play/pause and seek audio playback.
- Show current filename and playback progress.
- Show current lyric line plus a faded preview of the next line.
- Show lyric transition progress until the next line appears.
- Retime the current lyric line with a dedicated slider (writes back to the loaded `.lrc` file).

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

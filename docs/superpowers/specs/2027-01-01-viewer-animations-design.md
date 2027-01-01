# Viewer: animated GIF and WebP

## Intent

`opusdm-viewer` shows only the first frame of an animated GIF or WebP. It must play them.

## Approaches

- **`image` crate decoders on a worker thread (chosen)**: pure Rust, already in `Cargo.lock`, keeps the zoom, rotation and transparency of `ImageView`.
- `gdk_pixbuf::PixbufAnimation`: deprecated, decodes on the main thread, WebP depends on the system loader.
- GStreamer, like the videos: loses zoom, rotation and transparency.

## Design

- The first frame loads and shows exactly as before (`load_raw`). Then a worker looks at the file content: when it is a GIF or WebP with at least two frames it streams them.
- The worker decodes a few frames ahead (bounded channel), never the whole animation, and reads the file again at the end of each round.
- A new frame changes only the texture: zoom, rotation, scroll and the sharp pixels switch stay.
- `State` owns the `Animation`. Another file, a delete or closing the window drops it: the player stops, the channel closes and the worker ends.
- An error is logged with `err_log!`; the last frame stays.
- Delays of 10 ms or less count as 100 ms, as in the browsers.

## Non-goals

- The loop count of the file (it always loops), a pause key, a longer slideshow time.
- Animated thumbnails and animated pictures in Markdown.

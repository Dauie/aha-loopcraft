# LoopCraft on the web

`apps/loopcraft-web` runs the same engine and egui UI as the desktop app in the browser: the
workspace compiled to `wasm32-unknown-unknown` and started by eframe's web runner on WebGPU, with
WebGL2 as the fallback. It is a static site (one `.wasm`, its generated loader, `index.html` and
the icon); nothing is uploaded anywhere. There is no hand-written JavaScript: trunk generates the
loader, and everything else is Rust.

The browser edition uses its own file pickers. What it does and doesn't do:

| Desktop | Web |
|---|---|
| `LoopcraftApp` in a native window | the same `LoopcraftApp` on a `<canvas>` |
| cpal output stream pulling from the renderer | Web Audio pulling from the same renderer (`src/audio.rs`) |
| `--demo` | `?demo` in the URL |
| file dialogs through the host's file service (`craft_host::Files`): open, save, import, export | open and save `.loopproj`; download single-file WAV, FLAC, MP3 and MIDI exports |
| zipped project packages, sample import, folder and Ogg Vorbis export | desktop only |
| a project path on the command line | **not yet** |
| `--control <port>`, MCP | **no**: a browser can't listen on a socket |

## Build and run

| Tool | Install |
|---|---|
| Rust target `wasm32-unknown-unknown` | `rustup target add wasm32-unknown-unknown` |
| [trunk](https://trunkrs.dev) | `cargo install trunk --locked` (it fetches the matching `wasm-bindgen` and `wasm-opt` itself) |

```sh
cd apps/loopcraft-web
trunk serve --release          # http://127.0.0.1:8765/  (add ?demo for the demo song)
trunk build --release          # the site, in dist/web
packaging/web/package.sh       # from the repo root: build and zip it for a release
```

`apps/loopcraft-web` is a workspace member but not a default one, so `cargo build` and
`cargo run` at the root ignore it; on a native target it compiles to a stub that says how to build
it. `cargo xtask wasm` (part of `cargo xtask ci`) checks it, with every crate it uses, for
`wasm32-unknown-unknown`:

```sh
cargo check --target wasm32-unknown-unknown -p loopcraft-web
```

Hosting (MIME types, caching, embedding in an iframe) is in
[`packaging/web/README.md`](../packaging/web/README.md), which ships in the release zip as
`HOSTING.md`.

## Sound

`audio::start` opens an `AudioContext`, sets the renderer to its sample rate, and connects a
`ScriptProcessorNode` whose callback fills each block from `Renderer::render`, exactly as the cpal
callback does on the desktop. Two things to know:

- **Browsers start audio suspended.** The context resumes on the first click or key press in the
  page, so the first Play always works, but nothing can sound before a user gesture.
- **The callback runs on the page's thread**, like the UI, so a very slow frame can cause a click.
  The fix is an `AudioWorklet`, which today needs a hand-written JavaScript module; that is why it
  isn't used (AGENTS.md: no JavaScript). The lock on the renderer is taken with `try_lock`, and the
  callback plays silence rather than wait.

## Saving work

The browser asks before leaving the page with unsaved changes or a save still in progress. There is
no browser autosave. Save opens the browser's own save picker where available. New, Open and Exit
wait for a pending write to finish, then check whether the current project still needs saving.
Cancelling the picker or a failed write does not mark the project saved. In other browsers, Save starts a download; the editor cannot tell if the
browser later cancels it. Exports are separate downloads and do not count as saving the project.

A `.loopproj` file holds the project, not its external samples or plugins. The browser cannot load
those from desktop file paths. Projects larger than 64 MiB and long audio renders are refused to
limit browser memory use.

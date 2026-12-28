//! LoopCraft in the browser.
//!
//! Runs the same `loopcraft_ui_egui::LoopcraftApp` as the desktop app through eframe's web
//! runner (wgpu: WebGPU where available, WebGL2 otherwise), with sound through Web Audio
//! (`audio`). Build with `trunk build --release` from this directory; see `docs/web.md`.
//!
//! Open `.loopproj` files, save through the browser's save picker or a download, and download
//! single-file WAV, FLAC, MP3 and MIDI exports. No desktop file paths or socket control channel.
//!
//! URL query flag: `?demo` opens the built-in demo song, like `loopcraft --demo`.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(target_arch = "wasm32")]
mod aha_handoff;
#[cfg(target_arch = "wasm32")]
mod audio;
#[cfg(target_arch = "wasm32")]
mod browser_files;

#[cfg(target_arch = "wasm32")]
mod web {
    use loopcraft_engine::Session;
    use loopcraft_ui_egui::{LoopcraftApp, SystemReader};
    use wasm_bindgen::JsCast;

    const CANVAS_ID: &str = "loopcraft_canvas";
    /// The "Loading…" element; removed once the app runs, or turned into the error message.
    const LOADING_ID: &str = "loopcraft_loading";

    /// The app, and after each pass the Store page's signal that its first frame is painted.
    struct Shell(LoopcraftApp);

    impl eframe::App for Shell {
        fn on_exit(&mut self) {
            self.0.on_exit();
        }

        fn raw_input_hook(&mut self, ctx: &eframe::egui::Context, raw_input: &mut eframe::egui::RawInput) {
            self.0.raw_input_hook(ctx, raw_input);
        }

        fn logic(&mut self, ctx: &eframe::egui::Context, frame: &mut eframe::Frame) {
            self.0.logic(ctx, frame);
        }

        fn ui(&mut self, ui: &mut eframe::egui::Ui, frame: &mut eframe::Frame) {
            self.0.ui(ui, frame);
            crate::aha_handoff::after_editor(ui);
        }
    }

    async fn run(document: &web_sys::Document) -> Result<(), String> {
        let canvas = document
            .get_element_by_id(CANVAS_ID)
            .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
            .ok_or_else(|| format!("missing <canvas id=\"{CANVAS_ID}\">"))?;
        let mut session = Session::default();
        let query = document.location().and_then(|l| l.search().ok()).unwrap_or_default();
        if query.trim_start_matches('?').split('&').any(|flag| flag == "demo")
            && let Err(e) = session.execute("file.openDemo", &serde_json::json!({}))
        {
            log::error!("demo song: {e}");
        }
        // The app runs silent (and says why in the console) without Web Audio.
        if let Err(e) = crate::audio::start(document, session.renderer.clone()) {
            log::warn!("no audio: {e:?}");
        }
        eframe::WebRunner::new()
            .start(
                canvas.clone(),
                eframe::WebOptions::default(),
                Box::new(move |cc| {
                    // The browser's contrast and motion preferences, which the settings left unset follow.
                    let ctx = cc.egui_ctx.clone();
                    let system = SystemReader::start(move || ctx.request_repaint());
                    let app = LoopcraftApp::new(session)
                        .with_browser_files(crate::browser_files::save_project, crate::browser_files::open_project, crate::browser_files::export)
                        .install(cc, system)?;
                    // Attach only after installation registers the runtime on this context.
                    if !loopcraft_ui_egui::attach_accessibility_canvas(&cc.egui_ctx, &canvas) {
                        log::warn!("Could not expose the desk controls to browser assistive technology");
                    }
                    Ok(Box::new(Shell(app)))
                }),
            )
            .await
            .map_err(|e| format!("{e:?}"))
    }

    pub fn start() {
        if !crate::aha_handoff::accepts_page() {
            crate::aha_handoff::started(false);
            return;
        }
        eframe::WebLogger::init(log::LevelFilter::Info).ok();
        wasm_bindgen_futures::spawn_local(async {
            let Some(document) = web_sys::window().and_then(|w| w.document()) else {
                log::error!("no document");
                crate::aha_handoff::started(false);
                return;
            };
            let result = run(&document).await;
            crate::aha_handoff::started(result.is_ok());
            if let Some(loading) = document.get_element_by_id(LOADING_ID) {
                match result {
                    Ok(()) => loading.remove(),
                    // Text, not HTML: the message may quote anything.
                    Err(e) => loading.set_text_content(Some(&format!("Aha Downbeat failed to start: {e}\nA browser with WebGPU or WebGL2 is required."))),
                }
            }
        });
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {
    web::start();
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("loopcraft-web only runs in the browser: build it with `trunk build --release` in apps/loopcraft-web");
}

#[cfg(test)]
mod tests {
    /// AGENTS.md: no hand-written JavaScript. Trunk injects the generated loader.
    #[test]
    fn the_page_has_no_script_of_its_own() {
        let html = include_str!("../index.html");
        assert!(!html.contains("<script"));
        assert!(html.contains("id=\"loopcraft_canvas\"") && html.contains("id=\"loopcraft_loading\""));
    }
}

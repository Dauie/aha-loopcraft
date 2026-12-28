//! Browser file operations. The save picker must be invoked before yielding to the event loop.

use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use loopcraft_engine::{PROJECT_EXTENSION, browser_document::MAX_PROJECT_BYTES};
use loopcraft_ui_egui::BrowserSelection;
use wasm_bindgen::{JsCast as _, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Blob, BlobPropertyBag, File, HtmlAnchorElement, HtmlInputElement, Url, Window};

pub fn save_project(bytes: Vec<u8>, done: Box<dyn FnOnce(Result<bool, String>) + Send>) {
    let Some(window) = web_sys::window() else {
        done(Err("no browser window".into()));
        return;
    };
    let name = format!("untitled.{PROJECT_EXTENSION}");
    match save_picker(&window, &name) {
        Ok(Some(picked)) => spawn_local(async move {
            done(match JsFuture::from(picked).await {
                Ok(handle) => write(handle, &bytes).await.map(|()| true).map_err(describe),
                Err(err) => picker_error(err),
            });
        }),
        Ok(None) => done(download(&window, &name, "application/json", &bytes).map(|()| true).map_err(describe)),
        Err(err) => done(picker_error(err)),
    }
}

fn property(target: &JsValue, name: &str) -> Result<JsValue, JsValue> {
    Reflect::get(target, &JsValue::from_str(name))
}

fn set(target: &Object, name: &str, value: &JsValue) -> Result<(), JsValue> {
    if Reflect::set(target, &JsValue::from_str(name), value)? {
        Ok(())
    } else {
        Err(JsValue::from_str(&format!("Could not set {name}")))
    }
}

fn describe(err: JsValue) -> String {
    property(&err, "message").ok().and_then(|msg| msg.as_string()).or_else(|| err.as_string()).unwrap_or_else(|| "Browser file operation failed".into())
}

fn picker_error(err: JsValue) -> Result<bool, String> {
    if property(&err, "name").ok().and_then(|name| name.as_string()).as_deref() == Some("AbortError") {
        Ok(false)
    } else {
        Err(describe(err))
    }
}

fn save_picker(window: &Window, name: &str) -> Result<Option<Promise>, JsValue> {
    let Ok(picker) = property(window, "showSaveFilePicker")?.dyn_into::<Function>() else {
        return Ok(None);
    };
    let accept = Object::new();
    let extensions = Array::of1(&JsValue::from_str(&format!(".{PROJECT_EXTENSION}")));
    set(&accept, "application/json", &extensions)?;
    let kind = Object::new();
    set(&kind, "description", &JsValue::from_str("Aha Downbeat project"))?;
    set(&kind, "accept", &accept)?;
    let options = Object::new();
    set(&options, "suggestedName", &JsValue::from_str(name))?;
    set(&options, "types", &Array::of1(&kind))?;
    picker.call1(window, &options)?.dyn_into::<Promise>().map(Some)
}

async fn write(handle: JsValue, bytes: &[u8]) -> Result<(), JsValue> {
    let create = property(&handle, "createWritable")?.dyn_into::<Function>()?;
    let stream = JsFuture::from(create.call0(&handle)?.dyn_into::<Promise>()?).await?;
    let write = property(&stream, "write")?.dyn_into::<Function>()?;
    let close = property(&stream, "close")?.dyn_into::<Function>()?;
    let bytes = Uint8Array::from(bytes);
    JsFuture::from(write.call1(&stream, &bytes)?.dyn_into::<Promise>()?).await?;
    JsFuture::from(close.call0(&stream)?.dyn_into::<Promise>()?).await?;
    Ok(())
}

pub fn export(name: &str, mime: &str, bytes: &[u8]) -> Result<(), String> {
    let window = web_sys::window().ok_or("no browser window")?;
    download(&window, name, mime, bytes).map_err(describe)
}

pub fn open_project(done: Box<dyn FnOnce(BrowserSelection) + Send>) {
    let (input, answer, change, cancel) = match open_picker() {
        Ok(opened) => opened,
        Err(err) => {
            done(Err(describe(err)));
            return;
        }
    };
    spawn_local(async move {
        let picked = JsFuture::from(answer).await;
        let _ = input.remove_event_listener_with_callback("change", change.as_ref().unchecked_ref());
        let _ = input.remove_event_listener_with_callback("cancel", cancel.as_ref().unchecked_ref());
        input.remove();
        done(match picked {
            Ok(value) if value.is_null() => Ok(None),
            Ok(value) => read_project(value).await.map(Some).map_err(describe),
            Err(err) => Err(describe(err)),
        });
    });
}

type Listener = Closure<dyn FnMut()>;

fn open_picker() -> Result<(HtmlInputElement, Promise, Listener, Listener), JsValue> {
    let document = web_sys::window().and_then(|w| w.document()).ok_or_else(|| JsValue::from_str("no document"))?;
    let body = document.body().ok_or_else(|| JsValue::from_str("no document body"))?;
    let input: HtmlInputElement = document.create_element("input")?.dyn_into()?;
    input.set_type("file");
    input.set_accept(&format!(".{PROJECT_EXTENSION}"));
    input.set_hidden(true);
    let mut listeners = None;
    let answer = Promise::new(&mut |resolve, _| {
        let picker = input.clone();
        let selected = resolve.clone();
        let change = Closure::<dyn FnMut()>::new(move || {
            let file = picker.files().and_then(|files| files.item(0)).map_or(JsValue::NULL, Into::into);
            let _ = selected.call1(&JsValue::UNDEFINED, &file);
        });
        let cancel = Closure::<dyn FnMut()>::new(move || {
            let _ = resolve.call1(&JsValue::UNDEFINED, &JsValue::NULL);
        });
        listeners = Some((change, cancel));
    });
    let (change, cancel) = listeners.ok_or_else(|| JsValue::from_str("no file chooser listeners"))?;
    input.add_event_listener_with_callback("change", change.as_ref().unchecked_ref())?;
    input.add_event_listener_with_callback("cancel", cancel.as_ref().unchecked_ref())?;
    body.append_child(&input)?;
    input.click();
    Ok((input, answer, change, cancel))
}

async fn read_project(file: JsValue) -> Result<(String, Vec<u8>), JsValue> {
    let file: File = file.dyn_into()?;
    if file.size() > MAX_PROJECT_BYTES as f64 {
        return Err(JsValue::from_str("The project is too large to open in the browser"));
    }
    let buffer = JsFuture::from(file.array_buffer()).await?;
    let bytes = Uint8Array::new(&buffer).to_vec();
    Ok((file.name(), bytes))
}

fn download(window: &Window, name: &str, mime: &str, bytes: &[u8]) -> Result<(), JsValue> {
    let document = window.document().ok_or_else(|| JsValue::from_str("no document"))?;
    let body = document.body().ok_or_else(|| JsValue::from_str("no document body"))?;
    let anchor: HtmlAnchorElement = document.create_element("a")?.dyn_into()?;
    let content = Array::of1(&Uint8Array::from(bytes));
    let opts = BlobPropertyBag::new();
    opts.set_type(mime);
    let blob = Blob::new_with_u8_array_sequence_and_options(&content, &opts)?;
    let url = Url::create_object_url_with_blob(&blob)?;
    anchor.set_href(&url);
    anchor.set_download(name);
    anchor.set_hidden(true);
    let revoke = {
        let url = url.clone();
        Closure::once_into_js(move || { let _ = Url::revoke_object_url(&url); })
    };
    if let Err(err) = window.set_timeout_with_callback_and_timeout_and_arguments_0(revoke.unchecked_ref(), 10_000) {
        let _ = Url::revoke_object_url(&url);
        return Err(err);
    }
    body.append_child(&anchor)?;
    anchor.click();
    anchor.remove();
    Ok(())
}

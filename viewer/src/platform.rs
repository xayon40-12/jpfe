//! What differs between the desktop app and the web app: opening and saving files,
//! and where the dictionary and the Japanese font come from.

use std::sync::{Arc, Mutex};

use jpfe::dictionary::{DEFINITIONS_FILE, KANJI_FILE};
use jpfe::tokenizer::TOKENIZER_FILES;

use crate::storage::Key;

/// Files of the dictionary the web app downloads: the tokenizer's, then the reader's definitions and kanji.
pub const WEB_DICTIONARY_FILES: [&str; TOKENIZER_FILES.len() + 2] = {
    let mut files = [""; TOKENIZER_FILES.len() + 2];
    let mut i = 0;
    while i < TOKENIZER_FILES.len() {
        files[i] = TOKENIZER_FILES[i];
        i += 1;
    }
    files[i] = DEFINITIONS_FILE;
    files[i + 1] = KANJI_FILE;
    files
};

/// Results of dialogs, downloads and storage, which arrive outside of the UI code.
pub enum Incoming {
    File { name: String, bytes: Vec<u8> },
    ReviewsFile { name: String, bytes: Vec<u8> },
    /// Version of the dictionary on the server, `None` if it could not be fetched (web only)
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    DictionaryVersion(Option<String>),
    /// A downloaded, zstd-compressed dictionary file (web only)
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    DictionaryFile { version: String, name: String, bytes: Result<Vec<u8>, String> },
    /// A newer Service Worker or dictionary version is ready on disk for the next reload (web only)
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    UpdateAvailable,
    /// Contents read from storage, `None` if missing
    Stored { key: Key, bytes: Option<Vec<u8>> },
    /// A storage write finished
    Written(Key),
    /// Ids of the books something is stored for
    StoredBooks(Vec<u64>),
    /// Whether the browser keeps what is stored instead of clearing it when it needs room (web only)
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Persistent(bool),
    StorageError(String),
    /// A font to add; the primary one draws Latin text too, the others only fill in missing glyphs
    Font { name: String, bytes: Vec<u8>, primary: bool },
    /// Result of downloading an optional Japanese font
    DownloadedFont { id: String, bytes: Result<Vec<u8>, String> },
    Error(String),
    /// The answer of signing in to Dropbox
    SyncSignIn(Result<crate::sync::dropbox::Grant, String>),
}

#[derive(Clone, Default)]
pub struct Inbox(Arc<Mutex<Vec<Incoming>>>);

impl Inbox {
    pub fn push(&self, message: Incoming) {
        self.0.lock().unwrap().push(message);
    }

    pub fn drain(&self) -> Vec<Incoming> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// A message for whoever investigates (the browser console on the web).
pub fn log(message: &str) {
    #[cfg(target_arch = "wasm32")]
    web_sys::console::log_1(&message.into());
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("{message}");
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::*;
#[cfg(target_arch = "wasm32")]
pub use web::*;

/// Download file type for [`save_file`].
#[derive(Clone, Copy)]
pub enum FileKind {
    Zip,
    Tsv,
    Jsonl,
}

/// Size of the WebAssembly memory, which only grows: the most the page has needed so far (web only).
pub fn memory_bytes() -> Option<usize> {
    #[cfg(target_arch = "wasm32")]
    return Some(core::arch::wasm32::memory_size(0) * 65536);
    #[cfg(not(target_arch = "wasm32"))]
    None
}

/// Download an optional Japanese font from `url` and report back via `inbox`.
pub fn download_font(inbox: &Inbox, ctx: &egui::Context, id: &str, url: &str) {
    let (inbox, ctx, id) = (inbox.clone(), ctx.clone(), id.to_string());
    ehttp::fetch(ehttp::Request::get(url), move |result| {
        let bytes = match result {
            Ok(r) if r.ok => Ok(r.bytes),
            Ok(r) => Err(format!("HTTP {} {}", r.status, r.status_text)),
            Err(e) => Err(e),
        };
        inbox.push(Incoming::DownloadedFont { id, bytes });
        ctx.request_repaint();
    });
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::{Inbox, Incoming};
    use anyhow::Result;
    use jpfe::tokenizer::JapaneseTokenizer;

    /// Japanese system fonts, tried in order.
    const SYSTEM_FONTS: [&str; 8] = [
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "C:\\Windows\\Fonts\\YuGothM.ttc",
        "C:\\Windows\\Fonts\\meiryo.ttc",
        "C:\\Windows\\Fonts\\msgothic.ttc",
    ];

    pub fn embedded_tokenizer() -> Option<Result<JapaneseTokenizer>> {
        Some(JapaneseTokenizer::new(None, true))
    }

    /// The definitions and kanji built into the app.
    pub fn embedded_lookup() -> Option<crate::reader::Lookup> {
        Some(crate::reader::Lookup::embedded())
    }

    /// San Francisco, the macOS system font.
    const SYSTEM_UI_FONT: &str = "/System/Library/Fonts/SFNS.ttf";

    pub fn load_assets(inbox: &Inbox, _ctx: &egui::Context) {
        if let Ok(bytes) = std::fs::read(SYSTEM_UI_FONT) {
            inbox.push(Incoming::Font { name: "system-ui".into(), bytes, primary: true });
        }
        match SYSTEM_FONTS.iter().find_map(|p| std::fs::read(p).ok()) {
            Some(bytes) => inbox.push(Incoming::Font { name: "japanese".into(), bytes, primary: false }),
            None => inbox.push(Incoming::Error("No Japanese system font found; titles may not display".into())),
        }
    }

    pub fn pick_files(inbox: &Inbox, _ctx: &egui::Context) {
        let Some(paths) = rfd::FileDialog::new().add_filter("EPUB or PDF", &["epub", "pdf"]).pick_files() else {
            return;
        };
        for path in paths {
            read_path(inbox, &path);
        }
    }

    pub fn pick_reviews_file(inbox: &Inbox, _ctx: &egui::Context) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Review log (.jsonl)", &["jsonl", "json", "txt"])
            .pick_file()
        else {
            return;
        };
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match std::fs::read(&path) {
            Ok(bytes) => inbox.push(Incoming::ReviewsFile { name, bytes }),
            Err(e) => inbox.push(Incoming::Error(format!("{name}: {e}"))),
        }
    }

    pub fn read_path(inbox: &Inbox, path: &std::path::Path) {
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match std::fs::read(path) {
            Ok(bytes) => inbox.push(Incoming::File { name, bytes }),
            Err(e) => inbox.push(Incoming::Error(format!("{name}: {e}"))),
        }
    }

    pub fn read_dropped(inbox: &Inbox, file: egui::DroppedFileHandle, _ctx: &egui::Context) {
        read_path(inbox, file.path());
    }

    /// Nothing to do: the desktop app is not suspended like a page.
    pub fn watch_page_hidden(_on_hidden: fn()) {}

    /// Nothing to do: the desktop app does not have a Service Worker shell update.
    pub fn watch_app_update(_inbox: &Inbox, _ctx: &egui::Context) {}

    pub fn reload_page() {}

    pub fn save_file(file_name: &str, bytes: Vec<u8>, kind: super::FileKind) -> Result<()> {
        let (label, ext) = match kind {
            super::FileKind::Zip => ("Zip", "zip"),
            super::FileKind::Tsv => ("TSV", "tsv"),
            super::FileKind::Jsonl => ("Review log", "jsonl"),
        };
        if let Some(path) = rfd::FileDialog::new().set_file_name(file_name).add_filter(label, &[ext]).save_file() {
            std::fs::write(path, bytes)?;
        }
        Ok(())
    }

    pub fn set_numeric_input_rects(_rects: &[(egui::Rect, bool)], _zoom_factor: f32) {}

    pub fn sync_page_theme(_bg: egui::Color32) {}
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::{Inbox, Incoming, WEB_DICTIONARY_FILES};
    use anyhow::{anyhow, Result};
    use jpfe::tokenizer::JapaneseTokenizer;
    use std::io::Read;
    use wasm_bindgen::JsCast;

    /// Served next to the page (see `build-web-assets.sh`).
    const FONT_URL: &str = "assets/NotoSansJP-Regular.otf";

    pub fn embedded_tokenizer() -> Option<Result<JapaneseTokenizer>> {
        None
    }

    /// Downloaded with the dictionary instead.
    pub fn embedded_lookup() -> Option<crate::reader::Lookup> {
        None
    }

    /// Download the font, and ask the server which dictionary version it has.
    pub fn load_assets(inbox: &Inbox, ctx: &egui::Context) {
        {
            let (inbox, ctx) = (inbox.clone(), ctx.clone());
            // The query avoids a stale HTTP-cached answer
            let url = format!("assets/dict/version.txt?t={}", js_sys::Date::now() as u64);
            ehttp::fetch(ehttp::Request::get(url), move |result| {
                let version = result.ok().filter(|r| r.ok).and_then(|r| r.text().map(|t| t.trim().to_string()));
                inbox.push(Incoming::DictionaryVersion(version.filter(|v| !v.is_empty())));
                ctx.request_repaint();
            });
        }
        let (inbox, ctx) = (inbox.clone(), ctx.clone());
        ehttp::fetch(ehttp::Request::get(FONT_URL), move |result| {
            match result {
                Ok(r) if r.ok => inbox.push(Incoming::Font { name: "noto-sans-jp".into(), bytes: r.bytes, primary: true }),
                _ => inbox.push(Incoming::Error("Could not download the Japanese font".into())),
            }
            ctx.request_repaint();
        });
    }

    /// Download one compressed dictionary file of `version`.
    pub fn download_dictionary_file(inbox: &Inbox, ctx: &egui::Context, version: &str, name: &str) {
        let (inbox, ctx) = (inbox.clone(), ctx.clone());
        let (version, name) = (version.to_string(), name.to_string());
        // The version in the URL avoids getting older files from the HTTP cache
        ehttp::fetch(ehttp::Request::get(format!("assets/dict/{name}.zst?v={version}")), move |result| {
            let bytes = match result {
                Ok(r) if r.ok => Ok(r.bytes),
                Ok(r) => Err(format!("HTTP {} {}", r.status, r.status_text)),
                Err(e) => Err(e),
            };
            inbox.push(Incoming::DictionaryFile { version, name, bytes });
            ctx.request_repaint();
        });
    }

    /// Download the compressed dictionary files of `version`.
    pub fn download_dictionary(inbox: &Inbox, ctx: &egui::Context, version: &str) {
        for name in WEB_DICTIONARY_FILES {
            download_dictionary_file(inbox, ctx, version, name);
        }
    }

    /// A zstd-compressed dictionary file unpacked a little at a time, so that no frame unpacks a whole large
    /// file (the largest, `matrix.mtx`, takes about 300 ms) and the window keeps redrawing while it loads.
    pub struct Unpacker {
        decoder: ruzstd::decoding::StreamingDecoder<std::io::Cursor<Vec<u8>>, ruzstd::decoding::FrameDecoder>,
        out: Vec<u8>,
        /// Frames it was unpacked in, its time in all and its longest part of a frame (ms), for the timeline
        pub frames: u32,
        pub total_ms: f64,
        pub longest_ms: f64,
    }

    impl Unpacker {
        pub fn new(bytes: Vec<u8>) -> Result<Self> {
            let decoder = ruzstd::decoding::StreamingDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| anyhow!("{e}"))?;
            // The frame header gives the size: allocate it once instead of growing (and copying) the buffer
            let size = decoder.decoder.content_size().min(1 << 30) as usize;
            Ok(Self { decoder, out: Vec::with_capacity(size), frames: 0, total_ms: 0.0, longest_ms: 0.0 })
        }

        /// Unpack until `deadline` (nothing if it is past: a frame that already did other work leaves it for the
        /// next one); the whole file once it is unpacked.
        pub fn step(&mut self, deadline: web_time::Instant) -> Result<Option<Vec<u8>>> {
            const PART: usize = 256 << 10;
            let start = web_time::Instant::now();
            let mut done = false;
            while !done && web_time::Instant::now() < deadline {
                let len = self.out.len();
                self.out.resize(len + PART, 0);
                let read = self.decoder.read(&mut self.out[len..])?;
                self.out.truncate(len + read);
                done = read == 0;
            }
            let took = start.elapsed().as_secs_f64() * 1000.0;
            if took > 0.0 {
                self.frames += 1;
                self.total_ms += took;
                self.longest_ms = self.longest_ms.max(took);
            }
            Ok(done.then(|| std::mem::take(&mut self.out)))
        }
    }

    pub fn pick_files(inbox: &Inbox, ctx: &egui::Context) {
        let (inbox, ctx) = (inbox.clone(), ctx.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let dialog = rfd::AsyncFileDialog::new().add_filter("EPUB or PDF", &["epub", "pdf"]);
            for file in dialog.pick_files().await.unwrap_or_default() {
                inbox.push(Incoming::File { name: file.file_name(), bytes: file.read().await });
            }
            ctx.request_repaint();
        });
    }

    pub fn pick_reviews_file(inbox: &Inbox, ctx: &egui::Context) {
        let (inbox, ctx) = (inbox.clone(), ctx.clone());
        wasm_bindgen_futures::spawn_local(async move {
            // No extension filter: iOS Safari greys out `.jsonl` files when unrecognized extensions are in `accept`.
            if let Some(file) = rfd::AsyncFileDialog::new().pick_file().await {
                inbox.push(Incoming::ReviewsFile { name: file.file_name(), bytes: file.read().await });
            }
            ctx.request_repaint();
        });
    }

    pub fn read_dropped(inbox: &Inbox, file: egui::DroppedFileHandle, ctx: &egui::Context) {
        let (inbox, ctx) = (inbox.clone(), ctx.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let name = file.path().to_string_lossy().into_owned();
            match file.bytes_async().await {
                Ok(bytes) => inbox.push(Incoming::File { name, bytes }),
                Err(e) => inbox.push(Incoming::Error(format!("{name}: {e}"))),
            }
            ctx.request_repaint();
        });
    }

    /// Call `on_hidden` when the page is hidden (another tab or app) or closed: the last moment to sync. It runs
    /// in the event handler itself, since a hidden page draws no more frames.
    pub fn watch_page_hidden(on_hidden: fn()) {
        use wasm_bindgen::closure::Closure;
        let Some(window) = web_sys::window() else { return };
        let Some(document) = window.document() else { return };
        let hidden = document.clone();
        let on_change = Closure::<dyn FnMut()>::new(move || {
            if hidden.hidden() {
                on_hidden();
            }
        });
        let _ = document.add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
        let _ = window.add_event_listener_with_callback("pagehide", on_change.as_ref().unchecked_ref());
        on_change.forget();
    }

    /// Watch for a newer Service Worker taking over (`jpfe-update-ready` from `index.html`).
    pub fn watch_app_update(inbox: &Inbox, ctx: &egui::Context) {
        use wasm_bindgen::closure::Closure;
        let Some(window) = web_sys::window() else { return };
        if js_sys::Reflect::get(&window, &"__jpfeUpdateReady".into()).ok().is_some_and(|v| v.is_truthy()) {
            inbox.push(Incoming::UpdateAvailable);
            ctx.request_repaint();
        }
        let (inbox, ctx) = (inbox.clone(), ctx.clone());
        let on_ready = Closure::<dyn FnMut()>::new(move || {
            inbox.push(Incoming::UpdateAvailable);
            ctx.request_repaint();
        });
        let _ = window.add_event_listener_with_callback("jpfe-update-ready", on_ready.as_ref().unchecked_ref());
        on_ready.forget();
    }

    pub fn reload_page() {
        crate::sync::account::flush_now();
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
        }
    }

    /// Hand the file to the browser as a download.
    pub fn save_file(file_name: &str, bytes: Vec<u8>, kind: super::FileKind) -> Result<()> {
        let fail = |e: wasm_bindgen::JsValue| anyhow!("{e:?}");
        let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes.as_slice()));
        let options = web_sys::BlobPropertyBag::new();
        let mime = match kind {
            super::FileKind::Zip => "application/zip",
            super::FileKind::Tsv => "text/tab-separated-values;charset=utf-8",
            super::FileKind::Jsonl => "application/x-ndjson;charset=utf-8",
        };
        options.set_type(mime);
        let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options).map_err(fail)?;
        let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(fail)?;
        let document = web_sys::window().and_then(|w| w.document()).ok_or_else(|| anyhow!("no document"))?;
        let link: web_sys::HtmlAnchorElement = document.create_element("a").map_err(fail)?.unchecked_into();
        link.set_href(&url);
        link.set_download(file_name);
        link.click();
        web_sys::Url::revoke_object_url(&url).map_err(fail)?;
        Ok(())
    }

    /// Record the screen rects of numeric `TextEdit` boxes `(rect, decimal)` and bridge mobile touch
    /// taps synchronously to `eframe`'s hidden `text_agent` `<input>` so mobile browsers raise a numeric
    /// or decimal virtual keyboard on the first tap.
    pub fn set_numeric_input_rects(rects: &[(egui::Rect, bool)], zoom_factor: f32) {
        use std::cell::{Cell, RefCell};
        use wasm_bindgen::closure::Closure;

        thread_local! {
            static NUMERIC_RECTS: RefCell<(Vec<(egui::Rect, bool)>, f32)> = const { RefCell::new((Vec::new(), 1.0)) };
            static BRIDGE_INSTALLED: Cell<bool> = const { Cell::new(false) };
            static TOUCH_START: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
        }

        NUMERIC_RECTS.with(|cell| {
            let mut guard = cell.borrow_mut();
            guard.0.clear();
            guard.0.extend_from_slice(rects);
            guard.1 = zoom_factor;
        });

        let already = BRIDGE_INSTALLED.with(|b| {
            let was = b.get();
            if !was {
                b.set(true);
            }
            was
        });
        if already {
            return;
        }

        let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };

        let on_start = Closure::<dyn FnMut(web_sys::TouchEvent)>::new(|event: web_sys::TouchEvent| {
            let touches = event.touches();
            if touches.length() == 1 {
                if let Some(t) = touches.item(0) {
                    TOUCH_START.with(|s| s.set(Some((t.client_x(), t.client_y()))));
                    return;
                }
            }
            TOUCH_START.with(|s| s.set(None));
        });
        let _ = document.add_event_listener_with_callback("touchstart", on_start.as_ref().unchecked_ref());
        on_start.forget();

        let on_end = Closure::<dyn FnMut(web_sys::TouchEvent)>::new(|event: web_sys::TouchEvent| {
            let start = TOUCH_START.with(|s| s.take());
            let Some((sx, sy)) = start else { return };
            let Some(touch) = event.changed_touches().item(0) else { return };
            let (cx, cy) = (touch.client_x(), touch.client_y());
            if (cx - sx).abs() > 12 || (cy - sy).abs() > 12 {
                return;
            }
            let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
            let Some(canvas) = document.get_element_by_id("app") else { return };
            let Some(sibling) = canvas.next_element_sibling() else { return };
            let Ok(input) = sibling.dyn_into::<web_sys::HtmlInputElement>() else { return };
            let canvas_rect = canvas.get_bounding_client_rect();

            let matched = NUMERIC_RECTS.with(|cell| {
                let guard = cell.borrow();
                let zoom = guard.1.max(0.01);
                let pt = egui::pos2(
                    (cx as f32 - canvas_rect.left() as f32) / zoom,
                    (cy as f32 - canvas_rect.top() as f32) / zoom,
                );
                guard.0.iter().find_map(|&(r, decimal)| r.expand(4.0).contains(pt).then_some(decimal))
            });

            if let Some(decimal) = matched {
                let _ = input.set_attribute("inputmode", if decimal { "decimal" } else { "numeric" });
                let opts = web_sys::FocusOptions::new();
                opts.set_prevent_scroll(true);
                let _ = input.focus_with_options(&opts);
            } else if input
                .get_attribute("inputmode")
                .is_some_and(|m| m == "decimal" || m == "numeric")
            {
                let _ = input.set_attribute("inputmode", "text");
            }
        });
        let _ = document.add_event_listener_with_callback("touchend", on_end.as_ref().unchecked_ref());
        on_end.forget();
    }

    pub fn sync_page_theme(bg: egui::Color32) {
        let Some(body) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.body()) else { return };
        let style = format!("background:#{:02x}{:02x}{:02x}", bg.r(), bg.g(), bg.b());
        let _ = body.set_attribute("style", &style);
    }
}

//! Wave W4 real-world web compatibility integration tests (`webcompat-v1`):
//!
//! 1. `js.workers_and_wasm`: `BroadcastChannel`, Dedicated `Worker`, and
//!    `WebAssembly` (`instantiate`, `instantiateStreaming`, `Memory.grow`).
//! 2. `media.video_pipeline`: `HTMLMediaElement`, `HTMLVideoElement`,
//!    `HTMLAudioElement`, `new Audio()`, `canPlayType`, playback/seek/volume/mute
//!    state transitions and events.
//! 3. `media.mse_and_codecs`: `MediaSource`, `SourceBuffer`, `appendBuffer`,
//!    buffer eviction (`remove`), `endOfStream`, plus `rustic-codecs` container
//!    sniffing and A/V sync clock.
//! 4. `media.canvas_and_webgl`: live `<canvas>` 2D composited into rasterized
//!    page pixels, `OffscreenCanvas`, WebGL 1/2 contexts, and `navigator.gpu`.
//! 5. `chrome.zen_live_window`: live Zen vertical sidebar (`248px` ↔ `62px`),
//!    workspaces, essential pins, vertical tabs, New Tab, Settings, and
//!    `rustic_shell::present_with_sidebar` compositing.

use std::rc::Rc;

use rustic_cli::browser::{Browser, Target};
use rustic_cli::view::ViewPage;
use rustic_codecs::media::{AvSyncClock, ContainerFormat, SyncDecision, sniff_container};
use rustic_engine::{
    Engine, FetchHost, NetworkFailure, ScriptRequest, ScriptResponse, ScriptedDocument, TaskLimits,
};
use rustic_harness::omnibox::InternalPage;
use rustic_html::ParserLimits;
use rustic_js::Source;
use rustic_shell::{Content, Input, present_with_sidebar};
use rustic_url::Url;

fn scripted_page(html: &str) -> (Engine, ScriptedDocument) {
    let mut engine = Engine::new(4);
    let mut load = engine
        .begin_document(ParserLimits::default())
        .expect("begin doc");
    load.feed(html.as_bytes()).expect("feed");
    let doc = load
        .finish()
        .expect("finish")
        .into_scripted(TaskLimits::default())
        .expect("scripted");
    (engine, doc)
}

fn run_script(doc: &mut ScriptedDocument, js: &str) {
    doc.queue_script(Source::from_str_limited(js, 65_536).expect("source"))
        .expect("queue script");
    for _ in 0..32 {
        let _ = doc.poll_host_sources();
        if doc.run_next().expect("run").is_none() {
            let polled = doc.poll_host_sources().unwrap_or(0);
            if polled == 0 {
                break;
            }
        }
    }
}

fn console_messages(doc: &ScriptedDocument) -> Vec<String> {
    doc.take_console_messages()
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect()
}

/// Minimal valid WebAssembly module exporting `add(i32, i32) -> i32` and a
/// 1-page linear memory `mem`.
const MINIMAL_WASM_ADD: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, // \0asm
    0x01, 0x00, 0x00, 0x00, // version 1
    // Type section: 1 type (i32, i32) -> i32
    0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
    // Function section: 1 func of type 0
    0x03, 0x02, 0x01, 0x00, // Memory section: 1 memory, min=1, max=4
    0x05, 0x04, 0x01, 0x01, 0x01, 0x04,
    // Export section: "add" -> func 0, "mem" -> mem 0
    0x07, 0x0d, 0x02, 0x03, b'a', b'd', b'd', 0x00, 0x00, 0x03, b'm', b'e', b'm', 0x02, 0x00,
    // Code section: local.get 0, local.get 1, i32.add, end
    0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
];

#[derive(Debug)]
struct W4FetchHost;

impl FetchHost for W4FetchHost {
    fn base_url(&self) -> Option<Url> {
        Url::parse("https://example.test/", None).ok()
    }

    fn fetch(&self, request: ScriptRequest) -> Result<ScriptResponse, NetworkFailure> {
        let path = match request.url.path() {
            rustic_url::UrlPath::Opaque(s) => s.clone(),
            rustic_url::UrlPath::Segments(segs) => format!("/{}", segs.join("/")),
        };
        if path == "/worker.js" {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![(
                    "Content-Type".to_owned(),
                    b"application/javascript".to_vec(),
                )],
                body: b"self.onmessage = (e) => self.postMessage('echo:' + e.data);".to_vec(),
                reader: None,
            })
        } else if path == "/add.wasm" {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![("Content-Type".to_owned(), b"application/wasm".to_vec())],
                body: MINIMAL_WASM_ADD.to_vec(),
                reader: None,
            })
        } else {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 404,
                status_text: b"Not Found".to_vec(),
                headers: Vec::new(),
                body: Vec::new(),
                reader: None,
            })
        }
    }
}

#[test]
fn w4_workers_broadcast_channel_and_wasm_streaming_and_memory_growth() {
    let (_engine, mut doc) = scripted_page("<!doctype html><p>w4</p>");
    doc.set_document_url(Url::parse("https://example.test/", None).expect("url"))
        .expect("set url");
    doc.set_fetch_host(Rc::new(W4FetchHost))
        .expect("set fetch host");

    run_script(
        &mut doc,
        r#"
        const bc1 = new BroadcastChannel("rustic-ch");
        const bc2 = new BroadcastChannel("rustic-ch");
        bc2.onmessage = (ev) => console.log("bc=" + ev.data);
        bc1.postMessage("hello-bc");

        const w = new Worker("https://example.test/worker.js");
        w.onmessage = (ev) => console.log("worker=" + ev.data);
        w.postMessage("ping");

        WebAssembly.instantiateStreaming(fetch("https://example.test/add.wasm"))
            .then(({ instance }) => {
                const sum = instance.exports.add(19, 23);
                const prev = instance.exports.mem.grow(1);
                const pages = instance.exports.mem.buffer.byteLength / 65536;
                console.log("wasm=" + sum + ":" + prev + ":" + pages);
            });
        "#,
    );

    let logs = console_messages(&doc);
    assert!(logs.iter().any(|l| l == "bc=hello-bc"), "logs={logs:?}");
    assert!(
        logs.iter().any(|l| l == "worker=echo:ping"),
        "logs={logs:?}"
    );
    assert!(logs.iter().any(|l| l == "wasm=42:1:2"), "logs={logs:?}");
}

#[test]
fn w4_html_media_element_video_audio_playback_events_and_canplaytype() {
    let (_engine, mut doc) = scripted_page(
        "<!doctype html><video id='v' src='https://example.test/clip.mp4' controls></video>",
    );

    run_script(
        &mut doc,
        r#"
        const v = document.getElementById("v");
        const events = [];
        for (const name of ["play", "playing", "pause", "seeking", "seeked", "timeupdate", "volumechange"]) {
            v.addEventListener(name, () => events.push(name));
        }

        console.log("h264=" + v.canPlayType('video/mp4; codecs="avc1.42E01E"'));
        console.log("vp9=" + v.canPlayType('video/webm; codecs="vp9, opus"'));
        console.log("bad=" + v.canPlayType("video/unknown"));

        v.play().then(() => {
            console.log("playing=" + (!v.paused) + ":" + v.videoWidth + "x" + v.videoHeight);
            v.currentTime = 12.5;
            v.volume = 0.5;
            v.muted = true;
            v.pause();
            let threw = false;
            try { v.volume = 2.0; } catch (e) { threw = e instanceof RangeError; }
            console.log("state=" + v.paused + ":" + v.currentTime + ":" + v.volume + ":" + v.muted + ":" + threw);
            console.log("events=" + events.join(","));
        });

        const a = new Audio("https://example.test/tone.mp3");
        console.log("audio=" + a.tagName + ":" + a.readyState + ":" + a.buffered.length);
        "#,
    );

    let logs = console_messages(&doc);
    assert!(logs.iter().any(|l| l == "h264=probably"), "logs={logs:?}");
    assert!(logs.iter().any(|l| l == "vp9=probably"), "logs={logs:?}");
    assert!(logs.iter().any(|l| l == "bad="), "logs={logs:?}");
    assert!(
        logs.iter().any(|l| l == "playing=true:640x360"),
        "logs={logs:?}"
    );
    assert!(
        logs.iter().any(|l| l == "state=true:12.5:0.5:true:true"),
        "logs={logs:?}"
    );
    assert!(
        logs.iter().any(|l| l.starts_with("events=")
            && l.contains("play")
            && l.contains("pause")
            && l.contains("seeking")
            && l.contains("volumechange")),
        "logs={logs:?}"
    );
    assert!(logs.iter().any(|l| l == "audio=AUDIO:4:1"), "logs={logs:?}");
}

#[test]
fn w4_mse_sourcebuffer_append_evict_and_codecs_demux_sync() {
    let (_engine, mut doc) = scripted_page("<!doctype html><p>mse</p>");
    run_script(
        &mut doc,
        r#"
        console.log("mse-sup=" + MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"'));
        const ms = new MediaSource();
        const sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
        sb.appendBuffer(new Uint8Array([0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e]));
        const beforeLen = sb.buffered.length;
        sb.remove(0, 1);
        ms.endOfStream();
        console.log("mse-done=" + ms.readyState + ":" + beforeLen);
        "#,
    );

    let logs = console_messages(&doc);
    assert!(logs.iter().any(|l| l == "mse-sup=true"), "logs={logs:?}");
    assert!(
        logs.iter().any(|l| l == "mse-done=ended:1"),
        "logs={logs:?}"
    );

    // Verify rustic-codecs container sniffing and A/V sync clock directly.
    let mp4_ftyp = b"\x00\x00\x00\x14ftypisom\x00\x00\x02\x00isom";
    assert_eq!(sniff_container(mp4_ftyp), Some(ContainerFormat::IsoBmff));
    let webm_ebml = b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01";
    assert_eq!(sniff_container(webm_ebml), Some(ContainerFormat::WebM));

    let mut clock = AvSyncClock::new();
    clock.advance_audio(1.000);
    assert_eq!(clock.evaluate_video_frame(1.005), SyncDecision::PresentNow);
    assert!(matches!(
        clock.evaluate_video_frame(0.800),
        SyncDecision::DropLate { .. }
    ));
    assert!(matches!(
        clock.evaluate_video_frame(1.250),
        SyncDecision::Hold { .. }
    ));
}

#[test]
fn w4_canvas_2d_composited_pixels_offscreen_webgl_and_webgpu() {
    let (_engine, mut doc) = scripted_page(
        "<!doctype html><canvas id='c' width='64' height='64'></canvas><canvas id='gl' width='32' height='32'></canvas>",
    );

    run_script(
        &mut doc,
        r##"
        const c = document.getElementById("c");
        const ctx = c.getContext("2d");
        ctx.fillStyle = "#e11d48";
        ctx.fillRect(0, 0, 64, 64);

        const off = new OffscreenCanvas(32, 32);
        const octx = off.getContext("2d");
        octx.fillStyle = "#22c55e";
        octx.fillRect(0, 0, 32, 32);
        console.log("offscreen=" + off.width + "x" + off.height);

        const glc = document.getElementById("gl");
        const gl = glc.getContext("webgl2") || glc.getContext("webgl");
        console.log("webgl=" + Boolean(gl));
        if (gl) {
            gl.clearColor(0.0, 0.5, 1.0, 1.0);
            gl.clear(gl.COLOR_BUFFER_BIT);
        }

        console.log("has-gpu=" + Boolean(navigator.gpu));
        if (navigator.gpu) {
            navigator.gpu.requestAdapter().then((adapter) => {
                console.log("gpu-adapter=" + Boolean(adapter));
            });
        }
        "##,
    );

    let logs = console_messages(&doc);
    assert!(logs.iter().any(|l| l == "offscreen=32x32"), "logs={logs:?}");
    assert!(logs.iter().any(|l| l == "webgl=true"), "logs={logs:?}");
    assert!(logs.iter().any(|l| l == "has-gpu=true"), "logs={logs:?}");
    assert!(
        logs.iter().any(|l| l == "gpu-adapter=true"),
        "logs={logs:?}"
    );

    // Verify the <canvas> 2D backing store exported to the compositor has the
    // exact painted red pixels (#e11d48 -> R=225, G=29, B=72).
    let images = doc.canvas_images();
    assert!(
        !images.is_empty(),
        "expected painted <canvas> backing store"
    );
    let img = images
        .values()
        .find(|img| img.width() == 64 && img.height() == 64)
        .expect("64x64 2D canvas image");
    let px = img.pixels();
    assert_eq!((px[0], px[1], px[2], px[3]), (0xe1, 0x1d, 0x48, 0xff));
}

#[test]
fn w4_zen_live_window_sidebar_workspaces_tabs_collapse_and_compositing() {
    let browser = Browser::new(
        Target::Blank,
        "default".to_owned(),
        std::path::PathBuf::from("."),
    );
    let mut page = ViewPage::new_headless_for_test(browser, true);

    assert_eq!(page.sidebar_width(), 248.0);
    assert_eq!(page.tab_count(), 1);
    assert_eq!(page.zen_sidebar_state().workspace_index, 0);

    // Paint chrome, vertical sidebar, and New Tab page, then composite with
    // present_with_sidebar into a 1280x800 desktop window buffer.
    let win_w = 1280_u32;
    let win_h = 800_u32;
    let scale = 1.0;
    let top_h = page.chrome_height().round() as u32;
    let left_w = page.sidebar_width().round() as u32;
    let page_w = win_w - left_w;
    let page_h = win_h - top_h;

    let painted = page.paint((page_w, page_h), scale).expect("paint new tab");
    let chrome = page
        .chrome(win_w, scale)
        .expect("chrome")
        .expect("chrome surface");
    let sidebar = page
        .sidebar(left_w, page_h, scale)
        .expect("sidebar")
        .expect("sidebar surface");

    let mut buffer = vec![0_u32; (win_w * win_h) as usize];
    let (strip_h, sidebar_w) = present_with_sidebar(
        &painted.surface,
        Some(&chrome),
        Some(&sidebar),
        win_w,
        win_h,
        &mut buffer,
    );
    assert_eq!(strip_h, chrome.height());
    assert_eq!(sidebar_w, left_w);

    // Interactive sidebar clicks:
    // 1. Collapse sidebar (header toggle y=24) -> width shrinks 248 -> 62.
    let r = page.input(&Input::SidebarClick(220.0, 24.0));
    assert!(r.redraw);
    assert!(page.zen_sidebar_state().collapsed);
    assert_eq!(page.sidebar_width(), 62.0);

    // 2. Re-expand sidebar -> width returns 62 -> 248.
    let r = page.input(&Input::SidebarClick(30.0, 24.0));
    assert!(r.redraw);
    assert!(!page.zen_sidebar_state().collapsed);
    assert_eq!(page.sidebar_width(), 248.0);

    // 3. Switch workspace (row y=60, middle slot -> workspace 2 "Dev").
    let r = page.input(&Input::SidebarClick(124.0, 60.0));
    assert!(r.redraw);
    assert_eq!(page.zen_sidebar_state().workspace_index, 2);

    // Empty workspaces start with a fresh tab. Personal remains hidden.
    assert_eq!(page.tab_count(), 2);
    assert_eq!(page.active_tab_index(), 1);
    assert!(
        page.chrome_accessibility()
            .iter()
            .any(|n| n.label == "Dev workspace")
    );
    // 4. Click "+ New Tab" (row 1 at y = 124 + 38 + 10 = 172).
    let r = page.input(&Input::SidebarClick(80.0, 172.0));
    assert!(r.redraw);
    assert_eq!(page.tab_count(), 3);
    assert_eq!(page.active_tab_index(), 2);

    // 5. Click tab 0 (row 0 at y = 124 + 10 = 134).
    let r = page.input(&Input::SidebarClick(80.0, 134.0));
    assert!(r.redraw);
    assert_eq!(page.active_tab_index(), 1);

    // 6. Click bottom-right Settings button (inside bottom bar of page_h).
    let r = page.input(&Input::SidebarClick(220.0, f64::from(page_h) - 20.0));
    assert!(r.redraw);
    assert_eq!(
        *page.active_target(),
        Target::Internal(InternalPage::Settings)
    );

    // 7. Click essential pinned Google button (y = 98, x = 30).
    let r = page.input(&Input::SidebarClick(30.0, 98.0));
    assert!(r.redraw);
    assert_eq!(
        *page.active_target(),
        Target::Url("https://www.google.com/".to_owned())
    );
}

#[test]
fn sidebar_scroll_drag_and_middle_click_preserve_row_identity() {
    let mut browser = Browser::new(Target::Blank, "default".into(), ".".into());
    for _ in 0..14 {
        browser.apply(rustic_cli::browser::Command::NewTab);
    }
    let mut page = ViewPage::new_headless_for_test(browser, true);
    page.paint((600, 400), 1.).unwrap();
    page.sidebar(248, 400, 1.).unwrap();
    page.input(&Input::SidebarScroll(rustic_shell::ScrollInput::Lines(
        0., 1.,
    )));
    page.input(&Input::SidebarClick(40., 134.));
    assert_eq!(page.active_tab_index(), 8);
    page.input(&Input::SidebarDrop(Some((40., 172.))));
    assert_eq!(page.active_tab_index(), 9);
    page.input(&Input::SidebarMiddleClick(40., 134.));
    assert_eq!(page.tab_count(), 14);
    assert_eq!(page.active_tab_index(), 8);
}

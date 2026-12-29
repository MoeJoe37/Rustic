//! UI-02 desktop window (ADR 0065) and UI-01 browser shell (ADR 0074):
//! `rustic view` opens a native window and presents frames from a
//! long-lived renderer; without a window system it fails cleanly. A
//! scripted window (`RUSTIC_TEST_WINDOW_SCRIPT`) is resized, minimized and
//! restored by the real window system and driven through tabs, history,
//! address entry, find and zoom; the browser logs its state after each
//! frame. `render --report-scroll` reports where it painted.

#![cfg(feature = "window")]

use std::process::{Command, Output};

/// Serialize native window tests so concurrent `rustic view` processes do not
/// contend over the single display server / WindowServer session (fullscreen
/// spaces, occlusion, focus, and minimize/restore).
fn window_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn rustic(args: &[&str], display: bool) -> Output {
    let _guard = (args.first() == Some(&"view")).then(window_guard);
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
    command.args(args);
    if !display {
        command
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY");
    }
    command.output().expect("run rustic")
}

fn page(name: &str, html: &str) -> (std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("rustic-view-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let page = dir.join("page.html");
    std::fs::write(&page, html).unwrap();
    let shown = page.to_string_lossy().into_owned();
    (dir, shown)
}

const TALL: &str = "<!doctype html><body style=\"margin:0\"><div style=\"height:2000px;\
    background:#00f\"></div>";

#[test]
fn render_reports_the_clamped_snapped_scroll_position() {
    let (dir, page) = page("report", TALL);
    let out = dir.join("out.png").to_string_lossy().into_owned();
    let report = |scroll: &str, scale: &str| {
        let output = rustic(
            &[
                "render",
                "--viewport",
                "100x100",
                "--scale",
                scale,
                "--scroll",
                scroll,
                "--report-scroll",
                "--output",
                &out,
                &page,
            ],
            false,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert_eq!(report("0,150", "1"), "scroll 0,150\n");
    // Clamped to the 1900px range; snapped to half pixels at scale 2.
    assert_eq!(report("0,5000", "1"), "scroll 0,1900\n");
    assert_eq!(report("0,10.3", "2"), "scroll 0,10.5\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn view_presents_frames_in_a_window_or_fails_cleanly_without_one() {
    let (dir, page) = page("window", TALL);
    let has_display = ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if has_display {
        let output = rustic(
            &["view", "--exit-after", "2", "--window", "320x240", &page],
            true,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = rustic(&["view", "--exit-after", "1", &page], false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if cfg!(any(windows, target_os = "macos")) {
        // The window system is not found through environment variables
        // here: a desktop session presents and exits, a session without
        // one fails cleanly.
        assert!(
            output.status.success()
                || (output.status.code() == Some(1)
                    && stderr.contains("cannot reach the window system")),
            "{stderr}"
        );
    } else {
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("cannot reach the window system"));
    }
    // Launching `rustic view` with no file or URL opens a blank browser window
    // (used by desktop shortcuts and app launchers).
    let bare_view = rustic(&["view", "--exit-after", "1"], false);
    let bare_stderr = String::from_utf8_lossy(&bare_view.stderr);
    if has_window_system() {
        assert!(
            bare_view.status.success()
                || (bare_view.status.code() == Some(1)
                    && bare_stderr.contains("cannot reach the window system")),
            "{bare_stderr}"
        );
    } else {
        assert_eq!(bare_view.status.code(), Some(1), "{bare_stderr}");
        assert!(bare_stderr.contains("cannot reach the window system"));
    }
    // The window sets the view; bad options are usage errors.
    for bad in [
        vec!["view", "--viewport", "10x10", &page],
        vec!["view", "--window", "10x10", &page],
        vec!["view", "--exit-after", "0", &page],
    ] {
        assert_eq!(rustic(&bad, false).status.code(), Some(2), "{bad:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Whether this run can open windows: a desktop session on Windows and
/// macOS (the CI runners have one), a display on Linux.
fn has_window_system() -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        return true;
    }
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn scripted(script: &str, page: &str, env: &[(&str, &str)]) -> (Output, Vec<String>) {
    let _guard = window_guard();
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
    command
        .args(["view", "--window", "320x240", page])
        .env("RUSTIC_TEST_WINDOW_SCRIPT", script);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("run rustic");
    let lines = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("window: ").map(str::to_owned))
        .collect();
    (output, lines)
}

fn states(lines: &[String]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("state "))
        .collect()
}

const FINDABLE: &str = "<!doctype html><body style=\"margin:0\"><p>alpha beta gamma beta</p>\
    <div style=\"height:2000px;background:#00f\"></div><p>beta end</p>";

#[test]
fn the_window_follows_resizes_and_survives_minimize_and_restore() {
    if !has_window_system() {
        return;
    }
    let (dir, page) = page("lifecycle", FINDABLE);
    let (output, lines) = scripted("resize 400x300; minimize; restore; key End", &page, &[]);
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let opened = lines.iter().find(|l| l.starts_with("opened ")).unwrap();
    let scale: f64 = opened.rsplit(' ').next().unwrap().parse().unwrap();
    let device = |css: f64| (css * scale).round() as u32;
    // The window system applied the resize; the next frame has that size.
    let resized = format!("resized {}x{}", device(400.0), device(300.0));
    assert!(lines.iter().any(|l| l.starts_with(&resized)), "{lines:?}");
    let frame = format!("frame {}x{}", device(400.0), device(300.0));
    assert!(lines.iter().any(|l| l.starts_with(&frame)), "{lines:?}");
    // Nothing is presented while hidden: between "hidden" and "visible"
    // there is no frame.
    if let Some(hidden) = lines.iter().position(|l| l == "hidden") {
        let shown = lines[hidden..]
            .iter()
            .position(|l| l == "visible")
            .map_or(lines.len(), |at| hidden + at);
        assert!(
            !lines[hidden..shown].iter().any(|l| l.starts_with("frame ")),
            "{lines:?}"
        );
    }
    if cfg!(windows) {
        // Windows reports a minimized window as zero-sized.
        assert!(lines.iter().any(|l| l == "minimized"), "{lines:?}");
    }
    // After restoring, the page still answers: End scrolls to the bottom.
    let last = *states(&lines).last().unwrap();
    assert!(!last.contains("scroll=0,0 "), "{last}");
    assert!(lines.last().is_some_and(|l| l == "done"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `compositor.recovery`: a lost window surface is made again and the
/// page keeps presenting into it with its state intact.
#[test]
fn a_lost_window_surface_is_recreated_and_the_page_keeps_presenting() {
    if !has_window_system() {
        return;
    }
    let (dir, page) = page("surface", FINDABLE);
    let (output, lines) = scripted("lose-surface; key End; lose-surface; frame", &page, &[]);
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        lines.iter().filter(|l| *l == "surface dropped").count(),
        2,
        "{lines:?}"
    );
    assert_eq!(
        lines.iter().filter(|l| *l == "surface recreated").count(),
        2,
        "{lines:?}"
    );
    // Every drop is followed by a recreated surface, then a frame.
    for (at, _) in lines
        .iter()
        .enumerate()
        .filter(|(_, l)| *l == "surface dropped")
    {
        let rest = &lines[at..];
        let made = rest.iter().position(|l| l == "surface recreated").unwrap();
        assert!(
            rest[made..].iter().any(|l| l.starts_with("frame ")),
            "{lines:?}"
        );
    }
    // The page kept its state across the second loss: still scrolled.
    let last = *states(&lines).last().unwrap();
    assert!(!last.contains("scroll=0,0 "), "{last}");
    assert!(lines.last().is_some_and(|l| l == "done"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_browser_shell_drives_tabs_history_find_and_zoom() {
    if !has_window_system() {
        return;
    }
    let (dir, first) = page("shell", FINDABLE);
    let second = dir.join("second.html");
    std::fs::write(&second, "<!doctype html><p>second page").unwrap();
    let second = second.to_string_lossy().into_owned();
    let script = format!(
        "key mod+f; text beta; key Enter; key Enter; key Escape; \
         key mod+l; text {second}; key Enter; key mod+[; key mod+]; \
         key mod+t; text javascript:alert(1); key Enter; key Escape; key mod+w; \
         key mod+=; key mod+=; key mod+0; key mod+-; key F5"
    );
    let (output, lines) = scripted(&script, &first, &[]);
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let states = states(&lines);
    let has = |needle: &str| states.iter().any(|state| state.contains(needle));
    // Find: three matches; next moves to the second, then the third,
    // which is below the fold, so the page scrolled to it.
    assert!(
        has("focus=find load=idle history=1/1 zoom=1 scroll=0,0 find=0/3"),
        "{states:#?}"
    );
    assert!(has("find=1/3"), "{states:#?}");
    assert!(
        states
            .iter()
            .any(|s| s.contains("find=2/3") && !s.contains("scroll=0,0 "))
    );
    // Address entry navigates; back and forward walk the history.
    assert!(has("history=2/2"), "{states:#?}");
    assert!(has("history=1/2"), "{states:#?}");
    assert!(has("second.html"), "{states:#?}");
    // A new tab; a refused entry says why; closing returns to the first.
    assert!(has("tabs=2 active=1 focus=address"), "{states:#?}");
    assert!(
        has("notice=[javascript: addresses cannot be opened here"),
        "{states:#?}"
    );
    // Zoom in twice, reset, out once; reload settles again.
    assert!(has("zoom=1.25"), "{states:#?}");
    let last = *states.last().unwrap();
    assert!(
        last.starts_with("tabs=1 active=0 focus=page load=idle history=2/2 zoom=0.9"),
        "{last}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fractional_scales_size_the_page_in_device_pixels() {
    // X11 lets a test pick the scale; other systems use the display's.
    if cfg!(any(windows, target_os = "macos")) || std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let (dir, page) = page("scale", FINDABLE);
    let (output, lines) = scripted(
        "frame",
        &page,
        &[("WINIT_X11_SCALE_FACTOR", "1.5"), ("WAYLAND_DISPLAY", "")],
    );
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // 320x240 logical at 1.5: 480x360 device pixels; the 77px strip
    // takes 116 rows (115.5 rounded up).
    assert!(
        lines
            .iter()
            .any(|l| l == "frame 480x360 scale 1.5 strip 116"),
        "{lines:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A page whose focused field turns the page green once it holds the
/// composed text and a typed key. The field is not rendered (form controls
/// are not laid out yet), but focus, keys and composition reach it all the
/// same.
const COMPOSE: &str = "<!doctype html><body style=\"margin:0;background:rgb(255,0,0)\">\
    <input id=f style=\"display:none\"><script>\
    const f = document.getElementById('f'); f.focus();\
    f.addEventListener('input', () => { if (f.value == '日本x')\
      document.body.setAttribute('style', 'margin:0;background:rgb(0,128,0)'); });\
    </script>";

#[test]
fn input_methods_compose_into_the_focused_page_field() {
    if !has_window_system() {
        return;
    }
    let (dir, page) = page("compose", COMPOSE);
    let capture = dir.join("frames");
    std::fs::create_dir_all(&capture).unwrap();
    let (output, lines) = scripted(
        "frame; ime-on; preedit にほ; commit 日本; ime-off; key x; frame",
        &page,
        &[("RUSTIC_TEST_WINDOW_CAPTURE", &capture.to_string_lossy())],
    );
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let states = states(&lines);
    // The renderer reports the focused field, so the window enables its
    // input method there; the preedit is a composition in the page.
    assert!(states[0].contains("page-edit=field"), "{states:#?}");
    assert!(
        states.iter().any(|s| s.contains("page-edit=composing")),
        "{states:#?}"
    );
    assert!(states.last().unwrap().contains("page-edit=field"));
    // The last captured frame shows the page after `input` saw "日本x".
    assert_eq!(last_captured_pixel(&capture), [0, 128, 0, 255]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Red until clicked, then green: a page that keeps what happened to it.
const CLICKED: &str = "<!doctype html><body style=\"margin:0;background:rgb(255,0,0)\"><script>\
    document.addEventListener('click', () =>\
      document.body.setAttribute('style', 'margin:0;background:rgb(0,128,0)'));\
    </script>";

/// The pixel near the bottom-left corner of the last captured frame.
fn last_captured_pixel(capture: &std::path::Path) -> [u8; 4] {
    last_captured_corners(capture).0
}

/// The pixels near the bottom-left and bottom-right corners of the last
/// captured frame.
fn last_captured_corners(capture: &std::path::Path) -> ([u8; 4], [u8; 4]) {
    let mut frames: Vec<_> = std::fs::read_dir(capture)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    frames.sort_by_key(|path| {
        path.file_stem()
            .and_then(|stem| stem.to_str()?.strip_prefix("frame-")?.parse::<u32>().ok())
    });
    let bytes = std::fs::read(frames.last().unwrap()).unwrap();
    let image = rustic_codecs::decode_png(
        &bytes,
        rustic_codecs::PngLimits::default(),
        &rustic_base::CancellationToken::default(),
    )
    .unwrap();
    let row = (image.height as usize - 4) * image.width as usize;
    let pixel = |x: usize| -> [u8; 4] {
        let at = (row + x) * 4;
        image.pixels[at..at + 4].try_into().unwrap()
    };
    (pixel(4), pixel(image.width as usize - 4))
}

#[test]
fn background_tabs_keep_their_live_page() {
    if !has_window_system() {
        return;
    }
    let (dir, first) = page("background", CLICKED);
    let second = dir.join("second.html");
    std::fs::write(&second, "<!doctype html><p>second page").unwrap();
    let capture = dir.join("frames");
    std::fs::create_dir_all(&capture).unwrap();
    let script = format!(
        "click 100,180; frame; key mod+t; text {}; key Enter; frame; key mod+1; frame",
        second.to_string_lossy()
    );
    let (output, lines) = scripted(
        &script,
        &first,
        &[("RUSTIC_TEST_WINDOW_CAPTURE", &capture.to_string_lossy())],
    );
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let states = states(&lines);
    // Both tabs' pages are live while the second is shown.
    assert!(
        states
            .iter()
            .any(|s| s.starts_with("tabs=2 active=1") && s.ends_with("live-pages=2")),
        "{states:#?}"
    );
    // Back on the first tab, the page still has its click: it was not
    // loaded again.
    let last = *states.last().unwrap();
    assert!(last.starts_with("tabs=2 active=0"), "{last}");
    assert_eq!(last_captured_pixel(&capture), [0, 128, 0, 255]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The curated site corpus (`tests/corpus`, ADR 0074): each page checks
/// its own layout, images, events or timers and turns its bottom-left
/// square from red to green when they hold. Every page runs in the
/// desktop alpha's window, driven by the real window system, on each
/// desktop platform CI covers.
#[test]
fn the_curated_site_corpus_runs_in_the_desktop_window() {
    if !has_window_system() {
        return;
    }
    let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus");
    // The browser strip (tab row, toolbar and boundary: 77px) is above
    // the page.
    let pages = [
        ("article", "frame"),
        ("blog", "frame"),
        ("landing", "frame"),
        ("gallery", "frame; frame"),
        ("docs", "frame; wheel 0,-5; frame"),
        ("app", "frame; click 180,97; frame"),
        (
            "motion",
            "frame; frame; frame; frame; frame; frame; frame; frame",
        ),
        ("world", "frame"),
        ("keys", "frame; key a; key shift+B; key Enter; frame"),
    ];
    let scratch = std::env::temp_dir().join(format!("rustic-corpus-{}", std::process::id()));
    let mut failures = Vec::new();
    let _guard = window_guard();
    for (name, script) in pages {
        let capture = scratch.join(name);
        std::fs::create_dir_all(&capture).unwrap();
        let page = corpus.join(format!("{name}.html"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
        command
            .args(["view", "--window", "800x600"])
            .arg(&page)
            .env("RUSTIC_TEST_WINDOW_SCRIPT", script)
            .env("RUSTIC_TEST_WINDOW_CAPTURE", &capture);
        let output = command.output().expect("run rustic");
        if !output.status.success() {
            failures.push(format!(
                "{name}: exit {:?}\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            ));
            continue;
        }
        let (status, corner) = last_captured_corners(&capture);
        if status != [0, 128, 0, 255] {
            failures.push(format!(
                "{name}: status {status:?}\n{}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        // The sticky footer is read from the frame: script rectangles do
        // not re-solve sticky boxes yet (TD-180).
        if name == "docs" && corner != [0, 51, 102, 255] {
            failures.push(format!("docs: sticky footer {corner:?}"));
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A page that turns green when it comes back from the back/forward
/// cache with its interval timer frozen while it was away, and its
/// timers running again after (ADR 0118).
const CACHED: &str = "<!doctype html><body style=\"margin:0;background:rgb(255,0,0)\"><script>\
    var ticks = 0, atHide = -1;\
    setInterval(() => ticks++, 20);\
    addEventListener('pagehide', e => { if (e.persisted) atHide = ticks; });\
    addEventListener('pageshow', e => {\
      if (e.persisted && atHide === ticks) setTimeout(() =>\
        document.body.setAttribute('style', 'margin:0;background:rgb(0,128,0)'), 30);\
    });\
    </script>EXTRA";

/// Visit `/`, then `/b` by address entry, then go back, in a window
/// granted the fixture `server`; the states and the last frame's pixel.
fn back_and_forth(
    server: &rustic_net::fixture::FixtureServer,
    capture: &std::path::Path,
) -> (Output, Vec<String>, [u8; 4]) {
    std::fs::create_dir_all(capture).unwrap();
    let grant = format!("http://a.test={}", server.address());
    let _guard = window_guard();
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args([
            "view",
            "--window",
            "320x240",
            "--allow-origin",
            &grant,
            "http://a.test/",
        ])
        .env(
            "RUSTIC_TEST_WINDOW_SCRIPT",
            "frame; frame; key mod+l; text http://a.test/b; key Enter; frame; \
             key mod+[; frame; frame; frame",
        )
        .env("RUSTIC_TEST_WINDOW_CAPTURE", capture)
        .output()
        .expect("run rustic");
    let lines = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("window: ").map(str::to_owned))
        .collect();
    let pixel = last_captured_pixel(capture);
    (output, lines, pixel)
}

fn cache_server(
    first: &'static str,
    headers: &'static [(&'static str, &'static str)],
) -> rustic_net::fixture::FixtureServer {
    use rustic_net::fixture::{FixtureServer, Reply};
    let page = CACHED.replace("EXTRA", first);
    let page: &'static [u8] = Box::leak(page.into_bytes().into_boxed_slice());
    let mut first_headers = vec![("Content-Type", "text/html")];
    first_headers.extend_from_slice(headers);
    FixtureServer::start([
        ("/", Reply::response(200, &first_headers, page)),
        (
            "/b",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                b"<!doctype html><p>second",
            ),
        ),
    ])
    .unwrap()
}

#[test]
fn back_restores_the_frozen_page_from_the_back_forward_cache() {
    if !has_window_system() {
        return;
    }
    let server = cache_server("", &[]);
    let dir = std::env::temp_dir().join(format!("rustic-view-bfcache-{}", std::process::id()));
    let (output, lines, pixel) = back_and_forth(&server, &dir.join("frames"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{lines:?}\n{stderr}");
    let states = states(&lines);
    // The first page was frozen, then given back without a reload.
    assert!(
        states.iter().any(|s| s.contains("bfcache=1 restored=0")),
        "{states:#?}"
    );
    let last = *states.last().unwrap();
    assert!(last.contains("history=1/2"), "{last}");
    assert!(last.contains("restored=1"), "{last}");
    let requests = server.requests();
    assert_eq!(
        requests.iter().filter(|r| r.target == "/").count(),
        1,
        "{requests:?}"
    );
    // `pageshow` saw `persisted`, its timers had not run while frozen, and
    // they run again: the page turned itself green.
    assert_eq!(pixel, [0, 128, 0, 255], "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A page's extra markup, its response headers and why the cache refuses
/// it.
type Case = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
);

#[test]
fn unload_listeners_and_no_store_keep_pages_out_of_the_cache() {
    if !has_window_system() {
        return;
    }
    let cases: [Case; 2] = [
        (
            "<script>addEventListener('unload', () => {});</script>",
            &[],
            "unload-listener",
        ),
        (
            "",
            &[("Cache-Control", "private, no-store")],
            "cache-control-no-store",
        ),
    ];
    for (index, (extra, headers, reason)) in cases.into_iter().enumerate() {
        let server = cache_server(extra, headers);
        let dir = std::env::temp_dir().join(format!(
            "rustic-view-no-bfcache-{index}-{}",
            std::process::id()
        ));
        let (output, lines, pixel) = back_and_forth(&server, &dir.join("frames"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{lines:?}\n{stderr}");
        assert!(
            stderr.contains(&format!("back/forward cache: page not kept (\"{reason}\")")),
            "{stderr}"
        );
        let last = *states(&lines).last().unwrap();
        assert!(last.contains("history=1/2"), "{last}");
        // Only the second page, left by going back, is cached.
        assert!(last.contains("bfcache=1 restored=0"), "{last}");
        // Back loaded the page again: a second request, and no persisted
        // `pageshow`, so it stays red.
        let requests = server.requests();
        assert_eq!(requests.iter().filter(|r| r.target == "/").count(), 2);
        assert_eq!(pixel, [255, 0, 0, 255]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A page that turns green once it has been hidden and shown again
/// (`visibilitychange`, ADR 0119).
const VISIBILITY: &str = "<!doctype html><body style=\"margin:0;background:rgb(255,0,0)\"><script>\
    var seen = [];\
    document.addEventListener('visibilitychange', () => {\
      seen.push(document.visibilityState + ':' + document.hidden);\
      if (seen.join() === 'hidden:true,visible:false')\
        document.body.setAttribute('style', 'margin:0;background:rgb(0,128,0)');\
    });\
    </script>";

#[test]
fn background_tabs_are_hidden_and_shown_again() {
    if !has_window_system() {
        return;
    }
    let (dir, first) = page("visibility", VISIBILITY);
    let second = dir.join("second.html");
    std::fs::write(&second, "<!doctype html><p>second page").unwrap();
    let capture = dir.join("frames");
    std::fs::create_dir_all(&capture).unwrap();
    let script = format!(
        "frame; key mod+t; text {}; key Enter; frame; frame; key mod+1; frame; frame",
        second.to_string_lossy()
    );
    let (output, lines) = scripted(
        &script,
        &first,
        &[("RUSTIC_TEST_WINDOW_CAPTURE", &capture.to_string_lossy())],
    );
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let last = *states(&lines).last().unwrap();
    assert!(last.starts_with("tabs=2 active=0"), "{last}");
    // The first page saw `hidden` while the second tab was shown, then
    // `visible`, without loading again.
    assert_eq!(last_captured_pixel(&capture), [0, 128, 0, 255]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn critical_memory_pressure_discards_background_tabs() {
    if !has_window_system() {
        return;
    }
    let (dir, first) = page("pressure", CLICKED);
    let second = dir.join("second.html");
    std::fs::write(&second, "<!doctype html><p>second page").unwrap();
    let capture = dir.join("frames");
    std::fs::create_dir_all(&capture).unwrap();
    let script = format!(
        "click 100,180; frame; key mod+t; text {}; key Enter; frame; frame; key mod+1; \
         frame; frame",
        second.to_string_lossy()
    );
    let (output, lines) = scripted(
        &script,
        &first,
        &[
            ("RUSTIC_TEST_WINDOW_CAPTURE", &capture.to_string_lossy()),
            ("RUSTIC_TEST_MEMORY_PRESSURE", "critical"),
        ],
    );
    assert!(
        output.status.success(),
        "{lines:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let states = states(&lines);
    // The first tab's page was discarded while the second was shown ...
    assert!(
        states
            .iter()
            .any(|s| s.starts_with("tabs=2 active=1") && s.contains("discarded=1")),
        "{states:#?}"
    );
    // ... so back on it, the page loaded again and lost its click.
    let last = *states.last().unwrap();
    assert!(last.starts_with("tabs=2 active=0"), "{last}");
    assert_eq!(last_captured_pixel(&capture), [255, 0, 0, 255]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn speculation_rules_prefetch_answers_the_next_navigation() {
    use rustic_net::fixture::{FixtureServer, Reply};
    if !has_window_system() {
        return;
    }
    let html = [("Content-Type", "text/html")];
    let server = FixtureServer::start([
        (
            "/",
            Reply::response(
                200,
                &html,
                b"<!doctype html><script type=speculationrules>\
                  {\"prefetch\": [{\"source\": \"list\", \"urls\": [\"/b\"]}]}\
                  </script><p>first",
            ),
        ),
        (
            "/b",
            Reply::response(200, &html, b"<!doctype html><p>second"),
        ),
    ])
    .unwrap();
    let grant = format!("http://a.test={}", server.address());
    let _guard = window_guard();
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args([
            "view",
            "--window",
            "320x240",
            "--allow-origin",
            &grant,
            "http://a.test/",
        ])
        .env(
            "RUSTIC_TEST_WINDOW_SCRIPT",
            "frame; frame; frame; key mod+l; text http://a.test/b; key Enter; frame; frame",
        )
        .output()
        .expect("run rustic");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("window: ").map(str::to_owned))
        .collect();
    let last = *states(&lines).last().unwrap();
    assert!(last.contains("history=2/2"), "{last}");
    // The second page was fetched once, by the prefetch, and the
    // navigation took that response.
    let requests = server.requests();
    let second: Vec<_> = requests.iter().filter(|r| r.target == "/b").collect();
    assert_eq!(second.len(), 1, "{requests:?}");
    assert!(
        second[0]
            .headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("sec-purpose") && value == "prefetch"),
        "{requests:?}"
    );
}

/// HAR-04: a setting changed on `rustic://settings` is saved in the
/// profile and is there after a restart; a key administrator policy sets
/// is shown as managed and cannot be changed.
#[test]
fn settings_persist_across_restarts_and_policy_locks_them() {
    if !has_window_system() {
        return;
    }
    use rustic_cli::settings_page::{Hit, PageState, layout};
    use rustic_harness::settings::Settings;
    let dir = std::env::temp_dir().join(format!("rustic-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let profile = dir.join("profile");
    // Where the bookmarks-bar switch is on a 900px-wide page, in window
    // pixels (the page starts under the 77px strip).
    let (hits, _) = layout(&Settings::new(), &PageState::default(), 900.0);
    let (_, (x, y, w, h)) = *hits
        .iter()
        .find(|(hit, _)| *hit == Hit::Toggle("appearance.bookmarks_bar"))
        .unwrap();
    let click = format!(
        "click {},{}",
        (x + w / 2.0).round(),
        (y + h / 2.0 + 77.0).round()
    );
    let _guard = window_guard();
    let run = |script: &str, policy: Option<&std::path::Path>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
        command
            .args(["view", "--window", "900x700", "--profile"])
            .arg(&profile)
            .arg("about:blank")
            .env("RUSTIC_TEST_WINDOW_SCRIPT", script)
            .env_remove("RUSTIC_THEME")
            .env_remove("RUSTIC_POLICY_FILE");
        if let Some(policy) = policy {
            command.env("RUSTIC_POLICY_FILE", policy);
        }
        let output = command.output().expect("run rustic");
        let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("window: state ").map(str::to_owned))
            .collect();
        (output, lines)
    };
    let open = "key mod+l; text rustic://settings; key Enter; frame";
    let (output, lines) = run(&format!("{open}; {click}; frame"), None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let last = lines.last().expect("a state");
    assert!(last.contains("address=rustic://settings"), "{last}");
    assert!(
        last.contains("settings=[appearance.bookmarks_bar=true]"),
        "{last}"
    );
    // A restart with the same profile has it.
    let (_, lines) = run("frame", None);
    let last = lines.last().expect("a state");
    assert!(
        last.contains("settings=[appearance.bookmarks_bar=true]"),
        "{last}"
    );
    // Policy turns it off and locks it: the switch is gone, so the same
    // click changes nothing.
    let policy = dir.join("policy");
    std::fs::write(
        &policy,
        "rustic-policy 1\nappearance.bookmarks_bar = false\n",
    )
    .unwrap();
    let (_, lines) = run(&format!("{open}; {click}; frame"), Some(&policy));
    let last = lines.last().expect("a state");
    assert!(last.contains("appearance.bookmarks_bar!=false"), "{last}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// HAR-08: a download through the window is saved to the granted
/// directory, listed (a program flagged as dangerous), carries the
/// platform's quarantine mark, and the list survives a restart.
#[test]
fn downloads_are_listed_marked_and_kept() {
    if !has_window_system() {
        return;
    }
    use rustic_net::fixture::{FixtureServer, Reply};
    let server = FixtureServer::start([(
        "/setup",
        Reply::response(
            200,
            &[
                ("Content-Type", "application/octet-stream"),
                ("Content-Disposition", "attachment; filename=\"setup.exe\""),
            ],
            b"MZ-not-really",
        ),
    )])
    .unwrap();
    let dir = std::env::temp_dir().join(format!("rustic-view-downloads-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let saved = dir.join("saved");
    std::fs::create_dir_all(&saved).unwrap();
    let profile = dir.join("profile");
    let grant = format!("http://a.test={}", server.address());
    let _guard = window_guard();
    let run = |target: &str, script: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
            .args([
                "view",
                "--window",
                "640x480",
                "--allow-origin",
                &grant,
                "--download-dir",
            ])
            .arg(&saved)
            .arg("--profile")
            .arg(&profile)
            .arg(target)
            .env("RUSTIC_TEST_WINDOW_SCRIPT", script)
            .output()
            .expect("run rustic");
        let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("window: state ").map(str::to_owned))
            .collect();
        (output, lines)
    };
    let (output, lines) = run("http://a.test/setup", "frame; frame; frame");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let last = lines.last().expect("a state");
    assert!(last.contains("notice=[Downloaded setup.exe"), "{last}");
    assert!(last.contains("downloads=1"), "{last}");
    let file = saved.join("setup.exe");
    assert_eq!(std::fs::read(&file).unwrap(), b"MZ-not-really");
    // The mark: Windows' Zone.Identifier stream, macOS's quarantine
    // attribute, the freedesktop origin attribute where `getfattr` exists.
    let mark = if cfg!(windows) {
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::read_to_string(&stream).ok()
    } else if cfg!(target_os = "macos") {
        Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(&file)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Command::new("getfattr")
            .args(["--only-values", "-n", "user.xdg.origin.url"])
            .arg(&file)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let linux_without_attr = !cfg!(any(windows, target_os = "macos"))
        && Command::new("setfattr").arg("--version").output().is_err();
    if !linux_without_attr {
        let mark = mark.expect("a quarantine mark");
        if cfg!(windows) {
            assert!(mark.contains("ZoneId=3"), "{mark}");
        } else if cfg!(target_os = "macos") {
            assert!(mark.starts_with("0081;"), "{mark}");
        } else {
            assert_eq!(mark, "http://a.test/setup");
        }
    }
    // The list survives a restart, and its page warns about the program.
    let (_, lines) = run("rustic://downloads", "frame");
    let last = lines.last().expect("a state");
    assert!(last.contains("downloads=1"), "{last}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// HAR-09: a browser killed mid-session reopens its tabs (the session is
/// written after every change), and a private window writes nothing.
#[test]
fn a_killed_session_is_restored_and_private_windows_write_nothing() {
    if !has_window_system() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("rustic-session-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.html");
    let b = dir.join("b.html");
    std::fs::write(&a, "<!doctype html><p>a").unwrap();
    std::fs::write(&b, "<!doctype html><p>b").unwrap();
    let profile = dir.join("profile");
    let _guard = window_guard();
    let run = |args: &[&std::ffi::OsStr], script: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
            .args(["view", "--window", "480x320"])
            .args(args)
            .env("RUSTIC_TEST_WINDOW_SCRIPT", script)
            .output()
            .expect("run rustic");
        let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("window: state ").map(str::to_owned))
            .collect();
        (output, lines)
    };
    let p = profile.as_os_str();
    // Two tabs, the second pinned. Nothing is written when the window
    // closes: the session on disk is the one saved as the tabs changed,
    // which is what a killed process leaves behind.
    let script = format!(
        "frame; key mod+t; text {}; key Enter; frame; key mod+alt+p; frame",
        b.display()
    );
    let (output, _) = run(
        &[std::ffi::OsStr::new("--profile"), p, a.as_os_str()],
        &script,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (output, lines) = run(
        &[
            std::ffi::OsStr::new("--profile"),
            p,
            std::ffi::OsStr::new("about:blank"),
        ],
        "frame",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let last = lines.last().expect("a state");
    assert!(last.starts_with("tabs=2 active=0"), "{last}");
    assert!(last.contains("b.html"), "{last}");
    // A private window leaves no file behind.
    let before: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let (output, lines) = run(
        &[std::ffi::OsStr::new("--private"), a.as_os_str()],
        "frame; key mod+t; text rustic://settings; key Enter; frame",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(lines.last().is_some_and(|l| l.contains("tabs=2")));
    let after: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(before, after);
    let _ = std::fs::remove_dir_all(&dir);
}

/// HAR-10: zoom is remembered per site across a restart, view source and
/// reader mode open, and print and save write into the download folder.
#[test]
fn page_tools_zoom_source_reader_print_and_save() {
    if !has_window_system() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("rustic-tools-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus/article_reader.html");
    let profile = dir.join("profile");
    let _guard = window_guard();
    let run = |script: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
            .args(["view", "--window", "640x480", "--download-dir"])
            .arg(&out)
            .arg("--profile")
            .arg(&profile)
            .arg(&corpus)
            .env("RUSTIC_TEST_WINDOW_SCRIPT", script)
            .output()
            .expect("run rustic");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("window: state ").map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let view_source = if cfg!(target_os = "macos") {
        "mod+alt+u"
    } else {
        "mod+u"
    };
    let script = format!(
        "frame; key mod+=; key mod+=; frame; key mod+alt+r; frame; key mod+alt+r; \
                      key {view_source}; frame; key mod+p; key mod+s; frame"
    );
    let states = run(&script);
    assert!(
        states.iter().any(|s| s.contains("zoom=1.25")),
        "{states:#?}"
    );
    assert!(
        states.iter().any(|s| s.contains("address=reader:")),
        "{states:#?}"
    );
    let last = states.last().unwrap();
    assert!(
        last.contains("address=view-source:") && last.contains("downloads=2"),
        "{last}"
    );
    let mut names: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["article_reader.html", "article_reader.pdf"]);
    assert!(
        std::fs::read(out.join("article_reader.pdf"))
            .unwrap()
            .starts_with(b"%PDF")
    );
    // The site's zoom comes back with the page in a new run.
    let states = run("frame; key mod+1; frame");
    assert!(states.last().unwrap().contains("zoom=1.25"), "{states:#?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// HAR-11: the Shields badge counts what the filtering engine blocked on
/// the page, the panel turns Shields down for the site, and full screen
/// comes and goes with F11 (Ctrl+Cmd+F on macOS) and Escape.
#[test]
fn shields_count_blocked_requests_and_full_screen_toggles() {
    if !has_window_system() {
        return;
    }
    use rustic_net::fixture::{FixtureServer, Reply};
    let server = FixtureServer::start([
        (
            "/",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                b"<!doctype html><body style=margin:0><img src=http://ads.test/banner.png>\
                  <img src=http://ads.test/pixel.png><p>page</p>",
            ),
        ),
        (
            "/banner.png",
            Reply::response(200, &[("Content-Type", "image/png")], b"x"),
        ),
        (
            "/pixel.png",
            Reply::response(200, &[("Content-Type", "image/png")], b"x"),
        ),
    ])
    .unwrap();
    let dir = std::env::temp_dir().join(format!("rustic-shields-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("list.txt");
    std::fs::write(&list, "||ads.test^\n").unwrap();
    let a = format!("http://a.test={}", server.address());
    let ads = format!("http://ads.test={}", server.address());
    let fullscreen = if cfg!(target_os = "macos") {
        "ctrl+cmd+f"
    } else {
        "F11"
    };
    // 640px wide: the Shields button is at x 564-596 of the toolbar, and
    // the panel's switch at x 572-620 of its second row.
    let script = format!(
        "frame; frame; frame; click 580,56; frame; click 596,131; frame; key {fullscreen}; frame; \
         key Escape; frame"
    );
    let _guard = window_guard();
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args([
            "view",
            "--window",
            "640x400",
            "--allow-origin",
            &a,
            "--allow-origin",
            &ads,
        ])
        .arg("--filter-list")
        .arg(&list)
        .arg("http://a.test/")
        .env("RUSTIC_TEST_WINDOW_SCRIPT", script)
        .env("WINIT_X11_SCALE_FACTOR", "1")
        .output()
        .expect("run rustic");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let states: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("window: state ").map(str::to_owned))
        .collect();
    // The badge is the engine's own count for the site: both images,
    // each blocked once for the preload scanner and once for the parser.
    let count = |s: &str| {
        s.split("shields=")
            .nth(1)
            .and_then(|rest| rest.split([' ', '-']).next())
            .and_then(|n| n.parse::<u64>().ok())
    };
    let blocked = states.iter().filter_map(|s| count(s)).max().unwrap_or(0);
    assert!(blocked >= 2, "{states:#?}");
    assert!(
        states
            .iter()
            .any(|s| s.contains(&format!("shields={blocked}-down"))),
        "{states:#?}"
    );
    assert!(
        states.iter().any(|s| s.contains("fullscreen=1")),
        "{states:#?}"
    );
    assert!(
        states.last().unwrap().contains("fullscreen=0"),
        "{states:#?}"
    );
    let requests = server.requests();
    assert!(
        !requests.iter().any(|r| r.target.ends_with(".png")),
        "nothing blocked got through"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// HAR-14: the browser is usable from the keyboard alone: every page of
/// the browser, tabs, the address field, find, zoom, pinning, reopening a
/// closed tab, tab search, reader mode, view source and full screen are
/// reached with shortcuts, and Escape leaves each mode.
#[test]
fn the_browser_works_from_the_keyboard_alone() {
    if !has_window_system() {
        return;
    }
    let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus/article_reader.html");
    let fullscreen = if cfg!(target_os = "macos") {
        "ctrl+cmd+f"
    } else {
        "F11"
    };
    let (settings, history, downloads, bookmarks, view_source) = if cfg!(target_os = "macos") {
        ("mod+,", "mod+y", "mod+shift+j", "mod+alt+b", "mod+alt+u")
    } else {
        ("mod+,", "mod+h", "mod+j", "mod+shift+o", "mod+u")
    };
    let script = format!(
        "frame; key mod+f; text the; key Enter; key Escape; key mod+=; key mod+0; \
         key {settings}; frame; key {history}; frame; key {downloads}; frame; key {bookmarks}; frame; \
         key mod+1; key mod+alt+p; key mod+alt+r; frame; key mod+alt+r; key {view_source}; frame; \
         key mod+w; key mod+shift+t; frame; key mod+shift+a; text reader; key Enter; frame; \
         key {fullscreen}; frame; key Escape; key mod+l; text about:blank; key Escape; frame"
    );
    let (output, lines) = scripted(&script, &corpus.to_string_lossy(), &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let states = states(&lines);
    let seen = |needle: &str| states.iter().any(|s| s.contains(needle));
    for needle in [
        "find=",
        "address=rustic://settings",
        "address=rustic://history",
        "address=rustic://downloads",
        "address=rustic://bookmarks",
        "address=reader:",
        "address=view-source:",
        "fullscreen=1",
    ] {
        assert!(seen(needle), "{needle}: {states:#?}");
    }
    let last = states.last().unwrap();
    assert!(
        last.contains("fullscreen=0") && last.contains("focus=page"),
        "{last}"
    );
}

#[test]
fn live_sidebar_switches_workspaces_and_restores_the_active_tab() {
    if !has_window_system() {
        return;
    }
    let _guard = window_guard();
    let (dir, file) = page("workspaces", FINDABLE);
    let out = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(["view", "--window", "900x640", &file])
        .env("RUSTIC_ZEN_SIDEBAR", "1")
        .env(
            "RUSTIC_TEST_WINDOW_SCRIPT",
            "click 124,137;key mod+t;key mod+shift+1;key mod+shift+3;click 50,214;key mod+shift+Down",
        )
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{log} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<_> = log
        .lines()
        .filter(|l| l.starts_with("window: state"))
        .collect();
    assert_eq!(rows.len(), 7, "{log}");
    for (row, expected) in rows.iter().zip([
        "1 active=0",
        "2 active=1",
        "3 active=2",
        "3 active=0",
        "3 active=2",
        "3 active=1",
        "3 active=2",
    ]) {
        assert!(row.contains(&format!("tabs={expected}")), "{log}");
        assert!(!row.contains("load=failed"), "{log}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn shared_http_cache_and_warm_renderer_reuse_assets_across_navigations() {
    use rustic_net::fixture::{FixtureServer, Reply};
    if !has_window_system() {
        return;
    }
    let html = [("Content-Type", "text/html")];
    let css = [
        ("Content-Type", "text/css"),
        ("Cache-Control", "public, max-age=3600, immutable"),
    ];
    let server = FixtureServer::start([
        (
            "/p1",
            Reply::response(
                200,
                &html,
                b"<!doctype html><link rel=stylesheet href=/shared.css><p>one",
            ),
        ),
        (
            "/p2",
            Reply::response(
                200,
                &html,
                b"<!doctype html><link rel=stylesheet href=/shared.css><p>two",
            ),
        ),
        (
            "/shared.css",
            Reply::response(200, &css, b"body{color:navy}"),
        ),
    ])
    .unwrap();
    let grant = format!("http://cache.test={}", server.address());
    let _guard = window_guard();
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args([
            "view",
            "--window",
            "320x240",
            "--allow-origin",
            &grant,
            "http://cache.test/p1",
        ])
        .env(
            "RUSTIC_TEST_WINDOW_SCRIPT",
            "frame; frame; key mod+l; text http://cache.test/p2; key Enter; frame; frame",
        )
        .output()
        .expect("run rustic");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("window: ").map(str::to_owned))
        .collect();
    let last = *states(&lines).last().unwrap();
    assert!(last.contains("history=2/2"), "{last}");
    assert!(!last.contains("load=failed"), "{last}");
    let requests = server.requests();
    let css_hits: Vec<_> = requests
        .iter()
        .filter(|r| r.target == "/shared.css")
        .collect();
    assert_eq!(
        css_hits.len(),
        1,
        "second navigation must reuse /shared.css from SharedCaches: {requests:?}"
    );
}

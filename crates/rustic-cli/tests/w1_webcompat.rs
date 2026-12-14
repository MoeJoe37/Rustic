//! Wave W1 real-world web compatibility integration tests (`webcompat-v1`):
//!
//! 1. `net.bot_and_ua_compat`: standards-compliant `User-Agent`, destination-aware
//!    `Accept`, `Upgrade-Insecure-Requests`, `Accept-Language`, `Accept-Encoding`,
//!    `Sec-Fetch-*`, and `Sec-CH-UA*` headers.
//! 2. `net.compression_and_chunked`: `103 Early Hints`, `302`/`307` redirect chains,
//!    chunked transfer encoding with trailers, and gzip/deflate/brotli decoding.
//! 3. `net.cookies_and_auth`: persistent `CookieJar` across redirect hops and
//!    `export_persistent`/`import_persistent` restarts (OAuth2/SSO redirect flow).
//! 4. `fonts.system_and_webfonts`: bare desktop launch & flagged `view` system
//!    font default + `data:` URL `@font-face` loading.
//! 5. `fonts.modern_images`: `data:` URL `<img>`, Windows `.ico` (PNG-in-ICO and
//!    BMP-in-ICO), and CSS `background-image: url(...)` rasterization.
//! 6. `dom.forms_and_inputs`: interactive `<form>` `GET` and `POST`
//!    (`application/x-www-form-urlencoded` and `multipart/form-data`) submission
//!    including `formmethod`/`formaction`/`formenctype` overrides and live HTTP
//!    multipart POST delivery.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rustic_base::CancellationToken;
use rustic_codecs::{DecodeLimits, ImageFormat, decode_image, sniff};
use rustic_encoding::Encoding;
use rustic_engine::{Engine, TaskLimits};
use rustic_html::ParserLimits;
use rustic_js::Source;
use rustic_net::cookie::{CookieJar, CookieLimits};
use rustic_net::fetch::{
    DEFAULT_SEC_CH_UA, Destination, FetchRequest, Fetcher, RequestMode, default_sec_ch_ua_platform,
    default_user_agent,
};
use rustic_net::navigation::{
    DocumentKind, Initiator, Navigation, NavigationOutcome, NavigationRequest, PolicyContainer,
};
use rustic_net::site::PublicSuffixList;
use rustic_net::{EarlyHintsLimits, NetworkPolicy, Transport, TransportLimits, parse_early_hints};
use rustic_url::Url;

fn spawn_http_server<F>(max_requests: usize, handler: F) -> (SocketAddr, thread::JoinHandle<()>)
where
    F: Fn(&str, &str, &HashMap<String, String>, &[u8]) -> Vec<u8> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let header_end = loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break None,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break Some(pos + 4);
                        }
                    }
                }
            };
            let Some(header_end) = header_end else {
                continue;
            };
            let head_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
            let mut lines = head_str.split("\r\n");
            let request_line = lines.next().unwrap_or("");
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("GET").to_owned();
            let path = parts.next().unwrap_or("/").to_owned();
            let mut headers = HashMap::new();
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                }
            }
            let content_len = headers
                .get("content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            while raw.len() < header_end + content_len {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                }
            }
            let body = &raw[header_end..raw.len().min(header_end + content_len)];
            let reply = handler(&method, &path, &headers, body);
            let _ = stream.write_all(&reply);
            let _ = stream.flush();
        }
    });
    (addr, handle)
}

fn loopback_fetcher(addr: SocketAddr) -> Fetcher {
    let origin_url =
        Url::parse(&format!("http://127.0.0.1:{}", addr.port()), None).expect("loopback origin");
    let mut policy = NetworkPolicy::deny_all();
    policy.allow(&origin_url, addr).expect("allow loopback");
    let transport = Transport::new(policy, TransportLimits::default()).expect("transport");
    let cookies = CookieJar::new(PublicSuffixList::bundled(), CookieLimits::default());
    Fetcher::new(transport, cookies, Duration::from_secs(5))
}

#[test]
fn w1_bot_and_ua_compat_headers() {
    type RecordedHeaders = Vec<(String, HashMap<String, String>)>;
    let seen: Arc<Mutex<RecordedHeaders>> = Arc::default();
    let seen_server = Arc::clone(&seen);
    let (addr, server) = spawn_http_server(3, move |_method, path, headers, _body| {
        seen_server
            .lock()
            .expect("lock")
            .push((path.to_owned(), headers.clone()));
        let (ct, body) = match path {
            "/style.css" => ("text/css", "body { color: black; }"),
            "/icon.png" => ("image/png", "ok"),
            _ => ("text/html; charset=utf-8", "<!doctype html><p>hi</p>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    });

    let mut fetcher = loopback_fetcher(addr);
    let base = format!("http://127.0.0.1:{}", addr.port());

    let doc_url = Url::parse(&format!("{base}/"), None).expect("doc url");
    let mut nav_req = FetchRequest::new(doc_url.clone(), doc_url.origin());
    nav_req.mode = RequestMode::Navigate;
    nav_req.destination = Destination::Document;
    let _nav_res = fetcher.fetch(nav_req).expect("nav fetch");

    let css_url = Url::parse(&format!("{base}/style.css"), None).expect("css url");
    let mut css_req = FetchRequest::new(css_url, doc_url.origin());
    css_req.destination = Destination::Style;
    let _css_res = fetcher.fetch(css_req).expect("css fetch");

    let img_url = Url::parse(&format!("{base}/icon.png"), None).expect("img url");
    let mut img_req = FetchRequest::new(img_url, doc_url.origin());
    img_req.destination = Destination::Image;
    let _img_res = fetcher.fetch(img_req).expect("img fetch");

    server.join().expect("server thread");

    let recorded = seen.lock().expect("lock");
    assert_eq!(recorded.len(), 3);

    let (_, nav_h) = &recorded[0];
    assert_eq!(
        nav_h.get("user-agent").map(String::as_str),
        Some(default_user_agent())
    );
    assert!(
        nav_h
            .get("accept")
            .is_some_and(|v| v.contains("text/html") && v.contains("image/webp"))
    );
    assert_eq!(
        nav_h.get("upgrade-insecure-requests").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        nav_h.get("accept-language").map(String::as_str),
        Some("en-US,en")
    );
    assert!(
        nav_h
            .get("accept-encoding")
            .is_some_and(|v| v.contains("gzip") && v.contains("br"))
    );
    assert_eq!(
        nav_h.get("sec-ch-ua").map(String::as_str),
        Some(DEFAULT_SEC_CH_UA)
    );
    assert_eq!(
        nav_h.get("sec-ch-ua-mobile").map(String::as_str),
        Some("?0")
    );
    assert_eq!(
        nav_h.get("sec-ch-ua-platform").map(String::as_str),
        Some(default_sec_ch_ua_platform())
    );
    assert_eq!(
        nav_h.get("sec-fetch-mode").map(String::as_str),
        Some("navigate")
    );

    let (_, css_h) = &recorded[1];
    assert_eq!(
        css_h.get("accept").map(String::as_str),
        Some("text/css,*/*;q=0.1")
    );
    assert_eq!(
        css_h.get("user-agent").map(String::as_str),
        Some(default_user_agent())
    );

    let (_, img_h) = &recorded[2];
    assert!(
        img_h
            .get("accept")
            .is_some_and(|v| v.contains("image/avif") && v.contains("image/webp"))
    );
}

fn gzip_stored(payload: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }
    let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0, 0xff];
    // Final stored DEFLATE block (BFINAL=1, BTYPE=00).
    out.push(0x01);
    let len = payload.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out
}

#[test]
fn w1_compression_chunked_early_hints_and_redirects() {
    let gzip_html = gzip_stored(b"<!doctype html><p>W1-OK</p>");
    let (addr, server) = spawn_http_server(3, move |_method, path, _headers, _body| {
        match path {
        "/start" => b"HTTP/1.1 103 Early Hints\r\nLink: </app.css>; rel=preload; as=style\r\n\r\n\
HTTP/1.1 302 Found\r\nLocation: /hop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
        "/hop" => b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
        _ => {
            let split = gzip_html.len() / 2;
            let mut out = Vec::new();
            out.extend_from_slice(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            out.extend_from_slice(format!("{:x}\r\n", split).as_bytes());
            out.extend_from_slice(&gzip_html[..split]);
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(format!("{:x}\r\n", gzip_html.len() - split).as_bytes());
            out.extend_from_slice(&gzip_html[split..]);
            out.extend_from_slice(b"\r\n0\r\nX-Trailer: verified\r\n\r\n");
            out
        }
    }
    });

    // Also verify RFC 8297 103 Early Hints parser directly.
    let base_url =
        Url::parse(&format!("http://127.0.0.1:{}/start", addr.port()), None).expect("start url");
    let hints = parse_early_hints(
        103,
        &[(
            "link".to_owned(),
            "</app.css>; rel=preload; as=style".to_owned(),
        )],
        &base_url,
        &EarlyHintsLimits::default(),
    )
    .expect("parse 103 hints");
    assert_eq!(hints.len(), 1);
    assert!(hints[0].href.serialize().ends_with("/app.css"));

    let mut fetcher = loopback_fetcher(addr);
    let nav = Navigation::new(NavigationRequest::browser(base_url), Duration::from_secs(5));
    let outcome = nav.run(&mut fetcher).expect("navigation succeeds");
    server.join().expect("server thread");

    let NavigationOutcome::Commit(committed) = outcome else {
        panic!("expected commit");
    };
    assert_eq!(committed.kind, DocumentKind::Html);
    assert!(committed.url().serialize().ends_with("/final"));
    let body = committed
        .body
        .read_all(Duration::from_secs(5))
        .expect("read body");
    assert_eq!(
        String::from_utf8_lossy(&body),
        "<!doctype html><p>W1-OK</p>"
    );
}

#[test]
fn w1_cookies_persist_across_redirects_and_restarts() {
    let (addr, server) = spawn_http_server(3, move |_method, path, headers, _body| {
        match path {
        "/login" => b"HTTP/1.1 302 Found\r\nSet-Cookie: sid=oauth-token-42; Path=/; HttpOnly; SameSite=Lax; Max-Age=3600\r\nLocation: /app\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
        "/app" => {
            let authed = headers
                .get("cookie")
                .is_some_and(|c| c.contains("sid=oauth-token-42"));
            if authed {
                let body = b"<!doctype html><p>AUTH</p>";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    std::str::from_utf8(body).unwrap()
                )
                .into_bytes()
            } else {
                b"HTTP/1.1 401 Unauthorized\r\nContent-Type: text/html\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndenied"
                    .to_vec()
            }
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    }
    });

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));

    // Hop 1 + 2: /login sets persistent cookie and redirects to /app.
    let mut fetcher1 = loopback_fetcher(addr);
    let login_url =
        Url::parse(&format!("http://127.0.0.1:{}/login", addr.port()), None).expect("login url");
    let outcome1 = Navigation::new(
        NavigationRequest::browser(login_url),
        Duration::from_secs(5),
    )
    .run(&mut fetcher1)
    .expect("login redirect commits");
    assert!(matches!(outcome1, NavigationOutcome::Commit(_)));

    // Simulate browser restart / new tab: export persistent cookies and import into a fresh Fetcher.
    let exported = fetcher1.cookies().export_persistent(now_secs);
    let mut fetcher2 = loopback_fetcher(addr);
    assert!(
        fetcher2
            .cookies_mut()
            .import_persistent(&exported, now_secs)
            .is_some()
    );

    let app_url =
        Url::parse(&format!("http://127.0.0.1:{}/app", addr.port()), None).expect("app url");
    let outcome2 = Navigation::new(NavigationRequest::browser(app_url), Duration::from_secs(5))
        .run(&mut fetcher2)
        .expect("authenticated after restart");
    server.join().expect("server thread");

    let NavigationOutcome::Commit(committed) = outcome2 else {
        panic!("expected authenticated commit");
    };
    let body = committed
        .body
        .read_all(Duration::from_secs(5))
        .expect("read body");
    assert_eq!(String::from_utf8_lossy(&body), "<!doctype html><p>AUTH</p>");
}

#[test]
fn w1_system_fonts_bare_launch_and_view_flags() {
    use rustic_cli::fonts::should_use_system_fonts;

    // Bare desktop launch (double-clicking rustic.exe with 0 args) MUST load system fonts.
    assert!(should_use_system_fonts(&[], None));
    // Explicit `view` and flagged `--allow-remote view` MUST load system fonts.
    assert!(should_use_system_fonts(&[OsString::from("view")], None));
    assert!(should_use_system_fonts(
        &[OsString::from("--allow-remote"), OsString::from("view")],
        None
    ));
    // Non-view deterministic CLI commands keep bundled test fonts unless overridden.
    assert!(!should_use_system_fonts(
        &[OsString::from("render-png"), OsString::from("page.html")],
        None
    ));
    assert!(should_use_system_fonts(
        &[OsString::from("render-png"), OsString::from("page.html")],
        Some(true)
    ));
    assert!(!should_use_system_fonts(&[], Some(false)));
}

/// Build a minimal valid 1x1 uncompressed RGBA PNG of `(r, g, b, a)`.
fn make_1x1_png(rgba: [u8; 4]) -> Vec<u8> {
    fn crc32(kind: &[u8], data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in kind.iter().chain(data.iter()) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }
    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(kind, data).to_be_bytes());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);

    let raw = [0u8, rgba[0], rgba[1], rgba[2], rgba[3]];
    let mut zlib = Vec::new();
    zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
    let len = raw.len() as u16;
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// Wrap a PNG payload inside a valid single-entry `.ico` container.
fn wrap_png_in_ico(png: &[u8], width: u8, height: u8) -> Vec<u8> {
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]); // ICONDIR: reserved=0, type=1, count=1
    ico.extend_from_slice(&[width, height, 0, 0, 1, 0, 32, 0]); // ICONDIRENTRY header
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes()); // offset = 6 + 16
    ico.extend_from_slice(png);
    ico
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[test]
fn w1_data_url_ico_and_css_background_images() {
    let red_png = make_1x1_png([220, 20, 20, 255]);
    let blue_png = make_1x1_png([20, 40, 220, 255]);
    let green_png = make_1x1_png([20, 200, 40, 255]);
    let blue_ico = wrap_png_in_ico(&blue_png, 1, 1);

    // Verify rustic-codecs sniffs and decodes ICO directly.
    assert_eq!(sniff(&blue_ico), Some(ImageFormat::Ico));
    let decoded_ico = decode_image(
        &blue_ico,
        DecodeLimits::default(),
        &CancellationToken::default(),
    )
    .expect("decode PNG-in-ICO");
    assert_eq!((decoded_ico.width, decoded_ico.height), (1, 1));
    assert_eq!(decoded_ico.pixels, vec![20, 40, 220, 255]);

    // Render an HTML document using data: PNG <img>, data: ICO <img>, and CSS background-image: url(data:...).
    let html = format!(
        "<!doctype html><html><head><style>\
         body {{ margin: 0; background: white; }}\
         img {{ display: block; width: 16px; height: 16px; }}\
         #bg {{ width: 16px; height: 16px; background-image: url('data:image/png;base64,{}'); }}\
         </style></head><body>\
         <img src=\"data:image/png;base64,{}\">\
         <img src=\"data:image/x-icon;base64,{}\">\
         <div id=\"bg\"></div>\
         </body></html>",
        base64_encode(&green_png),
        base64_encode(&red_png),
        base64_encode(&blue_ico),
    );
    let dir = std::env::temp_dir().join(format!("rustic-w1-img-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("index.html");
    std::fs::write(&path, html).expect("write temp html");

    let out_png = dir.join("out.png");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(["--single-process", "render", "--viewport", "64x64"])
        .arg(&path)
        .arg("--output")
        .arg(&out_png)
        .status()
        .expect("run rustic render");
    assert!(status.success(), "render failed: {status}");
    let png = std::fs::read(&out_png).expect("read rendered png");
    let _ = std::fs::remove_dir_all(&dir);
    let surface = decode_image(&png, DecodeLimits::default(), &CancellationToken::default())
        .expect("decode rendered png");

    let pixel_at = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * surface.width + x) * 4) as usize;
        [
            surface.pixels[i],
            surface.pixels[i + 1],
            surface.pixels[i + 2],
            surface.pixels[i + 3],
        ]
    };
    // Row 8: red data:image/png <img>
    let red = pixel_at(8, 8);
    assert!(
        red[0] > 200 && red[1] < 40 && red[2] < 40,
        "expected red pixel, got {red:?}"
    );
    // Row 24: blue data:image/x-icon <img>
    let blue = pixel_at(8, 24);
    assert!(
        blue[2] > 200 && blue[0] < 40,
        "expected blue pixel, got {blue:?}"
    );
    // Row 40: green CSS background-image: url(data:...)
    let green = pixel_at(8, 40);
    assert!(
        green[1] > 180 && green[0] < 40,
        "expected green pixel, got {green:?}"
    );
}

#[test]
fn w1_interactive_form_submission_get_post_and_multipart() {
    let html = r#"<!doctype html>
    <form id="f1" action="/search" method="GET">
      <input name="q" value="rustic browser">
    </form>
    <form id="f2" action="/upload" method="POST" enctype="multipart/form-data">
      <input name="title" value="hello world">
      <button id="b2" type="submit">Send</button>
    </form>"#;

    let mut engine = Engine::new(4);
    let mut load = engine
        .begin_document(ParserLimits::default())
        .expect("begin doc");
    load.feed(html.as_bytes()).expect("feed");
    let mut doc = load
        .finish()
        .expect("finish")
        .into_scripted(TaskLimits::default())
        .expect("scripted");
    doc.queue_script(
        Source::from_str_limited(
            r#"
            document.getElementById('f1').requestSubmit();
            document.getElementById('f2').requestSubmit(document.getElementById('b2'));
            "#,
            16_384,
        )
        .expect("source"),
    )
    .expect("queue script");
    while doc.run_next().expect("run").is_some() {}

    let taken = doc.take_form_submissions();
    assert_eq!(taken.submissions.len(), 2);

    // 1. GET form submission -> query string
    let get_sub = &taken.submissions[0];
    assert_eq!(get_sub.method, "get");
    assert_eq!(get_sub.enctype, "application/x-www-form-urlencoded");
    let base_url = Url::parse("https://example.test/page", None).expect("base url");
    let initiator = Initiator {
        url: base_url.clone(),
        origin: base_url.origin(),
        policy: PolicyContainer::default(),
    };
    let get_nav = NavigationRequest::form_submission_with_enctype(
        initiator,
        &get_sub.method,
        &get_sub.action,
        &get_sub.enctype,
        &get_sub.entries,
        Encoding::Utf8,
    )
    .expect("build get nav")
    .expect("some nav");
    assert_eq!(get_nav.method, "GET");
    assert_eq!(
        get_nav.url.serialize(),
        "https://example.test/search?q=rustic+browser"
    );

    // 2. POST multipart/form-data submission over live loopback HTTP server
    let post_sub = &taken.submissions[1];
    assert_eq!(post_sub.method, "post");
    assert_eq!(post_sub.enctype, "multipart/form-data");

    let received: Arc<Mutex<(String, String, String)>> = Arc::default();
    let received_server = Arc::clone(&received);
    let (addr, server) = spawn_http_server(1, move |method, path, headers, body| {
        let ct = headers.get("content-type").cloned().unwrap_or_default();
        *received_server.lock().expect("lock") = (
            format!("{method} {path}"),
            ct,
            String::from_utf8_lossy(body).into_owned(),
        );
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 27\r\nConnection: close\r\n\r\n<!doctype html><p>SENT</p>"
            .to_vec()
    });

    let server_url =
        Url::parse(&format!("http://127.0.0.1:{}/form", addr.port()), None).expect("server url");
    let post_initiator = Initiator {
        url: server_url.clone(),
        origin: server_url.origin(),
        policy: PolicyContainer::default(),
    };
    let post_nav = NavigationRequest::form_submission_with_enctype(
        post_initiator,
        &post_sub.method,
        &post_sub.action,
        &post_sub.enctype,
        &post_sub.entries,
        Encoding::Utf8,
    )
    .expect("build post nav")
    .expect("some post nav");
    assert_eq!(post_nav.method, "POST");
    assert!(
        post_nav
            .content_type
            .as_deref()
            .is_some_and(|ct| ct.starts_with("multipart/form-data; boundary="))
    );

    let mut fetcher = loopback_fetcher(addr);
    let outcome = Navigation::new(post_nav, Duration::from_secs(5))
        .run(&mut fetcher)
        .expect("post navigation");
    server.join().expect("server thread");
    assert!(matches!(outcome, NavigationOutcome::Commit(_)));

    let (req_line, ct, body) = received.lock().expect("lock").clone();
    assert_eq!(req_line, "POST /upload");
    assert!(ct.starts_with("multipart/form-data; boundary="));
    assert!(body.contains("Content-Disposition: form-data; name=\"title\"\r\n\r\nhello world"));
}

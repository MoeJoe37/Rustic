//! `text.color` (M9, TD-213): binary `FontFace`s that script adds to
//! `document.fonts` reach layout and paint, in split and single-process
//! runs alike.

use std::process::{Command, Output};

use rustic_base::CancellationToken;
use rustic_codecs::{PngLimits, decode_png};

const COLOR: &[u8] = include_bytes!("../../rustic-text/tests/fonts/color/RusticColorTest.ttf");

fn rustic(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
    command.args(args);
    if args.contains(&"--single-process") {
        command.env_remove("RUSTIC_SANDBOX");
    }
    command.output().expect("run rustic")
}

fn pixel(path: &std::path::Path, x: usize, y: usize) -> [u8; 3] {
    let bytes = std::fs::read(path).unwrap();
    let image = decode_png(&bytes, PngLimits::default(), &CancellationToken::default()).unwrap();
    let i = (y * image.width as usize + x) * 4;
    [image.pixels[i], image.pixels[i + 1], image.pixels[i + 2]]
}

/// A page whose `p` uses the family `Scripted`, which only a script-made
/// `FontFace` with `descriptors` provides.
fn page(descriptors: &str) -> String {
    let bytes: Vec<String> = COLOR.iter().map(u8::to_string).collect();
    format!(
        "<!doctype html><style>* {{ margin: 0 }} html {{ background: white }} \
         p {{ font: 100px/1 Scripted, monospace }}</style><p>A</p><script>\
         document.fonts.add(new FontFace('Scripted', new Uint8Array([{}]).buffer, {descriptors}));\
         </script>",
        bytes.join(",")
    )
}

fn render(name: &str, html: &str, extra: Option<&str>) -> [u8; 3] {
    let dir = std::env::temp_dir().join(format!("rustic-script-fonts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{name}.html"));
    std::fs::write(&file, html).unwrap();
    let out = dir.join(format!("{name}.png"));
    let (file_arg, out_arg) = (
        file.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    );
    let mut args = vec![
        "render",
        "--run-scripts",
        "--viewport",
        "100x100",
        "--output",
        &out_arg,
    ];
    args.extend(extra);
    args.push(&file_arg);
    let output = rustic(&args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    pixel(&out, 10, 10)
}

#[test]
fn script_font_faces_reach_layout_and_paint() {
    for extra in [None, Some("--single-process")] {
        // The color glyph `A` paints its red layer.
        let html = page("{ weight: '100 900' }");
        assert_eq!(render("added", &html, extra), [255, 0, 0], "{extra:?}");
    }
}

#[test]
fn script_font_faces_with_invalid_descriptors_are_left_out() {
    let html = page("{ weight: 'heavy' }");
    assert_ne!(render("invalid", &html, None), [255, 0, 0]);
}

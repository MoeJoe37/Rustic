//! `rustic print` (layout.fragmentation): print media, page breaks and
//! the PDF, through the sandboxed renderer like every document command.

use std::process::Command;

fn print(name: &str, html: &str, extra: &[&str]) -> String {
    let dir = std::env::temp_dir().join(format!("rustic-print-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let page = dir.join("page.html");
    std::fs::write(&page, html).unwrap();
    let out = dir.join("out.pdf");
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .arg("print")
        .arg("--output")
        .arg(&out)
        .args(["--scale", "1"])
        .args(extra)
        .arg(&page)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pdf = String::from_utf8_lossy(&std::fs::read(&out).unwrap()).into_owned();
    std::fs::remove_dir_all(&dir).unwrap();
    pdf
}

fn pages(pdf: &str) -> usize {
    assert!(pdf.starts_with("%PDF-1.4"));
    pdf.matches("/Type /Page ").count()
}

const BODY: &str = "<!doctype html><style>body{margin:0;font-size:20px;line-height:30px}\
                    p{margin:0}</style>";

#[test]
fn forced_breaks_and_print_media_make_pages() {
    let pdf = print(
        "forced",
        &format!(
            "{BODY}<style>@media print {{ .p {{ break-before: page }} }}</style>\
             <p>a</p><p style=break-before:page>b</p><p style='page-break-after:always'>c</p>\
             <p class=p>d</p><p>e</p>"
        ),
        &[],
    );
    // a | b c | d (print-only break) e... : d's break joins c's.
    assert_eq!(pages(&pdf), 3, "{}", &pdf[..200.min(pdf.len())]);
    assert!(pdf.contains("/MediaBox [0 0 595.50 842.25]"));
}

#[test]
fn long_content_flows_onto_pages_of_the_requested_size() {
    // 100 lines of 30px in a 300px page area: 10 lines a page.
    let lines: String = (0..100).map(|i| format!("<p>{i}</p>")).collect();
    let pdf = print(
        "flow",
        &format!("{BODY}{lines}"),
        &["--page", "400x340", "--margin", "20"],
    );
    assert_eq!(pages(&pdf), 10);
    assert!(pdf.contains("/MediaBox [0 0 300.00 255.00]"));
    // break-inside: avoid moves a block that would straddle a break.
    let pdf = print(
        "avoid",
        &format!(
            "{BODY}<div style=height:240px></div>\
             <div style=break-inside:avoid><p>1</p><p>2</p><p>3</p></div>"
        ),
        &["--page", "400x340", "--margin", "20"],
    );
    assert_eq!(pages(&pdf), 2);
    // The first page's image ends where the box starts.
    assert!(pdf.contains("/Width 360 /Height 240 "), "avoid");
    let pdf = print(
        "plain",
        &format!("{BODY}<div style=height:240px></div><div><p>1</p><p>2</p><p>3</p></div>"),
        &["--page", "400x340", "--margin", "20"],
    );
    assert!(pdf.contains("/Width 360 /Height 300 "), "plain");
    // widows: 3 takes the paragraph's last three lines to the next page
    // (orphans: 1 lets one line stay).
    let pdf = print(
        "widows",
        &format!(
            "{BODY}<div style=height:210px></div>\
             <p style='widows:3;orphans:1;width:20px'>aa bb cc dd</p>"
        ),
        &["--page", "400x340", "--margin", "20"],
    );
    assert!(pdf.contains("/Width 360 /Height 240 "), "widows");
}

#[test]
fn rejects_bad_page_options() {
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args([
            "print", "--output", "x.pdf", "--page", "400x340", "--margin", "200", "x.html",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no page area"));
}

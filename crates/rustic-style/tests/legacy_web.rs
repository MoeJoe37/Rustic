//! Integration tests for P1 capability `render.legacy_web`:
//! - HTML 3.2/4.01 presentational attributes (`bgcolor`, `background`,
//!   `<font>`, `<center>`, `<nobr>`, `<strike>`, `<u>`, `align`, `valign`,
//!   table `cellpadding`/`cellspacing`/`border`/`bordercolor`, body margins,
//!   `<br clear>`, `<marquee>`, `<frameset>`/`<frame>`)
//! - Legacy `-webkit-`/`-moz-`/`-ms-`/`-o-` CSS property aliases, prefixed
//!   display values (`-webkit-flex`, `-webkit-box`, `-ms-flexbox`), and
//!   prefixed gradients (`-webkit-linear-gradient`, `-moz-linear-gradient`,
//!   `-webkit-gradient`)
//! - CSS Quirks Mode §3.1 (hashless hex colors) and §3.2 (unitless pixel
//!   lengths) enabled ONLY in full quirks mode and rejected in standards mode.

use rustic_css::{CssParser, parse_declaration, parse_declaration_quirks};
use rustic_dom::{Document, NodeId, NodeKind};
use rustic_html::{HtmlDocumentParser, ParsedDocument};
use rustic_style::{
    ComputeContext, MatchContext, Origin, StyleSheet, document_cascade, is_quirks_mode, style_tree,
};

fn parse_html(html: &str) -> ParsedDocument {
    let mut parser = HtmlDocumentParser::default();
    parser.feed(html.as_bytes()).expect("feed html");
    parser.finish().expect("finish html")
}

fn id_of(document: &Document, id: NodeId) -> Option<String> {
    match document.node(id).ok()?.kind() {
        NodeKind::Element(element) => element
            .attributes()
            .iter()
            .find(|a| a.name().local() == "id")
            .map(|a| String::from_utf16_lossy(a.value().as_units())),
        _ => None,
    }
}

fn dump_styles(html: &str) -> Vec<(String, String)> {
    let page = parse_html(html);
    let doc = page.document();
    let parser = CssParser::default();
    let (cascade, _) = document_cascade(doc, &parser).expect("document cascade");
    style_tree(
        doc,
        doc.root(),
        &cascade,
        &parser,
        &MatchContext::html(),
        &ComputeContext::default(),
    )
    .expect("style tree")
    .into_iter()
    .filter_map(|s| Some((id_of(doc, s.node)?, s.specified.dump_non_initial())))
    .collect()
}

fn style_of(html: &str, id: &str) -> String {
    dump_styles(html)
        .into_iter()
        .find(|(i, _)| i == id)
        .map(|(_, s)| s)
        .unwrap_or_else(|| panic!("no element #{id}"))
}

#[test]
fn html4_presentational_attributes_and_legacy_elements_map_to_css() {
    let html = r##"<!DOCTYPE html>
    <body id="b" bgcolor="navy" text="#ffffff" topmargin="12" leftmargin="8">
      <center id="c"><font id="f" color="ff6600" size="5" face="Georgia, serif">Hello</font></center>
      <nobr id="n">keep together</nobr>
      <strike id="s">old price</strike>
      <u id="u">underlined</u>
      <table id="t" bgcolor="#eeeeee" border="2" cellpadding="6" cellspacing="4" align="center" bordercolor="#336699">
        <tr id="tr" valign="top" bgcolor="cccccc">
          <td id="td" align="right" width="120" height="40" nowrap>Cell</td>
        </tr>
      </table>
      <br id="br" clear="all">
      <marquee id="mq" width="200" bgcolor="#ffffcc">News</marquee>
    </body>"##;

    let all = dump_styles(html);
    let get = |id: &str| {
        all.iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s.as_str())
            .unwrap_or_else(|| panic!("missing #{id}"))
    };

    // Body bgcolor, text, margins
    let body = get("b");
    assert!(body.contains("background-color:"), "body={body}");
    assert!(body.contains("color:"), "body={body}");
    assert!(body.contains("margin-top: 12px"), "body={body}");
    assert!(body.contains("margin-left: 8px"), "body={body}");

    // <center>, <font>, <nobr>, <strike>, <u>
    assert!(
        get("c").contains("text-align: center"),
        "center={}",
        get("c")
    );
    let font = get("f");
    assert!(font.contains("color:"), "font={font}");
    assert!(font.contains("font-size:"), "font={font}");
    assert!(font.contains("font-family:"), "font={font}");
    assert!(
        get("n").contains("white-space: nowrap"),
        "nobr={}",
        get("n")
    );
    assert!(
        get("s").contains("text-decoration-line: line-through"),
        "strike={}",
        get("s")
    );
    assert!(
        get("u").contains("text-decoration-line: underline"),
        "u={}",
        get("u")
    );

    // Table cellpadding, cellspacing, border, align, cell valign/align/nowrap
    let table = get("t");
    assert!(table.contains("background-color:"), "table={table}");
    assert!(table.contains("border-top-width: 2px"), "table={table}");
    let td = get("td");
    assert!(td.contains("padding-top: 6px"), "td={td}");
    assert!(td.contains("padding-left: 6px"), "td={td}");
    assert!(td.contains("width: 120px"), "td={td}");
    assert!(td.contains("height: 40px"), "td={td}");
    assert!(td.contains("text-align: right"), "td={td}");
    assert!(td.contains("white-space: nowrap"), "td={td}");

    // <br clear="all"> and <marquee>
    assert!(get("br").contains("clear: both"), "br={}", get("br"));
    let mq = get("mq");
    assert!(mq.contains("width: 200px"), "marquee={mq}");
    assert!(mq.contains("background-color:"), "marquee={mq}");
}

#[test]
fn vendor_prefixed_properties_display_and_gradients_parse_and_cascade() {
    let html = r#"<!DOCTYPE html>
    <style>
      #box {
        display: -webkit-flex;
        -webkit-box-sizing: border-box;
        -moz-border-radius: 8px;
        -webkit-transform: translateX(10px);
        -webkit-box-shadow: 0 2px 4px rgba(0, 0, 0, 0.25);
        -webkit-justify-content: space-between;
        -webkit-align-items: center;
        background-image: -webkit-linear-gradient(top, #112233, #445566);
      }
      #legacy-grad {
        display: -ms-flexbox;
        background-image: -webkit-radial-gradient(center, ellipse cover, #ff0000, #0000ff);
      }
      #moz-grad {
        display: -webkit-inline-flex;
        background-image: -moz-linear-gradient(left, #00ff00, #000000);
      }
    </style>
    <div id="box"></div>
    <div id="legacy-grad"></div>
    <div id="moz-grad"></div>"#;

    let box_style = style_of(html, "box");
    assert!(box_style.contains("display: flex"), "box={box_style}");
    assert!(
        box_style.contains("box-sizing: border-box"),
        "box={box_style}"
    );
    assert!(
        box_style.contains("border-top-left-radius: 8px"),
        "box={box_style}"
    );
    assert!(box_style.contains("transform:"), "box={box_style}");
    assert!(box_style.contains("box-shadow:"), "box={box_style}");
    assert!(
        box_style.contains("justify-content: space-between"),
        "box={box_style}"
    );
    assert!(box_style.contains("align-items: center"), "box={box_style}");
    assert!(
        box_style.contains("background-image: linear-gradient"),
        "box={box_style}"
    );

    let legacy_grad = style_of(html, "legacy-grad");
    assert!(
        legacy_grad.contains("display: flex"),
        "legacy_grad={legacy_grad}"
    );
    assert!(
        legacy_grad.contains("background-image: radial-gradient"),
        "legacy_grad={legacy_grad}"
    );

    let moz_grad = style_of(html, "moz-grad");
    assert!(
        moz_grad.contains("display: inline-flex"),
        "moz_grad={moz_grad}"
    );
    assert!(
        moz_grad.contains("background-image: linear-gradient"),
        "moz_grad={moz_grad}"
    );
}

#[test]
fn quirks_mode_detection_and_css_quirks_apply_only_in_quirks_mode() {
    // Missing DOCTYPE -> full quirks mode
    let quirks_doc = parse_html(
        r#"<html><head><style>
            #q { color: ff0000; background-color: 00ff00; width: 250; padding-top: 12; }
        </style></head><body><div id="q" style="margin-left: 16; border-top-color: 0000ff"></div></body></html>"#,
    );
    assert!(is_quirks_mode(quirks_doc.document()));

    // HTML5 DOCTYPE -> standards mode
    let standards_doc = parse_html(
        r#"<!DOCTYPE html><html><head><style>
            #s { color: ff0000; background-color: 00ff00; width: 250; padding-top: 12; }
        </style></head><body><div id="s" style="margin-left: 16; border-top-color: 0000ff"></div></body></html>"#,
    );
    assert!(!is_quirks_mode(standards_doc.document()));

    // HTML 4.01 Transitional without system ID -> quirks mode
    let html4_quirks = parse_html(
        r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN"><html><body></body></html>"#,
    );
    assert!(is_quirks_mode(html4_quirks.document()));

    // Verify quirks stylesheet + style attribute declarations take effect in quirks mode
    let quirks_style = style_of(
        r#"<html><head><style>
            #q { color: ff0000; width: 250; padding-top: 12; }
        </style></head><body><div id="q" style="margin-left: 16"></div></body></html>"#,
        "q",
    );
    assert!(quirks_style.contains("color:"), "quirks={quirks_style}");
    assert!(
        quirks_style.contains("width: 250px"),
        "quirks={quirks_style}"
    );
    assert!(
        quirks_style.contains("padding-top: 12px"),
        "quirks={quirks_style}"
    );
    assert!(
        quirks_style.contains("margin-left: 16px"),
        "quirks={quirks_style}"
    );

    // And are strictly rejected in standards mode!
    let std_style = style_of(
        r#"<!DOCTYPE html><html><head><style>
            #s { color: ff0000; width: 250; padding-top: 12; }
        </style></head><body><div id="s" style="margin-left: 16"></div></body></html>"#,
        "s",
    );
    assert!(!std_style.contains("color:"), "standards={std_style}");
    assert!(!std_style.contains("width:"), "standards={std_style}");
    assert!(!std_style.contains("padding-top:"), "standards={std_style}");
    assert!(!std_style.contains("margin-left:"), "standards={std_style}");

    // Direct declaration parser verification: quirks=true vs quirks=false
    let parser = CssParser::default();
    let d_color = parser
        .declaration("color: 123456")
        .expect("parse color decl")
        .value
        .expect("color decl");
    let d_width = parser
        .declaration("width: 42")
        .expect("parse width decl")
        .value
        .expect("width decl");
    assert!(parse_declaration(&d_color).is_err());
    assert!(parse_declaration(&d_width).is_err());
    assert!(parse_declaration_quirks(&d_color, true).is_ok());
    assert!(parse_declaration_quirks(&d_width, true).is_ok());

    // StyleSheet::parse defaults to standards mode and rejects hashless hex
    let (sheet, _) =
        StyleSheet::parse(&parser, "div { color: ff00aa; width: 100 }", Origin::Author)
            .expect("parse sheet");
    assert_eq!(sheet.rules.len(), 1);
    assert!(sheet.rules[0].declarations.is_empty());
}

#[test]
fn frameset_elements_parse_and_style_without_error() {
    let html = r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Frameset//EN">
    <html>
      <frameset id="fs" cols="200,*">
        <frame id="nav" src="nav.html">
        <frame id="main" src="main.html">
      </frameset>
    </html>"#;
    let page = parse_html(html);
    assert!(is_quirks_mode(page.document()));
    let parser = CssParser::default();
    let (cascade, _) = document_cascade(page.document(), &parser).expect("frameset cascade");
    let styled = style_tree(
        page.document(),
        page.document().root(),
        &cascade,
        &parser,
        &MatchContext::html(),
        &ComputeContext::default(),
    )
    .expect("frameset style_tree");
    assert!(
        styled
            .iter()
            .any(|s| id_of(page.document(), s.node).as_deref() == Some("fs")),
        "frameset element must be styled cleanly"
    );
}

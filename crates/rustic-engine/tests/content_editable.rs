//! M9 usability: the Selection API, contenteditable editing hosts, user
//! editing keys and input methods in editable content, execCommand, undo,
//! and DOM parsing/serialization (innerHTML and friends).

use rustic_dom::{NodeId, NodeKind};
use rustic_engine::{
    Composition, Engine, InputEvent, KeyInput, Modifiers, ScriptTurn, ScriptedDocument, TaskLimits,
};
use rustic_html::ParserLimits;
use rustic_js::Source;

fn page(engine: &mut Engine, markup: &str) -> ScriptedDocument {
    let mut load = engine.begin_document(ParserLimits::default()).unwrap();
    load.feed(markup.as_bytes()).unwrap();
    load.finish()
        .unwrap()
        .into_scripted(TaskLimits::default())
        .unwrap()
}

fn id(page: &ScriptedDocument, id: &str) -> NodeId {
    let owner = page.document();
    let tree = owner.parsed().document();
    tree.walk(tree.root())
        .unwrap()
        .map(|(node, _)| node)
        .find(|&node| {
            let NodeKind::Element(element) = tree.node(node).unwrap().kind() else {
                return false;
            };
            element.attributes().iter().any(|a| {
                a.name().local() == "id" && String::from_utf16_lossy(a.value().as_units()) == id
            })
        })
        .unwrap()
}

fn run(page: &mut ScriptedDocument, text: &str) {
    drain(page);
    page.queue_script(Source::from_str_limited(text, 65536).unwrap())
        .unwrap();
    let turn = page.run_next();
    let console = page.take_console_messages();
    assert_eq!(turn, Ok(Some(ScriptTurn::Completed)), "{text}\n{console:?}");
}

/// Run queued tasks (timers such as `selectionchange`) until none is due.
fn drain(page: &mut ScriptedDocument) {
    for _ in 0..64 {
        match page.run_next() {
            Ok(Some(_)) => {}
            _ => break,
        }
    }
}

fn deliver(page: &mut ScriptedDocument, target: NodeId, input: InputEvent) {
    drain(page);
    page.queue_input(target, input.clone()).unwrap();
    let turn = page.run_next();
    let console = page.take_console_messages();
    assert_eq!(
        turn,
        Ok(Some(ScriptTurn::Completed)),
        "{input:?}\n{console:?}"
    );
    assert_eq!(page.take_listener_error_count(), 0);
}

fn key(name: &str, shift: bool, control: bool) -> KeyInput {
    KeyInput {
        key: name.into(),
        code: name.into(),
        repeat: false,
        location: 0,
        modifiers: Modifiers {
            shift,
            control,
            ..Modifiers::default()
        },
    }
}

fn press_with(page: &mut ScriptedDocument, target: NodeId, name: &str, shift: bool, control: bool) {
    deliver(page, target, InputEvent::KeyDown(key(name, shift, control)));
    deliver(page, target, InputEvent::KeyUp(key(name, shift, control)));
}

fn press(page: &mut ScriptedDocument, target: NodeId, name: &str) {
    press_with(page, target, name, false, false);
}

fn typing(page: &mut ScriptedDocument, target: NodeId, text: &str) {
    for c in text.chars() {
        press(page, target, &c.to_string());
    }
}

#[test]
fn selection_api_follows_the_specification() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><p id=p>hello <b id=b>bold</b> world</p><p id=q>two</p>",
    );
    run(
        &mut page,
        "const s = getSelection();
         if (s !== document.getSelection() || !(s instanceof Selection)) throw 'identity';
         if (s.rangeCount !== 0 || s.type !== 'None' || s.anchorNode !== null || !s.isCollapsed) throw 'empty';
         const p = document.getElementById('p'), t = p.firstChild;
         s.collapse(t, 2);
         if (s.type !== 'Caret' || s.anchorNode !== t || s.focusOffset !== 2 || s.rangeCount !== 1) throw 'caret';
         const r = s.getRangeAt(0);
         if (r !== s.getRangeAt(0) || !r.collapsed) throw 'same range';
         s.extend(t, 0);
         if (s.direction !== 'backward' || s.anchorOffset !== 2 || s.focusOffset !== 0 || s.toString() !== 'he') throw 'extend ' + s.direction;
         s.setBaseAndExtent(t, 1, document.getElementById('q').firstChild, 1);
         if (s.toString() !== 'ello boldworldt' && s.toString() !== 'ello bold worldt') throw 'text ' + s.toString();
         if (!s.containsNode(document.getElementById('b')) || s.containsNode(p) || !s.containsNode(p, true)) throw 'contains';
         s.selectAllChildren(p);
         if (s.anchorNode !== p || s.focusOffset !== 3 || s.direction !== 'forward') throw 'all children';
         s.collapseToEnd();
         if (!s.isCollapsed || s.anchorOffset !== 3) throw 'collapse to end';
         try { s.getRangeAt(1); throw 'no'; } catch (e) { if (e.name !== 'IndexSizeError') throw e; }
         try { s.collapse(t, 99); throw 'no'; } catch (e) { if (e.name !== 'IndexSizeError') throw e; }
         try { s.collapse(document.doctype, 0); throw 'no'; } catch (e) { if (e.name !== 'InvalidNodeTypeError') throw e; }
         s.removeAllRanges();
         try { s.collapseToStart(); throw 'no'; } catch (e) { if (e.name !== 'InvalidStateError') throw e; }
         const range = document.createRange(); range.selectNodeContents(t);
         s.addRange(range);
         if (s.getRangeAt(0) !== range || s.direction !== 'none') throw 'addRange';
         s.addRange(document.createRange());
         if (s.getRangeAt(0) !== range) throw 'second addRange is ignored';
         range.setEnd(t, 2);
         if (s.toString() !== 'he') throw 'live range';
         try { s.removeRange(document.createRange()); throw 'no'; } catch (e) { if (e.name !== 'NotFoundError') throw e; }
         s.deleteFromDocument();
         if (t.data !== 'llo ') throw 'deleteFromDocument ' + t.data;
         s.removeRange(range);
         if (s.rangeCount !== 0) throw 'removeRange';
         // Detached nodes and other documents cannot hold the selection.
         s.collapse(document.createElement('div'), 0);
         if (s.rangeCount !== 0) throw 'detached';
         if (document.implementation.createHTMLDocument('').getSelection() !== null) throw 'no browsing context';",
    );
}

#[test]
fn selectionchange_is_one_queued_task() {
    let mut engine = Engine::new(1);
    let mut page = page(&mut engine, "<!doctype html><p id=p>abc</p>");
    run(
        &mut page,
        "var count = 0; document.onselectionchange = () => count++;
         const t = document.getElementById('p').firstChild;
         getSelection().collapse(t, 1); getSelection().extend(t, 3);
         getSelection().getRangeAt(0).setStart(t, 0);
         if (count !== 0) throw 'synchronous';",
    );
    drain(&mut page);
    run(&mut page, "if (count !== 1) throw 'fired ' + count;");
}

#[test]
fn content_editable_reflection_and_focus() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><div id=e contenteditable><p id=p>x<span id=s contenteditable=false>no</span></p></div><div id=n>plain</div>",
    );
    run(
        &mut page,
        "const e = document.getElementById('e'), n = document.getElementById('n');
         if (e.contentEditable !== 'true' || n.contentEditable !== 'inherit') throw 'reflect';
         if (!e.isContentEditable || !document.getElementById('p').isContentEditable) throw 'editable';
         if (document.getElementById('s').isContentEditable || n.isContentEditable) throw 'not editable';
         n.contentEditable = 'PLAINTEXT-ONLY';
         if (n.getAttribute('contenteditable') !== 'plaintext-only' || !n.isContentEditable) throw 'set';
         n.contentEditable = 'inherit';
         if (n.hasAttribute('contenteditable')) throw 'inherit removes';
         try { n.contentEditable = 'maybe'; throw 'no'; } catch (x) { if (x.name !== 'SyntaxError') throw x; }
         e.focus();
         if (document.activeElement !== e) throw 'hosts are focusable';
         const s = getSelection();
         if (s.anchorNode !== document.getElementById('p').firstChild || s.anchorOffset !== 0) throw 'caret at the start';
         if (document.designMode !== 'off') throw 'designMode';
         document.designMode = 'ON';
         if (document.designMode !== 'on' || !n.isContentEditable) throw 'design mode makes everything editable';
         document.designMode = 'off';",
    );
}

#[test]
fn typing_deleting_and_paragraphs_in_an_editing_host() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><div id=e contenteditable>ab</div>",
    );
    let e = id(&page, "e");
    run(
        &mut page,
        "var e = document.getElementById('e'); var log = [];
         e.addEventListener('beforeinput', x => log.push('b:' + x.inputType + ':' + x.data + ':' + x.cancelable));
         e.addEventListener('input', x => log.push('i:' + x.inputType));
         e.focus(); getSelection().collapse(e.firstChild, 2);",
    );
    typing(&mut page, e, "c\u{1F600}");
    run(
        &mut page,
        "if (e.innerHTML !== 'abc\u{1F600}') throw e.innerHTML;
         if (JSON.stringify(log.slice(0, 2)) !== '[\"b:insertText:c:true\",\"i:insertText\"]') throw JSON.stringify(log);",
    );
    // Backspace removes the whole emoji, then 'c'.
    press(&mut page, e, "Backspace");
    press(&mut page, e, "Backspace");
    run(&mut page, "if (e.innerHTML !== 'ab') throw e.innerHTML;");
    press(&mut page, e, "ArrowLeft");
    press(&mut page, e, "Enter");
    run(
        &mut page,
        "if (e.innerHTML !== '<div>a</div><div>b</div>') throw e.innerHTML;
         const s = getSelection();
         if (s.anchorNode !== e.lastChild.firstChild || s.anchorOffset !== 0) throw 'caret in the new paragraph';",
    );
    // Backspace at a paragraph start joins it with the previous one.
    press(&mut page, e, "Backspace");
    run(
        &mut page,
        "if (e.innerHTML !== '<div>ab</div>') throw e.innerHTML;",
    );
    // Shift+Enter inserts a line break; at the end it needs a placeholder.
    press(&mut page, e, "End");
    press_with(&mut page, e, "Enter", true, false);
    run(
        &mut page,
        "if (e.innerHTML !== '<div>ab<br><br></div>') throw e.innerHTML;",
    );
    typing(&mut page, e, "z");
    run(
        &mut page,
        "if (e.innerHTML !== '<div>ab<br>z</div>') throw e.innerHTML;",
    );
    // Delete at the end of a line joins the next line.
    press_with(&mut page, e, "Home", false, true);
    press(&mut page, e, "Delete");
    run(
        &mut page,
        "if (e.innerHTML !== '<div>b<br>z</div>') throw e.innerHTML;",
    );
    // A canceled beforeinput leaves the content alone.
    run(
        &mut page,
        "e.addEventListener('beforeinput', x => x.preventDefault(), {once: true});",
    );
    typing(&mut page, e, "q");
    run(
        &mut page,
        "if (e.innerHTML !== '<div>b<br>z</div>') throw 'canceled ' + e.innerHTML;",
    );
    // Select all and type replaces everything.
    press_with(&mut page, e, "a", false, true);
    run(
        &mut page,
        "if (getSelection().toString() !== 'bz' && getSelection().toString() !== 'b\\nz') throw 'select all [' + getSelection().toString() + '] ' + e.innerHTML;",
    );
    typing(&mut page, e, "n");
    run(
        &mut page,
        "if (e.textContent !== 'n') throw 'n: ' + e.innerHTML;",
    );
    typing(&mut page, e, "ew");
    run(&mut page, "if (e.textContent !== 'new') throw e.innerHTML;");
}

#[test]
fn shortcuts_format_and_undo() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><p id=e contenteditable>one two</p>",
    );
    let e = id(&page, "e");
    run(
        &mut page,
        "var e = document.getElementById('e'); e.focus();
         getSelection().setBaseAndExtent(e.firstChild, 0, e.firstChild, 3);",
    );
    press_with(&mut page, e, "b", false, true);
    run(
        &mut page,
        "if (e.innerHTML !== '<b>one</b> two') throw e.innerHTML;
                    if (!document.queryCommandState('bold')) throw 'state';",
    );
    press_with(&mut page, e, "b", false, true);
    run(
        &mut page,
        "if (e.innerHTML !== 'one two') throw 'toggle off ' + e.innerHTML;",
    );
    press_with(&mut page, e, "z", false, true);
    run(
        &mut page,
        "if (e.innerHTML !== '<b>one</b> two') throw 'undo ' + e.innerHTML;",
    );
    press_with(&mut page, e, "z", true, true);
    run(
        &mut page,
        "if (e.innerHTML !== 'one two') throw 'redo ' + e.innerHTML;",
    );
    // Arrow keys with Control move by word.
    run(&mut page, "getSelection().collapse(e.firstChild, 0);");
    press_with(&mut page, e, "ArrowRight", false, true);
    run(
        &mut page,
        "if (getSelection().focusOffset !== 3) throw 'word ' + getSelection().focusOffset;",
    );
    press_with(&mut page, e, "ArrowRight", true, false);
    run(
        &mut page,
        "if (getSelection().toString() !== ' ') throw 'shift extends';",
    );
}

#[test]
fn input_methods_compose_into_editing_hosts() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><div id=e contenteditable>ab</div>",
    );
    let e = id(&page, "e");
    run(
        &mut page,
        "var e = document.getElementById('e'); var log = []; e.focus();
         getSelection().collapse(e.firstChild, 1);
         for (const type of ['compositionstart', 'compositionupdate', 'compositionend'])
             e.addEventListener(type, x => log.push(type + ':' + x.data));
         e.addEventListener('beforeinput', x => log.push('b:' + x.inputType + ':' + x.isComposing));
         e.addEventListener('input', x => log.push('i:' + e.textContent));",
    );
    for step in [
        Composition::Start,
        Composition::Update("k".into()),
        Composition::Update("か".into()),
        Composition::End("漢".into()),
    ] {
        deliver(&mut page, e, InputEvent::Composition(step));
    }
    run(
        &mut page,
        "const want = ['compositionstart:', 'compositionupdate:k', 'b:insertCompositionText:true', 'i:akb',
            'compositionupdate:か', 'b:insertCompositionText:true', 'i:aかb',
            'compositionupdate:漢', 'b:insertCompositionText:true', 'i:a漢b', 'compositionend:漢'];
         if (JSON.stringify(log) !== JSON.stringify(want)) throw JSON.stringify(log);
         if (getSelection().anchorOffset !== 2) throw 'caret after the commit';",
    );
}

#[test]
fn exec_command_formats_lists_links_and_history() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><div id=e contenteditable><p>alpha beta</p></div><p id=out>x</p>",
    );
    run(
        &mut page,
        "const e = document.getElementById('e'), p = e.firstChild, t = p.firstChild;
         let inputs = []; e.addEventListener('input', x => inputs.push(x.inputType));
         if (!document.queryCommandSupported('bold') || document.queryCommandSupported('nonsense')) throw 'supported';
         getSelection().collapse(document.getElementById('out').firstChild, 0);
         if (document.queryCommandEnabled('bold') || document.execCommand('bold')) throw 'outside a host';
         getSelection().setBaseAndExtent(t, 0, t, 5);
         if (!document.execCommand('italic')) throw 'italic';
         if (p.innerHTML !== '<i>alpha</i> beta') throw p.innerHTML;
         if (!document.queryCommandState('italic') || document.queryCommandIndeterm('italic')) throw 'state';
         const b = p.lastChild;
         getSelection().setBaseAndExtent(p.firstChild.firstChild, 2, b, 3);
         if (!document.queryCommandIndeterm('italic')) throw 'indeterminate';
         document.execCommand('createLink', false, 'https://example.test/');
         if (p.innerHTML !== '<i>al<a href=\"https://example.test/\">pha</a></i><a href=\"https://example.test/\"> be</a>ta') throw 'link ' + p.innerHTML;
         document.execCommand('unlink');
         if (p.innerHTML !== '<i>alpha</i> beta') throw 'unlink ' + p.innerHTML;
         document.execCommand('selectAll');
         document.execCommand('removeFormat');
         if (p.innerHTML !== 'alpha beta') throw 'removeFormat ' + p.innerHTML;
         p.normalize(); getSelection().collapse(p.firstChild, 5);
         document.execCommand('insertText', false, '!');
         document.execCommand('insertUnorderedList');
         if (e.innerHTML !== '<ul><li>alpha! beta</li></ul>') throw 'list ' + e.innerHTML;
         if (!document.queryCommandState('insertUnorderedList')) throw 'list state';
         document.execCommand('insertUnorderedList');
         if (e.innerHTML !== '<div>alpha! beta</div>') throw 'unlist ' + e.innerHTML;
         document.execCommand('formatBlock', false, '<h2>');
         if (e.innerHTML !== '<h2>alpha! beta</h2>' || document.queryCommandValue('formatBlock') !== 'h2') throw 'formatBlock ' + e.innerHTML;
         document.execCommand('justifyCenter');
         if (!document.queryCommandState('justifyCenter')) throw 'justify';
         document.execCommand('insertHTML', false, '<em>x</em>y');
         if (!e.innerHTML.includes('<em>x</em>y')) throw 'insertHTML ' + e.innerHTML;
         document.execCommand('undo');
         if (e.innerHTML.includes('<em>')) throw 'undo ' + e.innerHTML;
         document.execCommand('redo');
         if (!e.innerHTML.includes('<em>x</em>y')) throw 'redo ' + e.innerHTML;
         if (document.execCommand('paste') || document.execCommand('copy')) throw 'no clipboard';
         if (document.queryCommandValue('defaultParagraphSeparator') !== 'div') throw 'separator';
         if (!inputs.includes('formatItalic') || !inputs.includes('historyUndo') || !inputs.includes('insertText')) throw JSON.stringify(inputs);",
    );
}

#[test]
fn inner_and_outer_html_parse_and_serialize() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><div id=d></div><table id=t></table><template id=tpl></template>",
    );
    run(
        &mut page,
        "const d = document.getElementById('d');
         globalThis.records = 0; new MutationObserver(r => records += r.length).observe(d, {childList: true});
         d.innerHTML = '<p class=\"a&quot;\">x &amp; y<br>\u{a0}</p><!--c--><img src=a.png>';
         if (d.children.length !== 2 || d.firstChild.className !== 'a\"') throw 'parse';
         if (d.innerHTML !== '<p class=\"a&quot;\">x &amp; y<br>&nbsp;</p><!--c--><img src=\"a.png\">') throw 'serialize ' + d.innerHTML;
         if (d.outerHTML !== '<div id=\"d\">' + d.innerHTML + '</div>') throw 'outer';
         d.innerHTML = '<script>throw 1</script><style>a>b{}</style>';
         if (d.innerHTML !== '<script>throw 1</script><style>a>b{}</style>') throw 'raw text';
         d.innerHTML = '<p>a</p><p>b</p>';
         d.firstChild.outerHTML = '<span>s</span>t';
         if (d.innerHTML !== '<span>s</span>t<p>b</p>') throw 'outerHTML set ' + d.innerHTML;
         d.insertAdjacentHTML('afterbegin', '<i>1</i>');
         d.insertAdjacentHTML('beforeend', '<i>2</i>');
         d.insertAdjacentHTML('beforebegin', '<hr id=before>');
         d.insertAdjacentHTML('afterend', '<hr id=after>');
         if (d.previousSibling.id !== 'before' || d.nextSibling.id !== 'after') throw 'adjacent outside';
         if (d.firstChild.textContent !== '1' || d.lastChild.textContent !== '2') throw 'adjacent inside';
         try { d.insertAdjacentHTML('middle', 'x'); throw 'no'; } catch (e) { if (e.name !== 'SyntaxError') throw e; }
         // Table context parses rows; templates get their contents.
         const t = document.getElementById('t');
         t.innerHTML = '<tr><td>c</td></tr>';
         if (t.firstChild.localName !== 'tbody' || t.querySelectorAll('tr').length !== 1) throw 'table context';
         const tpl = document.getElementById('tpl');
         tpl.innerHTML = '<b>in</b>';
         if (tpl.childNodes.length !== 0 || tpl.content.firstChild.localName !== 'b' || tpl.innerHTML !== '<b>in</b>') throw 'template';
         // SVG keeps its namespace and case.
         d.innerHTML = '<svg viewBox=\"0 0 1 1\"><foreignObject></foreignObject></svg>';
         if (d.firstChild.namespaceURI !== 'http://www.w3.org/2000/svg' || d.innerHTML !== '<svg viewBox=\"0 0 1 1\"><foreignObject></foreignObject></svg>') throw 'svg ' + d.innerHTML;
         d.innerHTML = null;
         if (d.childNodes.length !== 0) throw 'null clears';
         const range = document.createRange(); range.selectNodeContents(d);
         const frag = range.createContextualFragment('<li>a</li>');
         if (!(frag instanceof DocumentFragment) || frag.firstChild.localName !== 'li') throw 'contextual';
         const parsed = new DOMParser().parseFromString('<title>T</title><p>q', 'text/html');
         if (parsed.querySelector('title').textContent !== 'T' || parsed.body.innerHTML !== '<p>q</p>' || parsed === document) throw 'DOMParser ' + parsed.title + '|' + (parsed.body && parsed.body.innerHTML);
         if (Document.parseHTMLUnsafe('<b>u</b>').body.firstChild.localName !== 'b') throw 'parseHTMLUnsafe';
         const xml = new DOMParser().parseFromString('<a/>', 'text/xml');
         if (!xml.firstChild || xml.firstChild.localName !== 'parsererror') throw 'xml';
         try { new DOMParser().parseFromString('', 'text/plain'); throw 'no'; } catch (e) { if (!(e instanceof TypeError)) throw e; }
         d.setHTMLUnsafe('<u>v</u>');
         if (d.getHTML() !== '<u>v</u>') throw 'getHTML';
         const host = document.createElement('div');
         host.attachShadow({mode: 'open', serializable: true}).innerHTML = '<slot></slot>';
         host.innerHTML = 'light';
         if (host.getHTML({serializableShadowRoots: true}) !== '<template shadowrootmode=\"open\" shadowrootserializable=\"\"><slot></slot></template>light') throw 'shadow ' + host.getHTML({serializableShadowRoots: true});
         if (host.shadowRoot.innerHTML !== '<slot></slot>') throw 'shadow innerHTML';
         try { document.documentElement.outerHTML = 'x'; throw 'no'; } catch (e) { if (e.name !== 'NoModificationAllowedError') throw e; }",
    );
    run(&mut page, "if (records === 0) throw 'mutation records';");
}

#[test]
fn print_fires_beforeprint_then_afterprint() {
    let mut engine = Engine::new(1);
    let mut page = page(&mut engine, "<!doctype html><p>x</p>");
    run(
        &mut page,
        "const seen = [];
         addEventListener('beforeprint', e => seen.push(e.type + e.isTrusted + e.cancelable));
         addEventListener('afterprint', e => seen.push(e.type));
         if (window.print() !== undefined) throw 'result';
         if (seen.join() !== 'beforeprinttruefalse,afterprint') throw 'order ' + seen.join();",
    );
}

#[test]
fn accessibility_state_reports_the_editing_host_selection() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><div id=h contenteditable><b>ab</b>cd</div><p id=o>x</p>",
    );
    let host = id(&page, "h");
    run(
        &mut page,
        "const h = document.getElementById('h');
         getSelection().setBaseAndExtent(h.lastChild, 1, h.firstChild.firstChild, 1);",
    );
    let live = page.accessibility_state();
    let state = live.controls.get(&host).expect("host state");
    assert_eq!(state.value.as_deref(), Some("abcd"));
    // Anchor after "abc", focus after "a" (a backward selection).
    assert_eq!(state.selection, Some((3, 1)));
    // An element boundary counts the text before it.
    run(
        &mut page,
        "getSelection().collapse(document.getElementById('h'), 1);",
    );
    let live = page.accessibility_state();
    assert_eq!(live.controls.get(&host).unwrap().selection, Some((2, 2)));
    // A selection outside any host reports no host.
    run(
        &mut page,
        "getSelection().collapse(document.getElementById('o'), 0);",
    );
    assert!(!page.accessibility_state().controls.contains_key(&host));
}

#[test]
fn assistive_actions_edit_and_select_in_editing_hosts() {
    use rustic_bindings::page::AssistiveAction;
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><div id=h contenteditable><b>ab</b>cd</div>",
    );
    let host = id(&page, "h");
    run(
        &mut page,
        "globalThis.seen = [];
         const h = document.getElementById('h');
         h.addEventListener('beforeinput', e => seen.push(e.inputType));
         h.addEventListener('input', e => seen.push('input'));",
    );
    deliver(
        &mut page,
        host,
        InputEvent::Assistive(AssistiveAction::SetSelection {
            anchor: 1,
            focus: 3,
        }),
    );
    run(
        &mut page,
        "const s = getSelection();
         if (s.toString() !== 'bc' || s.anchorNode.data !== 'ab' || s.anchorOffset !== 1
             || s.focusNode.data !== 'cd' || s.focusOffset !== 1) throw 'select ' + s.toString();",
    );
    deliver(
        &mut page,
        host,
        InputEvent::Assistive(AssistiveAction::SetValue("new".into())),
    );
    run(
        &mut page,
        "if (document.getElementById('h').textContent !== 'new') throw 'value';
         if (seen.join() !== 'insertReplacementText,input') throw 'events ' + seen.join();",
    );
}

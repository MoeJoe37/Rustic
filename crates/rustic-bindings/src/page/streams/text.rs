//! Encoding Standard §7.4–7.5: `TextDecoderStream` and `TextEncoderStream`,
//! transform streams whose steps run natively.

use rustic_encoding::DecoderErrorMode;
use rustic_js::runtime::{Agent, JsResult, Value};

use super::super::encoding::{DecoderState, new_decoder_state};
use super::{Trace, arg, find, install_plain, new_object, this, transform};

const DECODER_STREAM: &str = "TextDecoderStream";
const ENCODER_STREAM: &str = "TextEncoderStream";

struct DecoderStream {
    state: DecoderState,
    transform: Value,
}

impl Trace for DecoderStream {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.transform);
    }
}

struct EncoderStream {
    /// A high surrogate at the end of the previous chunk.
    pending_high_surrogate: Option<u16>,
    transform: Value,
}

impl Trace for EncoderStream {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.transform);
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_plain(
        agent,
        DECODER_STREAM,
        construct_decoder,
        0,
        &[
            ("encoding", "get encoding", decoder_encoding),
            ("fatal", "get fatal", decoder_fatal),
            ("ignoreBOM", "get ignoreBOM", decoder_ignore_bom),
            ("readable", "get readable", side::<0, true>),
            ("writable", "get writable", side::<0, false>),
        ],
        &[],
    )?;
    install_plain(
        agent,
        ENCODER_STREAM,
        construct_encoder,
        0,
        &[
            ("encoding", "get encoding", encoder_encoding),
            ("readable", "get readable", side::<1, true>),
            ("writable", "get writable", side::<1, false>),
        ],
        &[],
    )
}

fn construct_decoder(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("TextDecoderStream requires construction");
    };
    let state = new_decoder_state(agent, args)?;
    let prototype = agent.host_prototype_from_new_target(DECODER_STREAM, target)?;
    let object = new_object(
        agent,
        DECODER_STREAM,
        prototype,
        DecoderStream {
            state,
            transform: Value::UNDEFINED,
        },
    )?;
    super::rooted(agent, object, |agent| {
        let stream = transform::create_native_transform(agent, decode_chunk, decode_flush, object)?;
        decoder(agent, object).borrow_mut().transform = stream;
        Ok(object)
    })
}

fn decoder(agent: &Agent, object: Value) -> std::rc::Rc<std::cell::RefCell<DecoderStream>> {
    find(agent, object, DECODER_STREAM).expect("a TextDecoderStream")
}

/// "Decode and enqueue a chunk": the chunk must be a BufferSource.
fn decode_chunk(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let chunk = arg(args, 0);
    let controller = arg(args, 1);
    if !agent.is_web_buffer_source(chunk) {
        return agent.type_error("TextDecoderStream chunks must be BufferSource values");
    }
    let source = agent.web_buffer_source(chunk)?;
    let bytes = agent.web_buffer_bytes(source).to_vec();
    decode_and_enqueue(agent, data, controller, &bytes, false)
}

/// "Flush and enqueue": decode buffered input at the end of the stream.
fn decode_flush(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    decode_and_enqueue(agent, data, arg(args, 0), &[], true)
}

fn decode_and_enqueue(
    agent: &mut Agent,
    data: Value,
    controller: Value,
    bytes: &[u8],
    end: bool,
) -> JsResult<Value> {
    let shared = decoder(agent, data);
    // Work on a copy so that no borrow is held while script can run.
    let mut state = shared.borrow().state.clone();
    let mut output = String::new();
    let outcome = state.decode_into(agent, bytes, end, &mut output)?;
    if outcome.is_err() {
        shared.borrow_mut().state = state;
        return agent.type_error("malformed encoded text");
    }
    let text = state.strip_bom(&output).to_owned();
    shared.borrow_mut().state = state;
    if !text.is_empty() {
        let chunk = agent.string(&text)?;
        transform::controller_enqueue(agent, controller, chunk)?;
    }
    Ok(Value::UNDEFINED)
}

fn decoder_encoding(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let name = this::<DecoderStream>(agent, receiver, DECODER_STREAM)?
        .borrow()
        .state
        .encoding
        .name()
        .to_ascii_lowercase();
    agent.string(&name)
}

fn decoder_fatal(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = this::<DecoderStream>(agent, receiver, DECODER_STREAM)?;
    let fatal = matches!(state.borrow().state.mode, DecoderErrorMode::Fatal);
    Ok(Value::boolean(fatal))
}

fn decoder_ignore_bom(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = this::<DecoderStream>(agent, receiver, DECODER_STREAM)?;
    let ignore = state.borrow().state.ignore_bom;
    Ok(Value::boolean(ignore))
}

fn construct_encoder(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("TextEncoderStream requires construction");
    };
    let prototype = agent.host_prototype_from_new_target(ENCODER_STREAM, target)?;
    let object = new_object(
        agent,
        ENCODER_STREAM,
        prototype,
        EncoderStream {
            pending_high_surrogate: None,
            transform: Value::UNDEFINED,
        },
    )?;
    super::rooted(agent, object, |agent| {
        let stream = transform::create_native_transform(agent, encode_chunk, encode_flush, object)?;
        encoder(agent, object).borrow_mut().transform = stream;
        Ok(object)
    })
}

fn encoder(agent: &Agent, object: Value) -> std::rc::Rc<std::cell::RefCell<EncoderStream>> {
    find(agent, object, ENCODER_STREAM).expect("a TextEncoderStream")
}

/// "Encode and enqueue a chunk": the chunk is converted to a DOMString and
/// a surrogate pair split across chunks is joined.
fn encode_chunk(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let controller = arg(args, 1);
    let input = agent.to_string(arg(args, 0))?;
    let units: Vec<u16> = agent.heap.string(input).units().collect();
    let shared = encoder(agent, data);
    let mut pending = shared.borrow().pending_high_surrogate;
    let mut output = String::new();
    for unit in units {
        if let Some(high) = pending.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                let scalar =
                    0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
                output.push(char::from_u32(scalar).unwrap_or(char::REPLACEMENT_CHARACTER));
                continue;
            }
            output.push(char::REPLACEMENT_CHARACTER);
        }
        if (0xD800..=0xDBFF).contains(&unit) {
            pending = Some(unit);
        } else {
            output.push(char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
    }
    shared.borrow_mut().pending_high_surrogate = pending;
    if !output.is_empty() {
        let owner = controller.as_object().expect("a transform controller");
        let chunk = agent.new_web_uint8_array(owner, output.as_bytes())?;
        transform::controller_enqueue(agent, controller, chunk)?;
    }
    Ok(Value::UNDEFINED)
}

/// "Encode and flush": a trailing lone high surrogate becomes U+FFFD.
fn encode_flush(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let controller = arg(args, 0);
    let pending = encoder(agent, data)
        .borrow_mut()
        .pending_high_surrogate
        .take();
    if pending.is_some() {
        let owner = controller.as_object().expect("a transform controller");
        let chunk = agent.new_web_uint8_array(owner, "\u{FFFD}".as_bytes())?;
        transform::controller_enqueue(agent, controller, chunk)?;
    }
    Ok(Value::UNDEFINED)
}

fn encoder_encoding(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    this::<EncoderStream>(agent, receiver, ENCODER_STREAM)?;
    agent.string("utf-8")
}

/// The `readable` or `writable` getter: the side of the inner transform.
fn side<const INTERFACE: u8, const READABLE: bool>(
    agent: &mut Agent,
    receiver: Value,
    _: &[Value],
) -> JsResult<Value> {
    let stream = if INTERFACE == 0 {
        this::<DecoderStream>(agent, receiver, DECODER_STREAM)?
            .borrow()
            .transform
    } else {
        this::<EncoderStream>(agent, receiver, ENCODER_STREAM)?
            .borrow()
            .transform
    };
    Ok(transform::sides(agent, stream)[usize::from(!READABLE)])
}

//! The `rustic.*` API in extension script contexts (EXT-03, EXT-04).
//!
//! [`install_api`] evaluates the packaged API script in an agent's running
//! realm, which defines `rustic` on that realm's global and returns a
//! bridge of two functions: `dispatch` (the host delivers an event or a
//! call's result) and `drain` (the host collects the context's requests).
//! The bridge carries no authority: the host attributes every request to
//! the context it came from ([`crate::messaging::Sender`]) and checks it
//! against the live grant.
//!
//! Every host call into a context runs under a step budget, so a listener
//! that loops cannot stall the browser: it is cancelled, and a blocking
//! request listener then follows its failure policy.

use rustic_devtools::json::Value as Json;
use rustic_js::EvalError;
use rustic_js::runtime::{Agent, HostRoot, Value};

/// The API script.
pub const API_SOURCE: &str = include_str!("api.js");

/// Safe points one host call into a context may use.
pub const DEFAULT_STEP_BUDGET: u64 = 20_000_000;
/// Most requests one drain accepts.
pub const MAX_REQUESTS_PER_DRAIN: usize = 4096;

/// Which API surface a context gets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// The background page.
    Background,
    /// A popup, options or other extension page.
    ExtensionPage,
    /// A content script world (runtime, storage and messaging only).
    Content,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::ExtensionPage => "page",
            Self::Content => "content",
        }
    }
}

/// A context's request to the host.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// An API call awaiting a response.
    Call {
        /// The call ID to answer.
        call_id: u64,
        /// The method (`storage.local.get`…).
        method: String,
        /// The arguments.
        args: Vec<Json>,
    },
    /// `webRequest.onX.addListener`.
    AddListener {
        /// The event name.
        event: String,
        /// The context's listener ID.
        listener: u64,
        /// The filter object.
        filter: Json,
        /// `extraInfoSpec`.
        extra: Vec<String>,
    },
    /// `webRequest.onX.removeListener`.
    RemoveListener {
        /// The context's listener ID.
        listener: u64,
    },
    /// The answer to a delivered message (`payload` `None`: no listener
    /// answered).
    Reply {
        /// The delivery's reply ID.
        reply_id: u64,
        /// The answer JSON.
        payload: Option<String>,
    },
    /// `port.postMessage`.
    PortPost {
        /// The port.
        port: u64,
        /// The payload JSON.
        payload: String,
    },
    /// `port.disconnect`.
    PortDisconnect {
        /// The port.
        port: u64,
    },
}

/// Why a context could not be used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeError {
    /// The script threw this (described) value.
    Threw(String),
    /// It ran out of its step budget or was cancelled.
    Cancelled,
    /// The heap is exhausted.
    OutOfMemory,
    /// A request was malformed (the context is misbehaving).
    Protocol(&'static str),
    /// The context has no bridge (the API script failed).
    NoBridge,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Threw(value) => write!(formatter, "uncaught {value}"),
            Self::Cancelled => formatter.write_str("the script ran out of time"),
            Self::OutOfMemory => formatter.write_str("the script ran out of memory"),
            Self::Protocol(why) => write!(formatter, "invalid extension request: {why}"),
            Self::NoBridge => formatter.write_str("the extension API is not installed"),
        }
    }
}

impl std::error::Error for RuntimeError {}

fn eval_error(agent: &mut Agent, error: EvalError) -> RuntimeError {
    match error {
        EvalError::Throw(value) => RuntimeError::Threw(agent.describe_value(value)),
        EvalError::Parse(error) => RuntimeError::Threw(format!("SyntaxError: {error}")),
        EvalError::Compile(error) => RuntimeError::Threw(format!("SyntaxError: {error:?}")),
        EvalError::OutOfMemory => RuntimeError::OutOfMemory,
        _ => RuntimeError::Cancelled,
    }
}

fn abrupt(agent: &mut Agent, error: rustic_js::runtime::Abrupt) -> RuntimeError {
    match error {
        rustic_js::runtime::Abrupt::Throw(value) => {
            RuntimeError::Threw(agent.describe_value(value))
        }
        rustic_js::runtime::Abrupt::OutOfMemory => RuntimeError::OutOfMemory,
        _ => RuntimeError::Cancelled,
    }
}

/// A context's bridge: rooted `dispatch` and `drain` functions.
#[derive(Debug)]
pub struct ApiBridge {
    dispatch: HostRoot,
    drain: HostRoot,
    step_budget: u64,
}

/// Define `rustic` in `agent`'s running realm for a context of `role` of
/// extension `id` (whose origin is `origin`).
pub fn install_api(
    agent: &mut Agent,
    role: Role,
    id: &str,
    origin: &str,
) -> Result<ApiBridge, RuntimeError> {
    let source = format!(
        "({API_SOURCE})({}, {}, {})",
        Json::string(role.name()).to_json(),
        Json::string(id).to_json(),
        Json::string(origin).to_json()
    );
    let bridge = agent
        .evaluate(&source)
        .map_err(|error| eval_error(agent, error))?;
    let root = agent.root(bridge).map_err(|_| RuntimeError::OutOfMemory)?;
    let result = (|| {
        let object = bridge.as_object().ok_or(RuntimeError::NoBridge)?;
        let get = |agent: &mut Agent, name: &str| -> Result<Value, RuntimeError> {
            let key = agent
                .heap
                .key(name)
                .map_err(|_| RuntimeError::OutOfMemory)?;
            agent.get(object, key).map_err(|error| abrupt(agent, error))
        };
        let dispatch = get(agent, "dispatch")?;
        let drain = get(agent, "drain")?;
        Ok(ApiBridge {
            dispatch: agent
                .root(dispatch)
                .map_err(|_| RuntimeError::OutOfMemory)?,
            drain: agent.root(drain).map_err(|_| RuntimeError::OutOfMemory)?,
            step_budget: DEFAULT_STEP_BUDGET,
        })
    })();
    agent.unroot(root);
    result
}

impl ApiBridge {
    /// Change the step budget of each host call.
    pub fn set_step_budget(&mut self, steps: u64) {
        self.step_budget = steps;
    }

    fn call(
        &self,
        agent: &mut Agent,
        function: HostRoot,
        args: &[Value],
    ) -> Result<String, RuntimeError> {
        let function = agent.rooted(function).ok_or(RuntimeError::NoBridge)?;
        let previous = agent.step_budget();
        agent.set_step_budget(Some(self.step_budget));
        let result = agent
            .call(function, Value::UNDEFINED, args)
            .and_then(|value| {
                agent.run_jobs()?;
                Ok(value)
            });
        agent.set_step_budget(previous);
        let value = result.map_err(|error| abrupt(agent, error))?;
        Ok(agent.display(value))
    }

    /// Deliver one host message (JSON); returns the context's synchronous
    /// answer (JSON).
    pub fn dispatch(&self, agent: &mut Agent, message: &Json) -> Result<String, RuntimeError> {
        let text = agent
            .string(&message.to_json())
            .map_err(|_| RuntimeError::OutOfMemory)?;
        self.call(agent, self.dispatch, &[text])
    }

    /// Run `source` in the context as a classic script (an extension file).
    pub fn run_script(&self, agent: &mut Agent, source: &str) -> Result<(), RuntimeError> {
        let previous = agent.step_budget();
        agent.set_step_budget(Some(self.step_budget));
        let result = agent
            .evaluate(source)
            .map_err(|error| eval_error(agent, error))
            .and_then(|_| agent.run_jobs().map_err(|error| abrupt(agent, error)));
        agent.set_step_budget(previous);
        result
    }

    /// Collect the context's requests.
    pub fn drain(&self, agent: &mut Agent) -> Result<Vec<Request>, RuntimeError> {
        let text = self.call(agent, self.drain, &[])?;
        let Json::Array(items) =
            Json::parse(&text).map_err(|_| RuntimeError::Protocol("not JSON"))?
        else {
            return Err(RuntimeError::Protocol("not an array"));
        };
        if items.len() > MAX_REQUESTS_PER_DRAIN {
            return Err(RuntimeError::Protocol("too many requests"));
        }
        items.iter().map(parse_request).collect()
    }
}

fn number(value: &Json, key: &str) -> Result<u64, RuntimeError> {
    value
        .get(key)
        .and_then(Json::as_u64)
        .ok_or(RuntimeError::Protocol("missing number"))
}

fn parse_request(item: &Json) -> Result<Request, RuntimeError> {
    let kind = item
        .get("type")
        .and_then(Json::as_str)
        .ok_or(RuntimeError::Protocol("missing type"))?;
    Ok(match kind {
        "call" => Request::Call {
            call_id: number(item, "callId")?,
            method: item
                .get("method")
                .and_then(Json::as_str)
                .ok_or(RuntimeError::Protocol("missing method"))?
                .to_owned(),
            args: item
                .get("args")
                .and_then(Json::as_array)
                .map(<[Json]>::to_vec)
                .unwrap_or_default(),
        },
        "addListener" => Request::AddListener {
            event: item
                .get("event")
                .and_then(Json::as_str)
                .ok_or(RuntimeError::Protocol("missing event"))?
                .to_owned(),
            listener: number(item, "listener")?,
            filter: item.get("filter").cloned().unwrap_or(Json::Null),
            extra: item
                .get("extra")
                .and_then(Json::as_array)
                .map(|extra| {
                    extra
                        .iter()
                        .filter_map(Json::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        },
        "removeListener" => Request::RemoveListener {
            listener: number(item, "listener")?,
        },
        "reply" => Request::Reply {
            reply_id: number(item, "replyId")?,
            payload: item
                .get("payload")
                .and_then(Json::as_str)
                .map(str::to_owned),
        },
        "portPost" => Request::PortPost {
            port: number(item, "port")?,
            payload: item
                .get("payload")
                .and_then(Json::as_str)
                .ok_or(RuntimeError::Protocol("missing payload"))?
                .to_owned(),
        },
        "portDisconnect" => Request::PortDisconnect {
            port: number(item, "port")?,
        },
        _ => return Err(RuntimeError::Protocol("unknown request")),
    })
}

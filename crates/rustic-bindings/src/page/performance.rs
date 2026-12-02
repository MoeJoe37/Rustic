//! High-Resolution Time, Performance Timeline, User Timing, Navigation Timing,
//! Resource Timing, `PerformanceObserver`, and `ReportingObserver`
//! (`web.performance`).
//!
//! All entry timelines, resource buffers, observer registries, and report
//! queues enforce explicit upper bounds so hostile scripts cannot exhaust
//! host memory.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rustic_js::runtime::{
    Abrupt, Agent, HostRoot, IntegrityLevel, JsResult, ObjectId, PropertyDescriptor, Value,
};

use crate::dom_exception;
use crate::webidl::{DomStringConversion, to_dom_string};

use super::events::{self, define_method};
use super::{illegal_constructor, install_interface, prototype, required_arg, with_page};

const PERFORMANCE: &str = "Performance";
const PERFORMANCE_ENTRY: &str = "PerformanceEntry";
const PERFORMANCE_MARK: &str = "PerformanceMark";
const PERFORMANCE_MEASURE: &str = "PerformanceMeasure";
const PERFORMANCE_NAVIGATION_TIMING: &str = "PerformanceNavigationTiming";
const PERFORMANCE_RESOURCE_TIMING: &str = "PerformanceResourceTiming";
const PERFORMANCE_OBSERVER: &str = "PerformanceObserver";
const PERFORMANCE_OBSERVER_ENTRY_LIST: &str = "PerformanceObserverEntryList";
const REPORTING_OBSERVER: &str = "ReportingObserver";
const REPORT: &str = "Report";

/// Default maximum buffered `PerformanceResourceTiming` entries (W3C Resource Timing §4).
const DEFAULT_RESOURCE_BUFFER_SIZE: usize = 250;
/// Hard ceiling on `setResourceTimingBufferSize(maxSize)`.
const MAX_RESOURCE_BUFFER_SIZE: usize = 4096;
/// Hard ceiling on buffered User Timing (`mark` + `measure`) entries.
const MAX_USER_TIMING_ENTRIES: usize = 2048;
/// Hard ceiling on active `PerformanceObserver` instances per page.
const MAX_PERF_OBSERVERS: usize = 128;
/// Hard ceiling on queued entries per `PerformanceObserver`.
const MAX_OBSERVER_QUEUE: usize = 1024;
/// Hard ceiling on active `ReportingObserver` instances per page.
const MAX_REPORTING_OBSERVERS: usize = 64;
/// Hard ceiling on buffered `Report` entries per page.
const MAX_BUFFERED_REPORTS: usize = 256;

const SUPPORTED_ENTRY_TYPES: &[&str] = &["mark", "measure", "navigation", "resource"];

/// Host-supplied resource timing record for [`record_resource_timing`].
#[derive(Clone, Debug)]
pub struct ResourceTimingInit {
    /// Resource URL (becomes `entry.name`).
    pub name: String,
    /// Initiator type (e.g. `"fetch"`, `"script"`, `"img"`, `"link"`).
    pub initiator_type: String,
    /// ALPN protocol string (e.g. `"h2"`, `"http/1.1"`).
    pub next_hop_protocol: String,
    /// `fetchStart` timestamp in ms relative to `timeOrigin`.
    pub fetch_start: f64,
    /// `responseStart` timestamp in ms relative to `timeOrigin`.
    pub response_start: f64,
    /// `responseEnd` timestamp in ms relative to `timeOrigin`.
    pub response_end: f64,
    /// Total wire transfer size in bytes.
    pub transfer_size: u64,
    /// Compressed body size in bytes.
    pub encoded_body_size: u64,
    /// Uncompressed body size in bytes.
    pub decoded_body_size: u64,
}

#[derive(Clone, Debug)]
enum EntryPayload {
    Mark {
        detail: Value,
    },
    Measure {
        detail: Value,
    },
    Navigation {
        nav_type: &'static str,
        redirect_count: u32,
        fetch_start: f64,
        response_start: f64,
        response_end: f64,
        dom_interactive: f64,
        dom_content_loaded_start: f64,
        dom_content_loaded_end: f64,
        load_event_start: f64,
        load_event_end: f64,
    },
    Resource {
        initiator_type: String,
        next_hop_protocol: String,
        fetch_start: f64,
        response_start: f64,
        response_end: f64,
        transfer_size: u64,
        encoded_body_size: u64,
        decoded_body_size: u64,
    },
}

#[derive(Clone, Debug)]
struct PerfEntryData {
    name: String,
    entry_type: &'static str,
    start_time: f64,
    duration: f64,
    payload: EntryPayload,
}

struct StoredUserEntry {
    data: Rc<PerfEntryData>,
    detail_root: Option<HostRoot>,
}

impl std::fmt::Debug for StoredUserEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredUserEntry")
            .field("name", &self.data.name)
            .field("entry_type", &self.data.entry_type)
            .finish()
    }
}

#[derive(Debug)]
struct PerfObserverRecord {
    observer_obj: Value,
    observer_root: Option<HostRoot>,
    callback: Value,
    active: bool,
    entry_types: Vec<String>,
    pending: VecDeque<Rc<PerfEntryData>>,
}

#[derive(Clone, Debug)]
struct ReportData {
    report_type: String,
    url: String,
    message: String,
}

#[derive(Debug)]
struct ReportingObserverRecord {
    observer_obj: Value,
    observer_root: Option<HostRoot>,
    callback: Value,
    active: bool,
    types: Option<Vec<String>>,
    buffered: bool,
    pending: VecDeque<Rc<ReportData>>,
}

struct PerfObserverHandle {
    id: u64,
}

struct ReportingObserverHandle {
    id: u64,
}

struct EntryListHandle {
    entries: Vec<Rc<PerfEntryData>>,
}

/// Per-page performance timeline, `PerformanceObserver`, and `ReportingObserver` state.
#[derive(Debug)]
pub(super) struct PerformanceState {
    time_origin_ms: f64,
    origin_instant: Instant,
    performance_obj: RefCell<Option<(Value, HostRoot)>>,
    navigation_entry: Rc<PerfEntryData>,
    user_entries: RefCell<VecDeque<StoredUserEntry>>,
    resource_entries: RefCell<VecDeque<Rc<PerfEntryData>>>,
    resource_buffer_size: Cell<usize>,
    next_observer_id: Cell<u64>,
    perf_observers: RefCell<Vec<(u64, PerfObserverRecord)>>,
    perf_notify_fn: ObjectId,
    perf_notify_queued: Cell<bool>,
    reports: RefCell<VecDeque<Rc<ReportData>>>,
    reporting_observers: RefCell<Vec<(u64, ReportingObserverRecord)>>,
    report_notify_fn: ObjectId,
    report_notify_queued: Cell<bool>,
}

impl PerformanceState {
    pub(super) fn new(agent: &mut Agent, document_url: &str) -> JsResult<Self> {
        let time_origin_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        let perf_notify_fn =
            agent.new_native_function(notify_perf_observers, "notifyPerformanceObservers", 0)?;
        agent.root(Value::object(perf_notify_fn))?;
        let report_notify_fn =
            agent.new_native_function(notify_reporting_observers, "notifyReportingObservers", 0)?;
        agent.root(Value::object(report_notify_fn))?;

        let navigation_entry = Rc::new(PerfEntryData {
            name: document_url.to_owned(),
            entry_type: "navigation",
            start_time: 0.0,
            duration: 12.0,
            payload: EntryPayload::Navigation {
                nav_type: "navigate",
                redirect_count: 0,
                fetch_start: 0.5,
                response_start: 2.0,
                response_end: 3.5,
                dom_interactive: 8.0,
                dom_content_loaded_start: 9.0,
                dom_content_loaded_end: 10.0,
                load_event_start: 11.0,
                load_event_end: 12.0,
            },
        });

        Ok(Self {
            time_origin_ms,
            origin_instant: Instant::now(),
            performance_obj: RefCell::new(None),
            navigation_entry,
            user_entries: RefCell::new(VecDeque::new()),
            resource_entries: RefCell::new(VecDeque::new()),
            resource_buffer_size: Cell::new(DEFAULT_RESOURCE_BUFFER_SIZE),
            next_observer_id: Cell::new(1),
            perf_observers: RefCell::new(Vec::new()),
            perf_notify_fn,
            perf_notify_queued: Cell::new(false),
            reports: RefCell::new(VecDeque::new()),
            reporting_observers: RefCell::new(Vec::new()),
            report_notify_fn,
            report_notify_queued: Cell::new(false),
        })
    }

    fn now_ms(&self, page_now: std::time::Duration) -> f64 {
        let host_ms = page_now.as_secs_f64() * 1000.0;
        let elapsed_ms = self.origin_instant.elapsed().as_secs_f64() * 1000.0;
        // Coarsen slightly to 0.005 ms (5 microseconds) for monotonic HR-TIME.
        let raw = host_ms + elapsed_ms;
        (raw * 200.0).floor() / 200.0
    }
}

/// Install Performance, PerformanceEntry hierarchy, PerformanceObserver, and
/// ReportingObserver interfaces on the realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        PERFORMANCE,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[("timeOrigin", "get timeOrigin", perf_time_origin)],
        |agent, proto| {
            define_method(agent, proto, "now", perf_now, 0)?;
            define_method(agent, proto, "mark", perf_mark, 1)?;
            define_method(agent, proto, "measure", perf_measure, 1)?;
            define_method(agent, proto, "clearMarks", perf_clear_marks, 0)?;
            define_method(agent, proto, "clearMeasures", perf_clear_measures, 0)?;
            define_method(agent, proto, "getEntries", perf_get_entries, 0)?;
            define_method(
                agent,
                proto,
                "getEntriesByType",
                perf_get_entries_by_type,
                1,
            )?;
            define_method(
                agent,
                proto,
                "getEntriesByName",
                perf_get_entries_by_name,
                1,
            )?;
            define_method(
                agent,
                proto,
                "setResourceTimingBufferSize",
                perf_set_resource_buffer_size,
                1,
            )?;
            define_method(
                agent,
                proto,
                "clearResourceTimings",
                perf_clear_resource_timings,
                0,
            )?;
            define_method(agent, proto, "toJSON", perf_to_json, 0)
        },
    )?;

    install_interface(
        agent,
        PERFORMANCE_ENTRY,
        None,
        illegal_constructor,
        0,
        &[
            ("name", "get name", entry_name),
            ("entryType", "get entryType", entry_type),
            ("startTime", "get startTime", entry_start_time),
            ("duration", "get duration", entry_duration),
        ],
        |agent, proto| define_method(agent, proto, "toJSON", entry_to_json, 0),
    )?;

    install_interface(
        agent,
        PERFORMANCE_MARK,
        Some(PERFORMANCE_ENTRY),
        construct_performance_mark,
        1,
        &[("detail", "get detail", entry_detail)],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        PERFORMANCE_MEASURE,
        Some(PERFORMANCE_ENTRY),
        illegal_constructor,
        0,
        &[("detail", "get detail", entry_detail)],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        PERFORMANCE_NAVIGATION_TIMING,
        Some(PERFORMANCE_ENTRY),
        illegal_constructor,
        0,
        &[
            ("type", "get type", nav_type),
            ("redirectCount", "get redirectCount", nav_redirect_count),
            ("fetchStart", "get fetchStart", timing_fetch_start),
            ("responseStart", "get responseStart", timing_response_start),
            ("responseEnd", "get responseEnd", timing_response_end),
            ("domInteractive", "get domInteractive", nav_dom_interactive),
            (
                "domContentLoadedEventStart",
                "get domContentLoadedEventStart",
                nav_dcl_start,
            ),
            (
                "domContentLoadedEventEnd",
                "get domContentLoadedEventEnd",
                nav_dcl_end,
            ),
            ("loadEventStart", "get loadEventStart", nav_load_event_start),
            ("loadEventEnd", "get loadEventEnd", nav_load_event_end),
        ],
        |agent, proto| define_method(agent, proto, "toJSON", entry_to_json, 0),
    )?;

    install_interface(
        agent,
        PERFORMANCE_RESOURCE_TIMING,
        Some(PERFORMANCE_ENTRY),
        illegal_constructor,
        0,
        &[
            ("initiatorType", "get initiatorType", res_initiator_type),
            (
                "nextHopProtocol",
                "get nextHopProtocol",
                res_next_hop_protocol,
            ),
            ("fetchStart", "get fetchStart", timing_fetch_start),
            ("responseStart", "get responseStart", timing_response_start),
            ("responseEnd", "get responseEnd", timing_response_end),
            ("transferSize", "get transferSize", res_transfer_size),
            (
                "encodedBodySize",
                "get encodedBodySize",
                res_encoded_body_size,
            ),
            (
                "decodedBodySize",
                "get decodedBodySize",
                res_decoded_body_size,
            ),
        ],
        |agent, proto| define_method(agent, proto, "toJSON", entry_to_json, 0),
    )?;

    install_interface(
        agent,
        PERFORMANCE_OBSERVER_ENTRY_LIST,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "getEntries", entry_list_get_entries, 0)?;
            define_method(
                agent,
                proto,
                "getEntriesByType",
                entry_list_get_entries_by_type,
                1,
            )?;
            define_method(
                agent,
                proto,
                "getEntriesByName",
                entry_list_get_entries_by_name,
                1,
            )
        },
    )?;

    install_interface(
        agent,
        PERFORMANCE_OBSERVER,
        None,
        construct_perf_observer,
        1,
        &[],
        |agent, proto| {
            define_method(agent, proto, "observe", perf_observer_observe, 1)?;
            define_method(agent, proto, "disconnect", perf_observer_disconnect, 0)?;
            define_method(agent, proto, "takeRecords", perf_observer_take_records, 0)
        },
    )?;

    // Static getter `PerformanceObserver.supportedEntryTypes`.
    let global = agent.intrinsics.global;
    let po_key = agent.heap.key(PERFORMANCE_OBSERVER)?;
    if let Some(po_ctor) = agent.get(global, po_key)?.as_object() {
        let get = Value::object(agent.new_native_function(
            perf_observer_supported_entry_types,
            "get supportedEntryTypes",
            0,
        )?);
        let key = agent.heap.key("supportedEntryTypes")?;
        agent.define_property_or_throw(
            po_ctor,
            key,
            PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
        )?;
    }

    install_interface(
        agent,
        REPORT,
        None,
        illegal_constructor,
        0,
        &[
            ("type", "get type", report_type),
            ("url", "get url", report_url),
            ("body", "get body", report_body),
        ],
        |agent, proto| define_method(agent, proto, "toJSON", report_to_json, 0),
    )?;

    install_interface(
        agent,
        REPORTING_OBSERVER,
        None,
        construct_reporting_observer,
        1,
        &[],
        |agent, proto| {
            define_method(agent, proto, "observe", reporting_observer_observe, 0)?;
            define_method(agent, proto, "disconnect", reporting_observer_disconnect, 0)?;
            define_method(
                agent,
                proto,
                "takeRecords",
                reporting_observer_take_records,
                0,
            )
        },
    )
}

/// Getter for `window.performance`.
pub(super) fn performance_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        if let Some((obj, _)) = page.performance.performance_obj.borrow().as_ref() {
            return Ok(*obj);
        }
        let proto = prototype(agent, PERFORMANCE)?;
        let obj_id = agent.new_object_with(Some(proto))?;
        let obj = Value::object(obj_id);
        let root = agent.root(obj)?;
        *page.performance.performance_obj.borrow_mut() = Some((obj, root));
        events::register_target(agent, obj)?;
        Ok(obj)
    })
}

/// Record a `PerformanceResourceTiming` entry from the host and notify any
/// observing `PerformanceObserver`s.
pub fn record_resource_timing(agent: &mut Agent, timing: ResourceTimingInit) -> JsResult<()> {
    let duration = (timing.response_end - timing.fetch_start).max(0.0);
    let entry = Rc::new(PerfEntryData {
        name: timing.name,
        entry_type: "resource",
        start_time: timing.fetch_start.max(0.0),
        duration,
        payload: EntryPayload::Resource {
            initiator_type: timing.initiator_type,
            next_hop_protocol: timing.next_hop_protocol,
            fetch_start: timing.fetch_start,
            response_start: timing.response_start,
            response_end: timing.response_end,
            transfer_size: timing.transfer_size,
            encoded_body_size: timing.encoded_body_size,
            decoded_body_size: timing.decoded_body_size,
        },
    });
    with_page(agent, |agent, page| {
        let limit = page.performance.resource_buffer_size.get();
        {
            let mut buf = page.performance.resource_entries.borrow_mut();
            if buf.len() < limit {
                buf.push_back(Rc::clone(&entry));
            }
        }
        queue_entry_for_observers(agent, page, entry)
    })
}

/// Queue a browser report (deprecation, intervention, csp-violation, etc.)
/// into the bounded report buffer and notify matching `ReportingObserver`s.
pub fn queue_report(
    agent: &mut Agent,
    report_type: &str,
    url: &str,
    body_message: &str,
) -> JsResult<()> {
    let report = Rc::new(ReportData {
        report_type: report_type.to_owned(),
        url: url.to_owned(),
        message: body_message.to_owned(),
    });
    with_page(agent, |agent, page| {
        {
            let mut buf = page.performance.reports.borrow_mut();
            if buf.len() >= MAX_BUFFERED_REPORTS {
                buf.pop_front();
            }
            buf.push_back(Rc::clone(&report));
        }
        let mut should_notify = false;
        {
            let mut observers = page.performance.reporting_observers.borrow_mut();
            for (_, rec) in observers.iter_mut() {
                if !rec.active {
                    continue;
                }
                let matches = match &rec.types {
                    None => true,
                    Some(types) => types.iter().any(|t| t == report_type),
                };
                if matches {
                    if rec.pending.len() >= MAX_OBSERVER_QUEUE {
                        rec.pending.pop_front();
                    }
                    rec.pending.push_back(Rc::clone(&report));
                    should_notify = true;
                }
            }
        }
        if should_notify && !page.performance.report_notify_queued.get() {
            page.performance.report_notify_queued.set(true);
            agent.enqueue_microtask(
                Value::object(page.performance.report_notify_fn),
                Value::UNDEFINED,
            )?;
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Performance methods
// ---------------------------------------------------------------------------

fn check_performance_receiver(agent: &mut Agent, this: Value) -> JsResult<()> {
    with_page(agent, |agent, page| {
        if let Some((obj, _)) = page.performance.performance_obj.borrow().as_ref() {
            if *obj == this {
                return Ok(());
            }
        }
        agent.type_error("expected a Performance receiver")
    })
}

fn perf_time_origin(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    with_page(agent, |_, page| {
        Ok(Value::number(page.performance.time_origin_ms))
    })
}

fn perf_now(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    with_page(agent, |_, page| {
        Ok(Value::number(page.performance.now_ms(page.now.get())))
    })
}

fn perf_mark(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let name_val = required_arg(agent, args, 0)?;
    let name = to_lossy(agent, name_val)?;
    if name.is_empty() {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "mark name cannot be empty",
        )?));
    }
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let (start_time, detail) = parse_mark_options(agent, options)?;
    let entry = Rc::new(PerfEntryData {
        name,
        entry_type: "mark",
        start_time,
        duration: 0.0,
        payload: EntryPayload::Mark { detail },
    });
    let detail_root = if detail.as_object().is_some() || detail.as_string().is_some() {
        Some(agent.root(detail)?)
    } else {
        None
    };
    with_page(agent, |agent, page| {
        let evicted_root = {
            let mut entries = page.performance.user_entries.borrow_mut();
            let evicted = if entries.len() >= MAX_USER_TIMING_ENTRIES {
                entries.pop_front().and_then(|e| e.detail_root)
            } else {
                None
            };
            entries.push_back(StoredUserEntry {
                data: Rc::clone(&entry),
                detail_root,
            });
            evicted
        };
        if let Some(root) = evicted_root {
            agent.unroot(root);
        }
        queue_entry_for_observers(agent, page, Rc::clone(&entry))?;
        wrap_entry(agent, entry)
    })
}

fn perf_measure(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let name_val = required_arg(agent, args, 0)?;
    let name = to_lossy(agent, name_val)?;
    if name.is_empty() {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "measure name cannot be empty",
        )?));
    }
    let start_or_options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let end_mark = args.get(2).copied().unwrap_or(Value::UNDEFINED);

    let (start_time, duration, detail) = if let Some(opts_obj) = start_or_options.as_object() {
        if end_mark != Value::UNDEFINED {
            return agent
                .type_error("endMark cannot be provided when startOrMeasureOptions is an object");
        }
        let detail_k = agent.heap.key("detail")?;
        let start_k = agent.heap.key("start")?;
        let duration_k = agent.heap.key("duration")?;
        let end_k = agent.heap.key("end")?;

        let detail_val = agent.get(opts_obj, detail_k)?;
        let detail = if detail_val == Value::UNDEFINED {
            Value::NULL
        } else {
            detail_val
        };
        let start_val = agent.get(opts_obj, start_k)?;
        let dur_val = agent.get(opts_obj, duration_k)?;
        let end_val = agent.get(opts_obj, end_k)?;

        let has_start = start_val != Value::UNDEFINED;
        let has_dur = dur_val != Value::UNDEFINED;
        let has_end = end_val != Value::UNDEFINED;

        if has_start && has_dur && has_end {
            return agent.type_error("cannot specify start, duration, and end simultaneously");
        }
        if has_dur && !has_start && !has_end {
            return agent.type_error("duration requires either start or end");
        }

        let now = with_page(agent, |_, page| Ok(page.performance.now_ms(page.now.get())))?;
        let (s, e) = if !has_start && !has_dur && !has_end {
            (0.0, now)
        } else if has_start && has_dur {
            let s = resolve_mark_or_time(agent, start_val)?;
            let d = agent.to_number(dur_val)?;
            if !d.is_finite() {
                return agent.type_error("measure duration must be finite");
            }
            (s, s + d)
        } else if has_end && has_dur {
            let e = resolve_mark_or_time(agent, end_val)?;
            let d = agent.to_number(dur_val)?;
            if !d.is_finite() {
                return agent.type_error("measure duration must be finite");
            }
            (e - d, e)
        } else if has_start && has_end {
            let s = resolve_mark_or_time(agent, start_val)?;
            let e = resolve_mark_or_time(agent, end_val)?;
            (s, e)
        } else if has_start {
            let s = resolve_mark_or_time(agent, start_val)?;
            (s, now)
        } else {
            let e = resolve_mark_or_time(agent, end_val)?;
            (0.0, e)
        };
        (s, e - s, detail)
    } else {
        let s = if start_or_options.is_nullish() {
            0.0
        } else {
            let mark_name = to_lossy(agent, start_or_options)?;
            lookup_mark_time(agent, &mark_name)?
        };
        let e = if end_mark.is_nullish() {
            with_page(agent, |_, page| Ok(page.performance.now_ms(page.now.get())))?
        } else {
            let mark_name = to_lossy(agent, end_mark)?;
            lookup_mark_time(agent, &mark_name)?
        };
        (s, e - s, Value::NULL)
    };

    let entry = Rc::new(PerfEntryData {
        name,
        entry_type: "measure",
        start_time,
        duration,
        payload: EntryPayload::Measure { detail },
    });
    let detail_root = if detail.as_object().is_some() || detail.as_string().is_some() {
        Some(agent.root(detail)?)
    } else {
        None
    };
    with_page(agent, |agent, page| {
        let evicted_root = {
            let mut entries = page.performance.user_entries.borrow_mut();
            let evicted = if entries.len() >= MAX_USER_TIMING_ENTRIES {
                entries.pop_front().and_then(|e| e.detail_root)
            } else {
                None
            };
            entries.push_back(StoredUserEntry {
                data: Rc::clone(&entry),
                detail_root,
            });
            evicted
        };
        if let Some(root) = evicted_root {
            agent.unroot(root);
        }
        queue_entry_for_observers(agent, page, Rc::clone(&entry))?;
        wrap_entry(agent, entry)
    })
}

fn perf_clear_marks(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let filter = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => Some(to_lossy(agent, v)?),
        _ => None,
    };
    clear_user_entries(agent, "mark", filter.as_deref())?;
    Ok(Value::UNDEFINED)
}

fn perf_clear_measures(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let filter = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => Some(to_lossy(agent, v)?),
        _ => None,
    };
    clear_user_entries(agent, "measure", filter.as_deref())?;
    Ok(Value::UNDEFINED)
}

fn clear_user_entries(
    agent: &mut Agent,
    entry_type: &'static str,
    name: Option<&str>,
) -> JsResult<()> {
    let removed_roots = with_page(agent, |_, page| {
        let mut entries = page.performance.user_entries.borrow_mut();
        let mut roots = Vec::new();
        entries.retain(|stored| {
            let remove =
                stored.data.entry_type == entry_type && name.is_none_or(|n| stored.data.name == n);
            if remove {
                if let Some(r) = stored.detail_root {
                    roots.push(r);
                }
                false
            } else {
                true
            }
        });
        Ok(roots)
    })?;
    for root in removed_roots {
        agent.unroot(root);
    }
    Ok(())
}

fn perf_get_entries(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let list = collect_all_entries(agent, None, None)?;
    entries_to_js_array(agent, &list)
}

fn perf_get_entries_by_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    let ty = to_lossy(agent, arg0)?;
    let list = collect_all_entries(agent, Some(&ty), None)?;
    entries_to_js_array(agent, &list)
}

fn perf_get_entries_by_name(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    let name = to_lossy(agent, arg0)?;
    let ty = match args.get(1).copied() {
        Some(v) if v != Value::UNDEFINED => Some(to_lossy(agent, v)?),
        _ => None,
    };
    let list = collect_all_entries(agent, ty.as_deref(), Some(&name))?;
    entries_to_js_array(agent, &list)
}

fn perf_set_resource_buffer_size(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let val = required_arg(agent, args, 0)?;
    let num = agent.to_number(val)?;
    let size = if !num.is_finite() || num <= 0.0 {
        0
    } else {
        (num as usize).min(MAX_RESOURCE_BUFFER_SIZE)
    };
    with_page(agent, |_, page| {
        page.performance.resource_buffer_size.set(size);
        Ok(Value::UNDEFINED)
    })
}

fn perf_clear_resource_timings(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    with_page(agent, |_, page| {
        page.performance.resource_entries.borrow_mut().clear();
        Ok(Value::UNDEFINED)
    })
}

fn perf_to_json(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    check_performance_receiver(agent, this)?;
    let time_origin = with_page(agent, |_, page| Ok(page.performance.time_origin_ms))?;
    let obj = agent.new_object()?;
    let k = agent.heap.key("timeOrigin")?;
    agent.create_data_property_or_throw(obj, k, Value::number(time_origin))?;
    Ok(Value::object(obj))
}

fn parse_mark_options(agent: &mut Agent, options: Value) -> JsResult<(f64, Value)> {
    let default_now = with_page(agent, |_, page| Ok(page.performance.now_ms(page.now.get())))?;
    if options.is_nullish() {
        return Ok((default_now, Value::NULL));
    }
    let Some(obj) = options.as_object() else {
        return agent.type_error("PerformanceMarkOptions must be an object");
    };
    let start_k = agent.heap.key("startTime")?;
    let start_val = agent.get(obj, start_k)?;
    let start_time = if start_val == Value::UNDEFINED {
        default_now
    } else {
        let num = agent.to_number(start_val)?;
        if !num.is_finite() || num < 0.0 {
            return agent.type_error("PerformanceMark startTime must be non-negative and finite");
        }
        num
    };
    let detail_k = agent.heap.key("detail")?;
    let detail_val = agent.get(obj, detail_k)?;
    let detail = if detail_val == Value::UNDEFINED {
        Value::NULL
    } else {
        detail_val
    };
    Ok((start_time, detail))
}

fn resolve_mark_or_time(agent: &mut Agent, value: Value) -> JsResult<f64> {
    if let Some(num) = value.as_number() {
        if !num.is_finite() || num < 0.0 {
            return agent.type_error("timestamp must be non-negative and finite");
        }
        return Ok(num);
    }
    let mark_name = to_lossy(agent, value)?;
    lookup_mark_time(agent, &mark_name)
}

fn lookup_mark_time(agent: &mut Agent, mark_name: &str) -> JsResult<f64> {
    let found = with_page(agent, |_, page| {
        let entries = page.performance.user_entries.borrow();
        let found = entries
            .iter()
            .rev()
            .find(|e| e.data.entry_type == "mark" && e.data.name == mark_name)
            .map(|e| e.data.start_time);
        Ok(found)
    })?;
    match found {
        Some(t) => Ok(t),
        None => Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            &format!("mark '{mark_name}' does not exist"),
        )?)),
    }
}

fn collect_all_entries(
    agent: &mut Agent,
    type_filter: Option<&str>,
    name_filter: Option<&str>,
) -> JsResult<Vec<Rc<PerfEntryData>>> {
    with_page(agent, |_, page| {
        let mut out = Vec::new();
        let matches = |e: &PerfEntryData| {
            type_filter.is_none_or(|t| e.entry_type == t) && name_filter.is_none_or(|n| e.name == n)
        };
        if matches(&page.performance.navigation_entry) {
            out.push(Rc::clone(&page.performance.navigation_entry));
        }
        for res in page.performance.resource_entries.borrow().iter() {
            if matches(res) {
                out.push(Rc::clone(res));
            }
        }
        for user in page.performance.user_entries.borrow().iter() {
            if matches(&user.data) {
                out.push(Rc::clone(&user.data));
            }
        }
        out.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));
        Ok(out)
    })
}

fn entries_to_js_array(agent: &mut Agent, list: &[Rc<PerfEntryData>]) -> JsResult<Value> {
    let arr = agent.new_array()?;
    for (idx, entry) in list.iter().enumerate() {
        let wrapped = wrap_entry(agent, Rc::clone(entry))?;
        let key = agent.heap.key(&idx.to_string())?;
        agent.create_data_property_or_throw(arr, key, wrapped)?;
    }
    Ok(Value::object(arr))
}

struct EntryHolder(Rc<PerfEntryData>);

fn wrap_entry(agent: &mut Agent, entry: Rc<PerfEntryData>) -> JsResult<Value> {
    let iface = match entry.payload {
        EntryPayload::Mark { .. } => PERFORMANCE_MARK,
        EntryPayload::Measure { .. } => PERFORMANCE_MEASURE,
        EntryPayload::Navigation { .. } => PERFORMANCE_NAVIGATION_TIMING,
        EntryPayload::Resource { .. } => PERFORMANCE_RESOURCE_TIMING,
    };
    let proto = prototype(agent, iface)?;
    let obj = agent.new_host_state(PERFORMANCE_ENTRY, proto, EntryHolder(entry), 0)?;
    Ok(Value::object(obj))
}

fn entry_data(agent: &mut Agent, this: Value) -> JsResult<Rc<PerfEntryData>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a PerformanceEntry receiver");
    };
    match agent.host_state::<EntryHolder>(obj, PERFORMANCE_ENTRY) {
        Some(holder) => Ok(Rc::clone(&holder.0)),
        None => agent.type_error("expected a PerformanceEntry receiver"),
    }
}

fn construct_performance_mark(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("PerformanceMark requires new");
    };
    let name_val = required_arg(agent, args, 0)?;
    let name = to_lossy(agent, name_val)?;
    if name.is_empty() {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "mark name cannot be empty",
        )?));
    }
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let (start_time, detail) = parse_mark_options(agent, options)?;
    let proto = agent.host_prototype_from_new_target(PERFORMANCE_MARK, new_target)?;
    let entry = Rc::new(PerfEntryData {
        name,
        entry_type: "mark",
        start_time,
        duration: 0.0,
        payload: EntryPayload::Mark { detail },
    });
    let obj = agent.new_host_state(PERFORMANCE_ENTRY, proto, EntryHolder(entry), 0)?;
    Ok(Value::object(obj))
}

fn entry_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(&data.name)?))
}

fn entry_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(data.entry_type)?))
}

fn entry_start_time(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    Ok(Value::number(data.start_time))
}

fn entry_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    Ok(Value::number(data.duration))
}

fn entry_detail(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Mark { detail } | EntryPayload::Measure { detail } => Ok(detail),
        _ => agent.type_error("expected a PerformanceMark or PerformanceMeasure receiver"),
    }
}

fn nav_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation { nav_type, .. } => {
            Ok(Value::string(agent.heap.intern_str(nav_type)?))
        }
        _ => agent.type_error("expected a PerformanceNavigationTiming receiver"),
    }
}

fn nav_redirect_count(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation { redirect_count, .. } => {
            Ok(Value::number(f64::from(redirect_count)))
        }
        _ => agent.type_error("expected a PerformanceNavigationTiming receiver"),
    }
}

fn timing_fetch_start(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation { fetch_start, .. }
        | EntryPayload::Resource { fetch_start, .. } => Ok(Value::number(fetch_start)),
        _ => agent.type_error("expected a timing entry receiver"),
    }
}

fn timing_response_start(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation { response_start, .. }
        | EntryPayload::Resource { response_start, .. } => Ok(Value::number(response_start)),
        _ => agent.type_error("expected a timing entry receiver"),
    }
}

fn timing_response_end(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation { response_end, .. }
        | EntryPayload::Resource { response_end, .. } => Ok(Value::number(response_end)),
        _ => agent.type_error("expected a timing entry receiver"),
    }
}

fn nav_dom_interactive(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation {
            dom_interactive, ..
        } => Ok(Value::number(dom_interactive)),
        _ => agent.type_error("expected a PerformanceNavigationTiming receiver"),
    }
}

fn nav_dcl_start(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation {
            dom_content_loaded_start,
            ..
        } => Ok(Value::number(dom_content_loaded_start)),
        _ => agent.type_error("expected a PerformanceNavigationTiming receiver"),
    }
}

fn nav_dcl_end(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation {
            dom_content_loaded_end,
            ..
        } => Ok(Value::number(dom_content_loaded_end)),
        _ => agent.type_error("expected a PerformanceNavigationTiming receiver"),
    }
}

fn nav_load_event_start(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation {
            load_event_start, ..
        } => Ok(Value::number(load_event_start)),
        _ => agent.type_error("expected a PerformanceNavigationTiming receiver"),
    }
}

fn nav_load_event_end(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Navigation { load_event_end, .. } => Ok(Value::number(load_event_end)),
        _ => agent.type_error("expected a PerformanceNavigationTiming receiver"),
    }
}

fn res_initiator_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match &data.payload {
        EntryPayload::Resource { initiator_type, .. } => {
            Ok(Value::string(agent.heap.intern_str(initiator_type)?))
        }
        _ => agent.type_error("expected a PerformanceResourceTiming receiver"),
    }
}

fn res_next_hop_protocol(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match &data.payload {
        EntryPayload::Resource {
            next_hop_protocol, ..
        } => Ok(Value::string(agent.heap.intern_str(next_hop_protocol)?)),
        _ => agent.type_error("expected a PerformanceResourceTiming receiver"),
    }
}

fn res_transfer_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Resource { transfer_size, .. } => Ok(Value::number(transfer_size as f64)),
        _ => agent.type_error("expected a PerformanceResourceTiming receiver"),
    }
}

fn res_encoded_body_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Resource {
            encoded_body_size, ..
        } => Ok(Value::number(encoded_body_size as f64)),
        _ => agent.type_error("expected a PerformanceResourceTiming receiver"),
    }
}

fn res_decoded_body_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    match data.payload {
        EntryPayload::Resource {
            decoded_body_size, ..
        } => Ok(Value::number(decoded_body_size as f64)),
        _ => agent.type_error("expected a PerformanceResourceTiming receiver"),
    }
}

fn entry_to_json(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = entry_data(agent, this)?;
    let obj = agent.new_object()?;
    set_str_prop(agent, obj, "name", &data.name)?;
    set_str_prop(agent, obj, "entryType", data.entry_type)?;
    set_num_prop(agent, obj, "startTime", data.start_time)?;
    set_num_prop(agent, obj, "duration", data.duration)?;
    match &data.payload {
        EntryPayload::Mark { detail } | EntryPayload::Measure { detail } => {
            let k = agent.heap.key("detail")?;
            agent.create_data_property_or_throw(obj, k, *detail)?;
        }
        EntryPayload::Navigation {
            nav_type,
            redirect_count,
            fetch_start,
            response_start,
            response_end,
            dom_interactive,
            dom_content_loaded_start,
            dom_content_loaded_end,
            load_event_start,
            load_event_end,
        } => {
            set_str_prop(agent, obj, "type", nav_type)?;
            set_num_prop(agent, obj, "redirectCount", f64::from(*redirect_count))?;
            set_num_prop(agent, obj, "fetchStart", *fetch_start)?;
            set_num_prop(agent, obj, "responseStart", *response_start)?;
            set_num_prop(agent, obj, "responseEnd", *response_end)?;
            set_num_prop(agent, obj, "domInteractive", *dom_interactive)?;
            set_num_prop(
                agent,
                obj,
                "domContentLoadedEventStart",
                *dom_content_loaded_start,
            )?;
            set_num_prop(
                agent,
                obj,
                "domContentLoadedEventEnd",
                *dom_content_loaded_end,
            )?;
            set_num_prop(agent, obj, "loadEventStart", *load_event_start)?;
            set_num_prop(agent, obj, "loadEventEnd", *load_event_end)?;
        }
        EntryPayload::Resource {
            initiator_type,
            next_hop_protocol,
            fetch_start,
            response_start,
            response_end,
            transfer_size,
            encoded_body_size,
            decoded_body_size,
        } => {
            set_str_prop(agent, obj, "initiatorType", initiator_type)?;
            set_str_prop(agent, obj, "nextHopProtocol", next_hop_protocol)?;
            set_num_prop(agent, obj, "fetchStart", *fetch_start)?;
            set_num_prop(agent, obj, "responseStart", *response_start)?;
            set_num_prop(agent, obj, "responseEnd", *response_end)?;
            set_num_prop(agent, obj, "transferSize", *transfer_size as f64)?;
            set_num_prop(agent, obj, "encodedBodySize", *encoded_body_size as f64)?;
            set_num_prop(agent, obj, "decodedBodySize", *decoded_body_size as f64)?;
        }
    }
    Ok(Value::object(obj))
}

// ---------------------------------------------------------------------------
// PerformanceObserver & PerformanceObserverEntryList
// ---------------------------------------------------------------------------

fn construct_perf_observer(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("PerformanceObserver requires new");
    };
    let callback = required_arg(agent, args, 0)?;
    if !agent.is_callable(callback) {
        return agent.type_error("PerformanceObserver callback must be callable");
    }
    let id = with_page(agent, |agent, page| {
        if page.performance.perf_observers.borrow().len() >= MAX_PERF_OBSERVERS {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "maximum PerformanceObserver limit reached",
            )?));
        }
        let id = page.performance.next_observer_id.get();
        page.performance.next_observer_id.set(id.saturating_add(1));
        Ok(id)
    })?;
    let proto = agent.host_prototype_from_new_target(PERFORMANCE_OBSERVER, new_target)?;
    let obj_id = agent.new_host_state(PERFORMANCE_OBSERVER, proto, PerfObserverHandle { id }, 0)?;
    let obj = Value::object(obj_id);
    agent.root(callback)?;

    with_page(agent, |_, page| {
        page.performance.perf_observers.borrow_mut().push((
            id,
            PerfObserverRecord {
                observer_obj: obj,
                observer_root: None,
                callback,
                active: false,
                entry_types: Vec::new(),
                pending: VecDeque::new(),
            },
        ));
        Ok(())
    })?;

    Ok(obj)
}

fn perf_observer_id(agent: &mut Agent, this: Value) -> JsResult<u64> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a PerformanceObserver receiver");
    };
    match agent.host_state::<PerfObserverHandle>(obj, PERFORMANCE_OBSERVER) {
        Some(h) => Ok(h.id),
        None => agent.type_error("expected a PerformanceObserver receiver"),
    }
}

fn perf_observer_observe(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let id = perf_observer_id(agent, this)?;
    let opts_val = required_arg(agent, args, 0)?;
    let Some(opts_obj) = opts_val.as_object() else {
        return agent.type_error("PerformanceObserverInit must be an object");
    };
    let entry_types_k = agent.heap.key("entryTypes")?;
    let type_k = agent.heap.key("type")?;
    let buffered_k = agent.heap.key("buffered")?;

    let entry_types_val = agent.get(opts_obj, entry_types_k)?;
    let type_val = agent.get(opts_obj, type_k)?;
    let buffered_val = agent.get(opts_obj, buffered_k)?;

    let has_entry_types = entry_types_val != Value::UNDEFINED;
    let has_type = type_val != Value::UNDEFINED;

    if has_entry_types && has_type {
        return agent.type_error("cannot specify both 'entryTypes' and 'type'");
    }
    if !has_entry_types && !has_type {
        return agent.type_error("must specify either 'entryTypes' or 'type'");
    }

    let mut types = Vec::new();
    let mut buffered = false;

    if has_entry_types {
        if buffered_val != Value::UNDEFINED && agent.to_boolean(buffered_val) {
            return agent.type_error("'buffered' cannot be used with 'entryTypes'");
        }
        agent.iterate_values(entry_types_val, |agent, v| {
            let s = to_lossy(agent, v)?;
            if SUPPORTED_ENTRY_TYPES.contains(&s.as_str()) && !types.contains(&s) {
                types.push(s);
            }
            Ok(true)
        })?;
        if types.is_empty() {
            return Ok(Value::UNDEFINED);
        }
    } else {
        let ty = to_lossy(agent, type_val)?;
        buffered = buffered_val != Value::UNDEFINED && agent.to_boolean(buffered_val);
        if !SUPPORTED_ENTRY_TYPES.contains(&ty.as_str()) {
            return Ok(Value::UNDEFINED);
        }
        types.push(ty);
    }

    let buffered_entries = if buffered {
        collect_all_entries(agent, types.first().map(String::as_str), None)?
    } else {
        Vec::new()
    };

    with_page(agent, |agent, page| {
        let mut should_notify = false;
        let obs_root = agent.root(this)?;
        let old_root;
        {
            let mut observers = page.performance.perf_observers.borrow_mut();
            if let Some((_, rec)) = observers.iter_mut().find(|(oid, _)| *oid == id) {
                old_root = rec.observer_root.replace(obs_root);
                rec.active = true;
                if has_entry_types {
                    rec.entry_types = types;
                } else {
                    for ty in types {
                        if !rec.entry_types.contains(&ty) {
                            rec.entry_types.push(ty);
                        }
                    }
                }
                for entry in buffered_entries {
                    if rec.pending.len() >= MAX_OBSERVER_QUEUE {
                        rec.pending.pop_front();
                    }
                    rec.pending.push_back(entry);
                    should_notify = true;
                }
            } else {
                old_root = Some(obs_root);
            }
        }
        if let Some(root) = old_root {
            agent.unroot(root);
        }
        if should_notify && !page.performance.perf_notify_queued.get() {
            page.performance.perf_notify_queued.set(true);
            agent.enqueue_microtask(
                Value::object(page.performance.perf_notify_fn),
                Value::UNDEFINED,
            )?;
        }
        Ok(Value::UNDEFINED)
    })
}

fn perf_observer_disconnect(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = perf_observer_id(agent, this)?;
    let old_root = with_page(agent, |_, page| {
        let mut observers = page.performance.perf_observers.borrow_mut();
        if let Some((_, rec)) = observers.iter_mut().find(|(oid, _)| *oid == id) {
            rec.active = false;
            rec.entry_types.clear();
            rec.pending.clear();
            return Ok(rec.observer_root.take());
        }
        Ok(None)
    })?;
    if let Some(root) = old_root {
        agent.unroot(root);
    }
    Ok(Value::UNDEFINED)
}

fn perf_observer_take_records(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = perf_observer_id(agent, this)?;
    let taken = with_page(agent, |_, page| {
        let mut observers = page.performance.perf_observers.borrow_mut();
        if let Some((_, rec)) = observers.iter_mut().find(|(oid, _)| *oid == id) {
            let drained: Vec<Rc<PerfEntryData>> = rec.pending.drain(..).collect();
            return Ok(drained);
        }
        Ok(Vec::new())
    })?;
    entries_to_js_array(agent, &taken)
}

fn perf_observer_supported_entry_types(
    agent: &mut Agent,
    _: Value,
    _: &[Value],
) -> JsResult<Value> {
    let arr = agent.new_array()?;
    for (idx, ty) in SUPPORTED_ENTRY_TYPES.iter().enumerate() {
        let s = Value::string(agent.heap.intern_str(ty)?);
        let k = agent.heap.key(&idx.to_string())?;
        agent.create_data_property_or_throw(arr, k, s)?;
    }
    agent.set_integrity_level(arr, IntegrityLevel::Frozen)?;
    Ok(Value::object(arr))
}

fn queue_entry_for_observers(
    agent: &mut Agent,
    page: &super::Page,
    entry: Rc<PerfEntryData>,
) -> JsResult<()> {
    let mut should_notify = false;
    {
        let mut observers = page.performance.perf_observers.borrow_mut();
        for (_, rec) in observers.iter_mut() {
            if !rec.active {
                continue;
            }
            if rec.entry_types.iter().any(|t| t == entry.entry_type) {
                if rec.pending.len() >= MAX_OBSERVER_QUEUE {
                    rec.pending.pop_front();
                }
                rec.pending.push_back(Rc::clone(&entry));
                should_notify = true;
            }
        }
    }
    if should_notify && !page.performance.perf_notify_queued.get() {
        page.performance.perf_notify_queued.set(true);
        agent.enqueue_microtask(
            Value::object(page.performance.perf_notify_fn),
            Value::UNDEFINED,
        )?;
    }
    Ok(())
}

fn notify_perf_observers(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let batch: Vec<(Value, Value, Vec<Rc<PerfEntryData>>)> = with_page(agent, |_, page| {
        page.performance.perf_notify_queued.set(false);
        let mut observers = page.performance.perf_observers.borrow_mut();
        let mut out = Vec::new();
        for (_, rec) in observers.iter_mut() {
            if rec.active && !rec.pending.is_empty() {
                let entries: Vec<Rc<PerfEntryData>> = rec.pending.drain(..).collect();
                out.push((rec.callback, rec.observer_obj, entries));
            }
        }
        Ok(out)
    })?;

    for (callback, observer_obj, entries) in batch {
        let proto = prototype(agent, PERFORMANCE_OBSERVER_ENTRY_LIST)?;
        let list_obj = agent.new_host_state(
            PERFORMANCE_OBSERVER_ENTRY_LIST,
            proto,
            EntryListHandle { entries },
            0,
        )?;
        let _ = agent.call(
            callback,
            observer_obj,
            &[Value::object(list_obj), observer_obj],
        );
    }
    Ok(Value::UNDEFINED)
}

fn entry_list_state(agent: &mut Agent, this: Value) -> JsResult<Rc<EntryListHandle>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a PerformanceObserverEntryList receiver");
    };
    match agent.host_state::<EntryListHandle>(obj, PERFORMANCE_OBSERVER_ENTRY_LIST) {
        Some(h) => Ok(h),
        None => agent.type_error("expected a PerformanceObserverEntryList receiver"),
    }
}

fn entry_list_get_entries(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let list = entry_list_state(agent, this)?;
    entries_to_js_array(agent, &list.entries)
}

fn entry_list_get_entries_by_type(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let list = entry_list_state(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    let ty = to_lossy(agent, arg0)?;
    let filtered: Vec<Rc<PerfEntryData>> = list
        .entries
        .iter()
        .filter(|e| e.entry_type == ty)
        .cloned()
        .collect();
    entries_to_js_array(agent, &filtered)
}

fn entry_list_get_entries_by_name(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let list = entry_list_state(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    let name = to_lossy(agent, arg0)?;
    let ty = match args.get(1).copied() {
        Some(v) if v != Value::UNDEFINED => Some(to_lossy(agent, v)?),
        _ => None,
    };
    let filtered: Vec<Rc<PerfEntryData>> = list
        .entries
        .iter()
        .filter(|e| e.name == name && ty.as_deref().is_none_or(|t| e.entry_type == t))
        .cloned()
        .collect();
    entries_to_js_array(agent, &filtered)
}

// ---------------------------------------------------------------------------
// ReportingObserver & Report
// ---------------------------------------------------------------------------

fn construct_reporting_observer(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("ReportingObserver requires new");
    };
    let callback = required_arg(agent, args, 0)?;
    if !agent.is_callable(callback) {
        return agent.type_error("ReportingObserver callback must be callable");
    }
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let mut types = None;
    let mut buffered = false;
    if !options.is_nullish() {
        let Some(opts_obj) = options.as_object() else {
            return agent.type_error("ReportingObserverOptions must be an object");
        };
        let types_k = agent.heap.key("types")?;
        let types_val = agent.get(opts_obj, types_k)?;
        if !types_val.is_nullish() {
            let mut list = Vec::new();
            agent.iterate_values(types_val, |agent, v| {
                list.push(to_lossy(agent, v)?);
                Ok(true)
            })?;
            types = Some(list);
        }
        let buffered_k = agent.heap.key("buffered")?;
        let buffered_val = agent.get(opts_obj, buffered_k)?;
        if buffered_val != Value::UNDEFINED {
            buffered = agent.to_boolean(buffered_val);
        }
    }

    let id = with_page(agent, |agent, page| {
        if page.performance.reporting_observers.borrow().len() >= MAX_REPORTING_OBSERVERS {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "maximum ReportingObserver limit reached",
            )?));
        }
        let id = page.performance.next_observer_id.get();
        page.performance.next_observer_id.set(id.saturating_add(1));
        Ok(id)
    })?;

    let proto = agent.host_prototype_from_new_target(REPORTING_OBSERVER, new_target)?;
    let obj_id =
        agent.new_host_state(REPORTING_OBSERVER, proto, ReportingObserverHandle { id }, 0)?;
    let obj = Value::object(obj_id);
    agent.root(callback)?;

    with_page(agent, |_, page| {
        page.performance.reporting_observers.borrow_mut().push((
            id,
            ReportingObserverRecord {
                observer_obj: obj,
                observer_root: None,
                callback,
                active: false,
                types,
                buffered,
                pending: VecDeque::new(),
            },
        ));
        Ok(())
    })?;

    Ok(obj)
}

fn reporting_observer_id(agent: &mut Agent, this: Value) -> JsResult<u64> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a ReportingObserver receiver");
    };
    match agent.host_state::<ReportingObserverHandle>(obj, REPORTING_OBSERVER) {
        Some(h) => Ok(h.id),
        None => agent.type_error("expected a ReportingObserver receiver"),
    }
}

fn reporting_observer_observe(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = reporting_observer_id(agent, this)?;
    with_page(agent, |agent, page| {
        let obs_root = agent.root(this)?;
        let old_root;
        let mut should_notify = false;
        let buffered_reports: Vec<Rc<ReportData>> =
            page.performance.reports.borrow().iter().cloned().collect();
        {
            let mut observers = page.performance.reporting_observers.borrow_mut();
            if let Some((_, rec)) = observers.iter_mut().find(|(oid, _)| *oid == id) {
                old_root = rec.observer_root.replace(obs_root);
                rec.active = true;
                if rec.buffered {
                    for report in buffered_reports {
                        let matches = match &rec.types {
                            None => true,
                            Some(types) => types.iter().any(|t| t == &report.report_type),
                        };
                        if matches {
                            if rec.pending.len() >= MAX_OBSERVER_QUEUE {
                                rec.pending.pop_front();
                            }
                            rec.pending.push_back(report);
                            should_notify = true;
                        }
                    }
                }
            } else {
                old_root = Some(obs_root);
            }
        }
        if let Some(root) = old_root {
            agent.unroot(root);
        }
        if should_notify && !page.performance.report_notify_queued.get() {
            page.performance.report_notify_queued.set(true);
            agent.enqueue_microtask(
                Value::object(page.performance.report_notify_fn),
                Value::UNDEFINED,
            )?;
        }
        Ok(Value::UNDEFINED)
    })
}

fn reporting_observer_disconnect(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = reporting_observer_id(agent, this)?;
    let old_root = with_page(agent, |_, page| {
        let mut observers = page.performance.reporting_observers.borrow_mut();
        if let Some((_, rec)) = observers.iter_mut().find(|(oid, _)| *oid == id) {
            rec.active = false;
            rec.pending.clear();
            return Ok(rec.observer_root.take());
        }
        Ok(None)
    })?;
    if let Some(root) = old_root {
        agent.unroot(root);
    }
    Ok(Value::UNDEFINED)
}

fn reporting_observer_take_records(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = reporting_observer_id(agent, this)?;
    let taken = with_page(agent, |_, page| {
        let mut observers = page.performance.reporting_observers.borrow_mut();
        if let Some((_, rec)) = observers.iter_mut().find(|(oid, _)| *oid == id) {
            let drained: Vec<Rc<ReportData>> = rec.pending.drain(..).collect();
            return Ok(drained);
        }
        Ok(Vec::new())
    })?;
    reports_to_js_array(agent, &taken)
}

fn notify_reporting_observers(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let batch: Vec<(Value, Value, Vec<Rc<ReportData>>)> = with_page(agent, |_, page| {
        page.performance.report_notify_queued.set(false);
        let mut observers = page.performance.reporting_observers.borrow_mut();
        let mut out = Vec::new();
        for (_, rec) in observers.iter_mut() {
            if rec.active && !rec.pending.is_empty() {
                let reports: Vec<Rc<ReportData>> = rec.pending.drain(..).collect();
                out.push((rec.callback, rec.observer_obj, reports));
            }
        }
        Ok(out)
    })?;

    for (callback, observer_obj, reports) in batch {
        let arr = reports_to_js_array(agent, &reports)?;
        let _ = agent.call(callback, observer_obj, &[arr, observer_obj]);
    }
    Ok(Value::UNDEFINED)
}

struct ReportHolder(Rc<ReportData>);

fn reports_to_js_array(agent: &mut Agent, reports: &[Rc<ReportData>]) -> JsResult<Value> {
    let arr = agent.new_array()?;
    for (idx, report) in reports.iter().enumerate() {
        let proto = prototype(agent, REPORT)?;
        let obj = agent.new_host_state(REPORT, proto, ReportHolder(Rc::clone(report)), 0)?;
        let k = agent.heap.key(&idx.to_string())?;
        agent.create_data_property_or_throw(arr, k, Value::object(obj))?;
    }
    Ok(Value::object(arr))
}

fn report_state(agent: &mut Agent, this: Value) -> JsResult<Rc<ReportData>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a Report receiver");
    };
    match agent.host_state::<ReportHolder>(obj, REPORT) {
        Some(r) => Ok(Rc::clone(&r.0)),
        None => agent.type_error("expected a Report receiver"),
    }
}

fn report_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = report_state(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(&r.report_type)?))
}

fn report_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = report_state(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(&r.url)?))
}

fn report_body(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = report_state(agent, this)?;
    let obj = agent.new_object()?;
    set_str_prop(agent, obj, "message", &r.message)?;
    Ok(Value::object(obj))
}

fn report_to_json(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = report_state(agent, this)?;
    let obj = agent.new_object()?;
    set_str_prop(agent, obj, "type", &r.report_type)?;
    set_str_prop(agent, obj, "url", &r.url)?;
    let body = agent.new_object()?;
    set_str_prop(agent, body, "message", &r.message)?;
    let k = agent.heap.key("body")?;
    agent.create_data_property_or_throw(obj, k, Value::object(body))?;
    Ok(Value::object(obj))
}

// ---------------------------------------------------------------------------
// Small property / string helpers
// ---------------------------------------------------------------------------

fn set_str_prop(agent: &mut Agent, obj: ObjectId, name: &str, value: &str) -> JsResult<()> {
    let k = agent.heap.key(name)?;
    let v = Value::string(agent.heap.intern_str(value)?);
    agent.create_data_property_or_throw(obj, k, v)
}

fn set_num_prop(agent: &mut Agent, obj: ObjectId, name: &str, value: f64) -> JsResult<()> {
    let k = agent.heap.key(name)?;
    agent.create_data_property_or_throw(obj, k, Value::number(value))
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}

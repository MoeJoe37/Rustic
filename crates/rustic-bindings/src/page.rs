//! The document host and the first live DOM bindings for page scripts.

use std::any::Any;
use std::cell::{Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::fmt::Debug;
use std::rc::Rc;

use rustic_dom::{Document, DocumentFormat, DocumentId, DomError, Node, NodeId, NodeKind};
use rustic_js::runtime::{
    Abrupt, Agent, ExecutionHost, JsResult, NativeFn, ObjectId, OutOfMemory, PropertyDescriptor,
    PropertyKey, Roots, Value,
};

use crate::heap::WrapperKind;
use crate::{DomGcError, DomHeap, dom_exception};

pub use rustic_net::csp::Verdict as WasmCompilationPolicy;

mod abort;
mod activation;
mod animations;
mod attributes;
mod blob;
mod blob_url;
mod browser_compat;
mod cache_api;
mod canvas;
mod character_data;
mod collections;
mod computed_style;
mod creation;
mod cssom;
mod custom_elements;
mod devices;
mod documents;
mod dom_parsing;
mod dom_rect;
mod drag_drop;
mod editing;
mod elements;
mod embedded;
mod encoding;
mod events;
mod fetch;
mod file_reader;
mod filesystem;
mod fonts;
mod fullscreen;
mod html_collections;
mod indexeddb;
mod inline_style;
mod media;
mod media_element;
mod media_queries;
mod messaging;
mod mixins;
mod modern_web;
mod mutation_observer;
mod navigation;
mod node_tree;
mod performance;
mod pointer_touch;
mod popups;
mod printing;
mod privacy;
mod range_content;
mod ranges;
mod resize_observer;
mod scrolling;
mod selection;
mod selectors;
mod service_worker;
mod shadow;
mod slots;
mod streams;
mod structured_clone;
mod token_list;
mod traversal;
mod url;
mod view_transitions;
mod wasm;
mod web_storage;
mod webcompat;
mod webgl;
mod webgpu;
mod websocket;
mod window;
mod workers;

pub use activation::{
    TRANSIENT_ACTIVATION, consume as consume_user_activation,
    has_transient as has_transient_activation,
};
pub use devices::{
    AppBadgeState, HardwareApiPolicy, MAX_SENSOR_FREQUENCY_HZ, MockGamepad, MockGamepadButton,
    MockGeolocationPosition, NotificationPermission, ShareRecord, app_badge, enqueue_launch_params,
    last_sensor_frequency, last_shared, set_clipboard_permission, set_geolocation_permission,
    set_hardware_api_policy, set_install_prompt_outcome, set_mock_gamepads,
    set_mock_geolocation_position, set_mock_sensor_reading, set_notification_permission,
    set_sensor_permission, set_speech_recognition_permission, set_window_controls_overlay,
};
pub use events::LifecycleEvent;
pub use events::{
    AccessibleControls, ControlSnapshot, FormSubmission, FormSubmissions, SUBMISSION_CAPACITY,
};
pub use events::{AssistiveAction, Composition, HandlerPolicy, InputEvent, KeyInput, Modifiers};
pub use events::{
    CONSOLE_CAPACITY, CONSOLE_MESSAGE_BYTES, ConsoleLevel, ConsoleLog, ConsoleMessage,
};
pub use fetch::{
    AsyncFetchId, AsyncFetchPoll, DetachedBodyReader, FetchHost, NetworkFailure, ScriptBodyReader,
    ScriptRequest, ScriptResponse, read_script_body,
};
pub use filesystem::{attach_opfs, set_opfs_limits};
pub use fonts::ScriptFontFace;
pub use performance::{ResourceTimingInit, queue_report, record_resource_timing};
pub use popups::{POPUP_CAPACITY, PopupRequest};
pub use privacy::{PrivacySettings, derive_site_farble_seed, farble_rgba};
/// The wake-up a host gives helper compilations ([`attach_compilation_signal`]).
pub use rustic_net::Signal as CompilationSignal;
pub use service_worker::intercept_service_worker_fetch;
pub use web_storage::{QuotaExceeded, StorageHost, StorageKind};
pub use websocket::{ScriptWebSocket, WebSocketHost};
pub use window::{NativeTask, TimerHandler, WindowScheduler};
pub use workers::{
    WorkerLimits, live_worker_count, pump_workers, pump_workers_with_time, set_worker_limits,
    terminate_all_workers,
};

/// A rendered layout read could not produce a result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutReadError {
    /// The current turn has spent its layout flush budget.
    Limit,
    /// The host could not compute a bounded layout snapshot.
    Unavailable,
}

/// The box sizes a ResizeObserver reports, in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoxSizes {
    /// Content-box width and height.
    pub content: [f64; 2],
    /// Border-box width and height.
    pub border: [f64; 2],
    /// Left and top padding: the content box's offset in the padding box.
    pub padding: [f64; 2],
}

/// Rounded integer box metrics for `offset*`, `client*`, and `scrollWidth`/`scrollHeight`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ElementMetrics {
    /// `[offsetLeft, offsetTop, offsetWidth, offsetHeight]` in CSS pixels.
    pub offset: [i32; 4],
    /// `[clientLeft, clientTop, clientWidth, clientHeight]` in CSS pixels.
    pub client: [i32; 4],
    /// `[scrollWidth, scrollHeight]` in CSS pixels.
    pub scroll: [i32; 2],
}

/// What the host's last image load knows about an `img` element's current
/// request (HTML §4.8.4.1): the URL source selection chose, and the
/// density-corrected natural size when the image decoded (`None` when it
/// is broken).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageState {
    /// The selected source's absolute URL (`currentSrc`).
    pub current_src: String,
    /// Natural width and height in CSS pixels, when the image decoded.
    pub natural_size: Option<[f64; 2]>,
}

/// The serialized CSSOM values of one element.
#[derive(Clone, Debug, Default)]
pub struct ComputedStyleRecord {
    /// Supported CSS longhands in canonical property-name order.
    pub longhands: Vec<(&'static str, String)>,
    /// Computed custom properties in name order (case-sensitive).
    pub custom_properties: Vec<(String, String)>,
}

type RecordBuilder = Box<dyn Fn() -> ComputedStyleRecord>;

struct LazyRecord {
    record: std::cell::OnceCell<ComputedStyleRecord>,
    build: Option<RecordBuilder>,
}

/// CSSOM longhand and custom-property values at one layout revision.
///
/// No JavaScript object owns this record: a held CSSStyleDeclaration reads it
/// through the shared revision-keyed layout cache on each access. The host
/// usually makes it [lazy](Self::lazy), so a layout flush caused by a
/// geometry read serializes nothing, and the first declaration read builds
/// the element's record once; clones share it (TD-148).
#[derive(Clone)]
pub struct ComputedStyleSnapshot {
    inner: Rc<LazyRecord>,
}

impl Default for ComputedStyleSnapshot {
    fn default() -> Self {
        Self::new(ComputedStyleRecord::default())
    }
}

impl Debug for ComputedStyleSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputedStyleSnapshot")
            .field("built", &self.inner.record.get().is_some())
            .finish()
    }
}

impl ComputedStyleSnapshot {
    /// A snapshot of values already serialized.
    pub fn new(record: ComputedStyleRecord) -> Self {
        Self {
            inner: Rc::new(LazyRecord {
                record: std::cell::OnceCell::from(record),
                build: None,
            }),
        }
    }

    /// A snapshot whose values `build` serializes on first read.
    pub fn lazy(build: impl Fn() -> ComputedStyleRecord + 'static) -> Self {
        Self {
            inner: Rc::new(LazyRecord {
                record: std::cell::OnceCell::new(),
                build: Some(Box::new(build)),
            }),
        }
    }

    /// The serialized values, built now if this is the first read.
    pub fn record(&self) -> &ComputedStyleRecord {
        self.inner.record.get_or_init(|| {
            self.inner
                .build
                .as_ref()
                .map_or_else(ComputedStyleRecord::default, |build| build())
        })
    }

    /// Whether the values have been serialized yet.
    pub fn is_built(&self) -> bool {
        self.inner.record.get().is_some()
    }

    fn get(&self, name: &str) -> Option<&str> {
        if name.starts_with("--") {
            return self
                .record()
                .custom_properties
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str());
        }
        self.get_longhand(rustic_css::PropertyId::from_name(name)?)
    }

    fn get_longhand(&self, property: rustic_css::PropertyId) -> Option<&str> {
        self.record()
            .longhands
            .iter()
            .find(|(key, _)| *key == property.name())
            .map(|(_, value)| value.as_str())
    }

    fn name_at(&self, index: usize) -> Option<&str> {
        let record = self.record();
        record
            .longhands
            .get(index)
            .map(|(name, _)| *name)
            .or_else(|| {
                index
                    .checked_sub(record.longhands.len())
                    .and_then(|offset| record.custom_properties.get(offset))
                    .map(|(name, _)| name.as_str())
            })
    }

    fn len(&self) -> usize {
        let record = self.record();
        record.longhands.len() + record.custom_properties.len()
    }
}

/// Shared access to the real document rendered by the host.
pub trait PageTree: Debug {
    /// Borrow the document for reading.
    fn read(&self) -> Option<Ref<'_, Document>>;
    /// Borrow the document for a checked edit or collection.
    fn write(&self) -> Option<RefMut<'_, Document>>;
    /// Whether ID and class selectors use HTML quirks matching.
    fn quirks_mode(&self) -> bool {
        false
    }
    /// The canonical name of the decoder used for the main document.
    fn encoding_name(&self) -> &'static str {
        "UTF-8"
    }
    /// Nodes retained by the host independently of their JavaScript wrappers.
    fn retained_nodes(&self) -> Result<Vec<NodeId>, OutOfMemory> {
        Ok(Vec::new())
    }
    /// The classic script currently executing, if any.
    fn current_script(&self) -> Option<NodeId> {
        None
    }
    /// The untransformed rounded border-fragment width in CSS pixels.
    fn offset_width(&self, _node: NodeId) -> Result<i32, LayoutReadError> {
        Ok(0)
    }
    /// Rounded integer layout metrics for `offset*`, `client*`, and `scroll*`.
    fn element_metrics(&self, _node: NodeId) -> Result<ElementMetrics, LayoutReadError> {
        Ok(ElementMetrics::default())
    }
    /// Topmost element at viewport coordinates `(x, y)` CSS pixels (`elementFromPoint`).
    fn element_from_point(&self, _x: f64, _y: f64) -> Result<Option<NodeId>, LayoutReadError> {
        Ok(None)
    }
    /// Elements in reverse paint order at viewport coordinates `(x, y)` (`elementsFromPoint`).
    fn elements_from_point(&self, _x: f64, _y: f64) -> Result<Vec<NodeId>, LayoutReadError> {
        Ok(Vec::new())
    }
    /// The transformed border-fragment bounds as `[x, y, width, height]`.
    fn client_rect(&self, _node: NodeId) -> Result<[f64; 4], LayoutReadError> {
        Ok([0.0; 4])
    }
    /// Compute the supported CSS properties from the same layout inputs as geometry.
    fn computed_style(&self, _node: NodeId) -> Result<ComputedStyleSnapshot, LayoutReadError> {
        Err(LayoutReadError::Unavailable)
    }
    /// The scroll position of an element, or of the viewport for `None`
    /// (ADR 0064).
    fn scroll_position(&self, _node: Option<NodeId>) -> (f64, f64) {
        (0.0, 0.0)
    }
    /// Scroll an element (or the viewport for `None`) to a position,
    /// clamped to its range; whether the position changed.
    fn scroll_to(&self, _node: Option<NodeId>, _x: f64, _y: f64) -> Result<bool, LayoutReadError> {
        Ok(false)
    }
    /// The element's untransformed box sizes, or `None` without a layout box.
    fn box_sizes(&self, _node: NodeId) -> Result<Option<BoxSizes>, LayoutReadError> {
        Ok(None)
    }
    /// The state of an `img` element's current request after the host's
    /// last image load, or `None` when it has not requested an image.
    fn image_state(&self, _node: NodeId) -> Result<Option<ImageState>, LayoutReadError> {
        Ok(None)
    }
    /// Whether a subtree may move out of the main document, within the turn budget.
    fn allows_adoption_from_main(&self, _agent: &mut Agent, _node: NodeId) -> JsResult<bool> {
        Ok(true)
    }
    /// The document's animation controller, shared with the renderer. A
    /// tree without one gets a private controller.
    fn animations(&self) -> Option<Rc<RefCell<rustic_style::AnimationController>>> {
        None
    }
    /// Animated values may have changed without a DOM mutation, so cached
    /// layout reads are stale.
    fn animations_changed(&self) {}
    /// The media features that `matchMedia()` queries evaluate against:
    /// the layout viewport, resolution and media type the renderer uses.
    fn media_environment(&self) -> rustic_css::MediaEnvironment {
        rustic_css::MediaEnvironment::default()
    }
}

#[derive(Debug)]
struct AuxiliaryDocument {
    tree: RefCell<Document>,
    quirks: bool,
}

#[derive(Debug)]
struct Page {
    tree: Rc<dyn PageTree>,
    main: DocumentId,
    additional: RefCell<HashMap<DocumentId, AuxiliaryDocument>>,
    root: Value,
    window: Value,
    scheduler: Option<Rc<dyn WindowScheduler>>,
    events: events::Events,
    rects: ObjectId,
    computed_styles: ObjectId,
    wrappers: RefCell<DomHeap>,
    child_lists: RefCell<HashMap<(ObjectId, collections::ChildKind), ObjectId>>,
    child_index: RefCell<collections::ChildIndex>,
    observers: mutation_observer::Observers,
    slot_signals: slots::Signals,
    custom_elements: custom_elements::Registry,
    resize_observers: resize_observer::ResizeObservers,
    storage: RefCell<Option<Rc<dyn web_storage::StorageHost>>>,
    storage_objects: RefCell<[Option<(Value, rustic_js::runtime::HostRoot)>; 2]>,
    fetch: RefCell<Option<Rc<dyn fetch::FetchHost>>>,
    pending_fetches: fetch::PendingFetches,
    websockets: websocket::Sockets,
    messaging: messaging::Messaging,
    blob_urls: blob_url::BlobUrls,
    wasm_compilation: RefCell<WasmCompilationPolicy>,
    /// Off-agent WebAssembly compilations and the host's wake-up for them.
    wasm_jobs: wasm::Jobs,
    wasm_links: ObjectId,
    wasm_calls: ObjectId,
    wasm_call_depth: std::cell::Cell<u8>,
    fetch_records: ObjectId,
    headers_iterator: ObjectId,
    urls: url::Objects,
    /// `window.navigator` and its `userActivation`.
    navigator: (Value, Value),
    /// (last activation time, sticky activation).
    activation: std::cell::Cell<(Option<std::time::Duration>, bool)>,
    /// The host's current time for this document.
    now: std::cell::Cell<std::time::Duration>,
    /// The top-level traversable is hidden (a background tab or a
    /// minimized window): `document.visibilityState` is `"hidden"`.
    hidden: std::cell::Cell<bool>,
    /// `window.open()` requests for the host.
    popups: popups::Popups,
    /// `scroll` event targets for the next rendering opportunity.
    scrolls: scrolling::PendingScrolls,
    /// Web Animations state.
    animations: animations::Animations,
    /// CSSOM objects.
    cssom: cssom::Cssom,
    view_transitions: view_transitions::ViewTransitions,
    /// `FontFace` and `document.fonts` state.
    fonts: fonts::Fonts,
    /// `NodeIterator`/`TreeWalker` object → slots.
    traversers: ObjectId,
    /// `Range`/`StaticRange` object → slots.
    ranges: ObjectId,
    /// Inline style declaration → its element, and element → declaration.
    inline_styles: ObjectId,
    element_styles: ObjectId,
    /// Script objects owning live ranges and iterators in documents.
    tracked: ranges::Tracked,
    /// Dialog, details and popover state.
    elements: elements::Elements,
    /// Each element's `DOMTokenList`s.
    token_lists: token_list::TokenLists,
    /// The document's selection.
    selection: selection::SelectionState,
    /// Editing hosts, design mode and the undo history.
    editing: editing::Editing,
    /// `MediaQueryList` objects for change reporting.
    media_queries: media_queries::MediaQueries,
    /// Active pointers and element pointer capture state.
    pointer_capture: pointer_touch::PointerCaptureState,
    /// Fullscreen API state and `:fullscreen` hook.
    fullscreen: fullscreen::FullscreenState,
    /// Navigation API (`window.navigation`) state.
    navigation: navigation::NavigationState,
    /// `<canvas>` 2D backing stores and cached contexts.
    canvases: canvas::CanvasRegistry,
    /// Shared persistent/private profile and storage key for IndexedDB, Cache API, and Service Workers.
    profile: RefCell<
        Option<(
            Rc<RefCell<rustic_storage::Profile>>,
            rustic_storage::StorageKey,
        )>,
    >,
    /// IndexedDB binding state.
    indexeddb: indexeddb::IdbState,
    /// Cache API binding state.
    cache_api: cache_api::CacheApiState,
    /// Web Workers and SharedWorkers binding state.
    workers: workers::WorkersState,
    /// Service Workers and StorageManager binding state.
    service_worker: service_worker::ServiceWorkerStateMap,
    /// Per-page privacy, farbling, and `[SecureContext]` state.
    privacy: RefCell<privacy::PrivacyState>,
    /// Per-page Performance Timeline, `PerformanceObserver`, and `ReportingObserver` state.
    performance: performance::PerformanceState,
    /// Per-page OPFS and Storage Buckets state.
    filesystem: filesystem::FilesystemState,
    /// Per-page WebGPU adapter/device/resource state.
    webgpu: webgpu::WebGpuState,
    /// Per-page Web Audio, WebCodecs, Media Capabilities, MSE, and EME state.
    media: media::MediaState,
    /// Per-element `<video>` and `<audio>` (`HTMLMediaElement`) playback state.
    media_elements: media_element::MediaElements,
    /// Per-page Device & App APIs state.
    devices: devices::DevicesState,
    /// Per-page Modern Web / SPA APIs state.
    modern_web: modern_web::ModernWebState,
    /// Host cookie jar access for `document.cookie`.
    cookies: RefCell<Option<Rc<dyn CookieHost>>>,
    /// Broad web compatibility APIs and dynamic script activation state.
    compat: browser_compat::CompatState,
}

impl ExecutionHost for Page {
    fn collect(&self, agent: &mut Agent) -> Result<(), OutOfMemory> {
        let native_nodes = self.tree.retained_nodes()?;
        let mut document = self.tree.write().ok_or(OutOfMemory)?;
        let mut wrappers = self.wrappers.try_borrow_mut().map_err(|_| OutOfMemory)?;
        let mut additional = self.additional.try_borrow_mut().map_err(|_| OutOfMemory)?;
        let mut trees = Vec::new();
        trees
            .try_reserve_exact(additional.len().saturating_add(1))
            .map_err(|_| OutOfMemory)?;
        trees.push(&mut *document);
        for cell in additional.values_mut() {
            trees.push(cell.tree.get_mut());
        }
        // Live ranges and node iterators keep their nodes' trees alive while
        // their script objects live; dead objects' entries go first.
        self.tracked.prune(agent, &mut trees);
        let mut native_nodes = native_nodes;
        for tree in &trees {
            native_nodes
                .try_reserve(tree.live_nodes().count())
                .map_err(|_| OutOfMemory)?;
            native_nodes.extend(tree.live_nodes());
        }
        wrappers
            .collect_documents_with_nodes(agent, &mut trees, Roots::default(), &native_nodes)
            .map_err(|_| OutOfMemory)?;
        additional.retain(|&id, _| wrappers.has_document(id));
        self.child_lists
            .try_borrow_mut()
            .map_err(|_| OutOfMemory)?
            .retain(|(object, _), _| {
                wrappers
                    .identity(agent, *object, WrapperKind::Node)
                    .is_some()
            });
        self.child_index
            .try_borrow_mut()
            .map_err(|_| OutOfMemory)?
            .discard_collected(|id| {
                if id.document() == self.main {
                    document.node(id).is_ok()
                } else {
                    additional
                        .get_mut(&id.document())
                        .is_some_and(|cell| cell.tree.get_mut().node(id).is_ok())
                }
            });
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Page {
    fn write_adoption_source<T>(
        &self,
        agent: &mut Agent,
        node: NodeId,
        operation: impl FnOnce(&mut Agent, &mut Document) -> JsResult<T>,
    ) -> JsResult<T> {
        let id = node.document();
        if id == self.main && !self.tree.allows_adoption_from_main(agent, node)? {
            return Err(creation::exception(
                agent,
                "NotSupportedError",
                "cannot adopt a subtree retained by the parser or a pending script",
            ));
        }
        self.write(agent, id, operation)
    }

    fn read<T>(
        &self,
        agent: &mut Agent,
        id: DocumentId,
        operation: impl FnOnce(&mut Agent, &Document) -> JsResult<T>,
    ) -> JsResult<T> {
        if id == self.main {
            let Some(document) = self.tree.read() else {
                return agent.type_error("document is busy");
            };
            return operation(agent, &document);
        }
        let Ok(documents) = self.additional.try_borrow() else {
            return agent.type_error("document registry is busy");
        };
        let Some(cell) = documents.get(&id) else {
            return agent.type_error("document is outside this page");
        };
        let Ok(document) = cell.tree.try_borrow() else {
            return agent.type_error("document is busy");
        };
        operation(agent, &document)
    }

    fn write<T>(
        &self,
        agent: &mut Agent,
        id: DocumentId,
        operation: impl FnOnce(&mut Agent, &mut Document) -> JsResult<T>,
    ) -> JsResult<T> {
        if id == self.main {
            let Some(mut document) = self.tree.write() else {
                return agent.type_error("document is busy");
            };
            return operation(agent, &mut document);
        }
        let Ok(documents) = self.additional.try_borrow() else {
            return agent.type_error("document registry is busy");
        };
        let Some(cell) = documents.get(&id) else {
            return agent.type_error("document is outside this page");
        };
        let Ok(mut document) = cell.tree.try_borrow_mut() else {
            return agent.type_error("document is busy");
        };
        operation(agent, &mut document)
    }
}

fn quirks_mode(agent: &mut Agent, node: NodeId) -> JsResult<bool> {
    with_page(agent, |agent, page| {
        if node.document() == page.main {
            return Ok(page.tree.quirks_mode());
        }
        let Ok(documents) = page.additional.try_borrow() else {
            return agent.type_error("document registry is busy");
        };
        Ok(documents
            .get(&node.document())
            .is_some_and(|document| document.quirks))
    })
}

/// Attach joint collection and install the root of a host's document in the
/// running realm. The host installs [`dom_exception`] before this entry point.
pub fn install(agent: &mut Agent, tree: Rc<dyn PageTree>) -> JsResult<()> {
    install_page(agent, tree, None)
}

/// Install the page with Window timers and animation frame callbacks.
pub fn install_with_scheduler(
    agent: &mut Agent,
    tree: Rc<dyn PageTree>,
    scheduler: Rc<dyn WindowScheduler>,
) -> JsResult<()> {
    install_page(agent, tree, Some(scheduler))
}

fn install_page(
    agent: &mut Agent,
    tree: Rc<dyn PageTree>,
    scheduler: Option<Rc<dyn WindowScheduler>>,
) -> JsResult<()> {
    if agent.execution_host().is_some() {
        return agent.type_error("an execution host is already attached");
    }
    let Some(document) = tree.read() else {
        return agent.type_error("document is busy");
    };
    events::install(agent)?;
    dom_rect::install(agent)?;
    computed_style::install(agent)?;
    collections::install(agent)?;
    html_collections::install(agent)?;
    mutation_observer::install(agent)?;
    resize_observer::install(agent)?;
    install_interface(
        agent,
        "Node",
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("nodeType", "get nodeType", node_type),
            ("parentNode", "get parentNode", parent_node),
            ("firstChild", "get firstChild", first_child),
            ("nextSibling", "get nextSibling", next_sibling),
            ("ownerDocument", "get ownerDocument", owner_document),
            ("childNodes", "get childNodes", collections::child_nodes),
        ],
        |agent, prototype| {
            character_data::install_text_content(agent, prototype)?;
            node_tree::install(agent, prototype)?;
            for (name, behavior, length) in [
                ("appendChild", append_child as NativeFn, 1),
                ("insertBefore", insert_before, 2),
                ("removeChild", remove_child, 1),
                ("cloneNode", documents::clone_node, 0),
            ] {
                let key = agent.heap.key(name)?;
                agent.define_method(prototype, key, behavior, name, length)?;
            }
            Ok(())
        },
    )?;
    install_node_constants(agent)?;
    install_interface(
        agent,
        "Document",
        Some("Node"),
        documents::construct_document,
        0,
        &[
            ("documentElement", "get documentElement", document_element),
            (
                "customElementRegistry",
                "get customElementRegistry",
                custom_elements::registry_of,
            ),
            ("defaultView", "get defaultView", window::default_view),
            (
                "implementation",
                "get implementation",
                documents::implementation,
            ),
            ("contentType", "get contentType", documents::content_type),
            ("characterSet", "get characterSet", documents::character_set),
            ("charset", "get charset", documents::character_set),
            (
                "inputEncoding",
                "get inputEncoding",
                documents::character_set,
            ),
            ("doctype", "get doctype", documents::doctype),
            ("readyState", "get readyState", documents::ready_state),
            ("hidden", "get hidden", documents::hidden),
            (
                "visibilityState",
                "get visibilityState",
                documents::visibility_state,
            ),
            (
                "currentScript",
                "get currentScript",
                documents::current_script,
            ),
            (
                "children",
                "get children",
                html_collections::document_children,
            ),
        ],
        |agent, proto| {
            creation::install_factories(agent, proto)?;
            documents::install_methods(agent, proto)?;
            documents::install_body(agent, proto)?;
            selectors::install_parent_node(agent, proto)?;
            selectors::install_non_element_parent(agent, proto)?;
            events::install_handlers(agent, proto, false)?;
            html_collections::install_lookup::<true>(agent, proto)
        },
    )?;
    documents::install(agent)?;
    install_interface(
        agent,
        "Element",
        Some("Node"),
        illegal_constructor,
        0,
        &[
            ("localName", "get localName", local_name),
            ("prefix", "get prefix", creation::prefix),
            ("namespaceURI", "get namespaceURI", creation::namespace_uri),
            ("tagName", "get tagName", creation::tag_name),
            ("shadowRoot", "get shadowRoot", shadow::shadow_root),
            (
                "customElementRegistry",
                "get customElementRegistry",
                custom_elements::registry_of,
            ),
            ("assignedSlot", "get assignedSlot", slots::assigned_slot),
            (
                "children",
                "get children",
                html_collections::element_children,
            ),
        ],
        |agent, proto| {
            attributes::install(agent, proto)?;
            shadow::install_element(agent, proto)?;
            selectors::install_parent_node(agent, proto)?;
            selectors::install_element(agent, proto)?;
            events::define_method(
                agent,
                proto,
                "getBoundingClientRect",
                bounding_client_rect,
                0,
            )?;
            scrolling::install_element(agent, proto)?;
            html_collections::install_lookup::<false>(agent, proto)
        },
    )?;
    install_interface(
        agent,
        "HTMLElement",
        Some("Element"),
        custom_elements::builtins::construct::<0>,
        0,
        &[("offsetWidth", "get offsetWidth", offset_width)],
        |agent, proto| events::install_handlers(agent, proto, false),
    )?;
    events::install_controls(agent)?;
    events::install_forms(agent)?;
    install_interface(
        agent,
        "DocumentFragment",
        Some("Node"),
        creation::construct_fragment,
        0,
        &[(
            "children",
            "get children",
            html_collections::fragment_children,
        )],
        |agent, proto| {
            selectors::install_parent_node(agent, proto)?;
            selectors::install_non_element_parent(agent, proto)
        },
    )?;
    shadow::install(agent)?;
    slots::install(agent)?;
    character_data::install(agent)?;
    install_interface(
        agent,
        "ProcessingInstruction",
        Some("CharacterData"),
        creation::construct_instruction,
        1,
        &[("target", "get target", creation::instruction_target)],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        "DocumentType",
        Some("Node"),
        illegal_constructor,
        0,
        &[
            ("name", "get name", creation::doctype_name),
            ("publicId", "get publicId", creation::doctype_public_id),
            ("systemId", "get systemId", creation::doctype_system_id),
        ],
        |_, _| Ok(()),
    )?;

    let mut wrappers = DomHeap::new(&document);
    let root = wrap(&mut wrappers, agent, &document, document.root())?;
    let main = document.id();
    drop(document);
    let window = window::install(agent, scheduler.is_some())?;
    let custom_elements = custom_elements::install(agent)?;
    web_storage::install(agent)?;
    encoding::install(agent)?;
    blob::install(agent)?;
    structured_clone::install(agent)?;
    file_reader::install(agent)?;
    abort::install(agent)?;
    streams::install(agent)?;
    wasm::install(agent)?;
    let headers_iterator = fetch::install(agent)?;
    websocket::install(agent)?;
    let urls = url::install(agent)?;
    let navigator = activation::install(agent)?;
    popups::install(agent)?;
    scrolling::install_window(agent)?;
    agent.root(Value::object(headers_iterator))?;
    let fetch_records = agent.new_weak_map()?;
    agent.root(Value::object(fetch_records))?;
    let wasm_links = agent.new_weak_map()?;
    agent.root(Value::object(wasm_links))?;
    let wasm_calls = agent.new_weak_map()?;
    agent.root(Value::object(wasm_calls))?;
    let events = events::Events::new(agent)?;
    let rects = agent.new_weak_map()?;
    agent.root(Value::object(rects))?;
    let computed_styles = agent.new_weak_map()?;
    agent.root(Value::object(computed_styles))?;
    let observers = mutation_observer::Observers::new(agent)?;
    let resize_observers = resize_observer::ResizeObservers::new(agent)?;
    animations::install(agent)?;
    cssom::install(agent)?;
    let cssom = cssom::Cssom::new(agent)?;
    view_transitions::install(agent)?;
    let view_transitions = view_transitions::ViewTransitions::new(agent)?;
    fonts::install(agent)?;
    let fonts = fonts::Fonts::new(agent)?;
    traversal::install(agent)?;
    ranges::install(agent)?;
    mixins::install(agent)?;
    elements::install(agent)?;
    let elements = elements::Elements::new(agent)?;
    embedded::install(agent)?;
    token_list::install(agent)?;
    selection::install(agent)?;
    printing::install(agent)?;
    editing::install(agent)?;
    dom_parsing::install(agent)?;
    let token_lists = token_list::TokenLists::new(agent)?;
    let traversers = agent.new_weak_map()?;
    agent.root(Value::object(traversers))?;
    let ranges = agent.new_weak_map()?;
    agent.root(Value::object(ranges))?;
    let inline_styles = agent.new_weak_map()?;
    agent.root(Value::object(inline_styles))?;
    let element_styles = agent.new_weak_map()?;
    agent.root(Value::object(element_styles))?;
    {
        let element = prototype(agent, "Element")?;
        let get = Value::object(agent.new_native_function(inline_style::style, "get style", 0)?);
        let set =
            Value::object(agent.new_native_function(inline_style::set_style, "set style", 1)?);
        let key = agent.heap.key("style")?;
        agent.define_property_or_throw(
            element,
            key,
            PropertyDescriptor::accessor(get, set, true, true),
        )?;
    }
    media_queries::install(agent)?;
    let media_queries = media_queries::MediaQueries::new(agent)?;
    messaging::install(agent)?;
    let messaging = messaging::Messaging::new(agent)?;
    pointer_touch::install(agent)?;
    drag_drop::install(agent)?;
    fullscreen::install(agent)?;
    navigation::install(agent)?;
    let navigation = navigation::NavigationState::new(agent, "about:blank")?;
    let navigation_object = navigation.object();
    canvas::install(agent)?;
    webgl::install(agent)?;
    let canvases = canvas::CanvasRegistry::new(agent)?;
    indexeddb::install(agent)?;
    cache_api::install(agent)?;
    workers::install(agent)?;
    service_worker::install(agent)?;
    performance::install(agent)?;
    let performance = performance::PerformanceState::new(agent, "about:blank")?;
    filesystem::install(agent)?;
    webgpu::install(agent)?;
    media::install(agent)?;
    media_element::install(agent)?;
    devices::install(agent)?;
    modern_web::install(agent)?;
    webcompat::install(agent)?;
    let modern_web = modern_web::ModernWebState::new(agent)?;
    let privacy = privacy::install(agent)?;
    browser_compat::install(agent)?;
    let compat = browser_compat::CompatState::new(agent)?;
    let mut animations = animations::Animations::new(agent, tree.animations())?;
    let document_timeline = animations::create_document_timeline(agent)?;
    animations.set_document_timeline(document_timeline);
    agent.attach_execution_host(Rc::new(Page {
        tree,
        main,
        additional: RefCell::new(HashMap::new()),
        root,
        window,
        scheduler,
        events,
        rects,
        computed_styles,
        wrappers: RefCell::new(wrappers),
        child_lists: RefCell::new(HashMap::new()),
        child_index: RefCell::new(collections::ChildIndex::default()),
        observers,
        slot_signals: slots::Signals::default(),
        custom_elements,
        resize_observers,
        storage: RefCell::new(None),
        storage_objects: RefCell::new([None, None]),
        fetch: RefCell::new(None),
        pending_fetches: fetch::PendingFetches::default(),
        websockets: websocket::Sockets::default(),
        messaging,
        blob_urls: blob_url::BlobUrls::default(),
        wasm_compilation: RefCell::new(WasmCompilationPolicy::default()),
        wasm_jobs: wasm::Jobs::default(),
        wasm_links,
        wasm_calls,
        wasm_call_depth: std::cell::Cell::new(0),
        fetch_records,
        headers_iterator,
        urls,
        navigator,
        activation: std::cell::Cell::new((None, false)),
        now: std::cell::Cell::new(std::time::Duration::ZERO),
        hidden: std::cell::Cell::new(false),
        popups: popups::Popups::default(),
        scrolls: scrolling::PendingScrolls::default(),
        animations,
        cssom,
        view_transitions,
        fonts,
        traversers,
        ranges,
        inline_styles,
        element_styles,
        tracked: ranges::Tracked::default(),
        elements,
        token_lists,
        selection: selection::SelectionState::default(),
        editing: editing::Editing::default(),
        media_queries,
        pointer_capture: pointer_touch::PointerCaptureState::default(),
        fullscreen: fullscreen::FullscreenState::default(),
        navigation,
        canvases,
        profile: RefCell::new(None),
        indexeddb: indexeddb::IdbState::default(),
        cache_api: cache_api::CacheApiState::default(),
        workers: workers::WorkersState::default(),
        service_worker: service_worker::ServiceWorkerStateMap::default(),
        privacy: RefCell::new(privacy),
        performance,
        filesystem: filesystem::FilesystemState::default(),
        webgpu: webgpu::WebGpuState::default(),
        media: media::MediaState::default(),
        media_elements: media_element::MediaElements::default(),
        devices: devices::DevicesState::default(),
        modern_web,
        cookies: RefCell::new(None),
        compat,
    }))?;
    events::register_target(agent, navigation_object)?;
    animations::register_document_timeline(agent, document_timeline)
}

/// Install a worker-scoped `Page` host on an isolated worker [`Agent`]:
/// exposes `fetch`, `indexedDB`, `caches`, `WebAssembly`, `Blob`, `URL`,
/// `TextEncoder`/`TextDecoder`, `AbortController`, `Streams`, `structuredClone`,
/// `MessageChannel`/`MessagePort`/`BroadcastChannel`, `setTimeout`/`setInterval`,
/// and `queueMicrotask`, WITHOUT exposing `window` or `document`.
pub(super) fn install_worker_page(
    agent: &mut Agent,
    tree: Rc<dyn PageTree>,
    scheduler: Rc<dyn WindowScheduler>,
) -> JsResult<()> {
    let Some(document) = tree.read() else {
        return agent.type_error("worker document is busy");
    };
    let wrappers = DomHeap::new(&document);
    let main = document.id();
    drop(document);

    events::install(agent)?;
    // Internal placeholder prototypes required by `fonts::install`, `messaging::install`,
    // `navigation::install`, and `custom_elements::install` during `Page` construction;
    // removed from the worker global immediately after so `window` and `document` remain `undefined`.
    install_interface(
        agent,
        "Window",
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        "Document",
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        "HTMLElement",
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |_, _| Ok(()),
    )?;
    encoding::install(agent)?;
    blob::install(agent)?;
    structured_clone::install(agent)?;
    abort::install(agent)?;
    streams::install(agent)?;
    wasm::install(agent)?;
    let headers_iterator = fetch::install(agent)?;
    let urls = url::install(agent)?;
    agent.root(Value::object(headers_iterator))?;
    let fetch_records = agent.new_weak_map()?;
    agent.root(Value::object(fetch_records))?;
    let wasm_links = agent.new_weak_map()?;
    agent.root(Value::object(wasm_links))?;
    let wasm_calls = agent.new_weak_map()?;
    agent.root(Value::object(wasm_calls))?;
    let events_state = events::Events::new(agent)?;
    let rects = agent.new_weak_map()?;
    agent.root(Value::object(rects))?;
    let computed_styles = agent.new_weak_map()?;
    agent.root(Value::object(computed_styles))?;
    let observers = mutation_observer::Observers::new(agent)?;
    let resize_observers = resize_observer::ResizeObservers::new(agent)?;
    let cssom = cssom::Cssom::new(agent)?;
    let view_transitions = view_transitions::ViewTransitions::new(agent)?;
    fonts::install(agent)?;
    let fonts_state = fonts::Fonts::new(agent)?;
    let elements_state = elements::Elements::new(agent)?;
    let token_lists = token_list::TokenLists::new(agent)?;
    let traversers = agent.new_weak_map()?;
    agent.root(Value::object(traversers))?;
    let ranges = agent.new_weak_map()?;
    agent.root(Value::object(ranges))?;
    let inline_styles = agent.new_weak_map()?;
    agent.root(Value::object(inline_styles))?;
    let element_styles = agent.new_weak_map()?;
    agent.root(Value::object(element_styles))?;
    let media_queries = media_queries::MediaQueries::new(agent)?;
    messaging::install(agent)?;
    let messaging = messaging::Messaging::new(agent)?;
    navigation::install(agent)?;
    let navigation = navigation::NavigationState::new(agent, "about:blank")?;
    let canvases = canvas::CanvasRegistry::new(agent)?;
    let animations = animations::Animations::new(agent, None)?;
    let custom_elements = custom_elements::install(agent)?;
    indexeddb::install(agent)?;
    cache_api::install(agent)?;
    workers::install(agent)?;
    let performance = performance::PerformanceState::new(agent, "about:blank")?;
    modern_web::install_worker(agent)?;
    webcompat::install_worker(agent)?;
    let modern_web = modern_web::ModernWebState::new_worker(agent)?;
    let privacy = privacy::install_worker(agent)?;
    let compat = browser_compat::CompatState::new_worker(agent)?;

    // Remove Window-only globals so workers do not expose `Window`, `Document`, `HTMLElement`, `customElements`, `navigation`, or Window `postMessage`.
    let global = agent.intrinsics.global;
    for name in [
        "Window",
        "Document",
        "HTMLElement",
        "customElements",
        "navigation",
        "postMessage",
    ] {
        let k = agent.heap.key(name)?;
        let _ = agent.delete_property_or_throw(global, k);
    }
    let queue =
        agent.new_native_function(mutation_observer::queue_microtask, "queueMicrotask", 1)?;
    let q_key = agent.heap.key("queueMicrotask")?;
    agent.define_property_or_throw(
        global,
        q_key,
        PropertyDescriptor::data_with(Value::object(queue), true, true, true),
    )?;
    for (name, func, len) in [
        ("setTimeout", worker_set_timer::<false> as NativeFn, 1),
        ("setInterval", worker_set_timer::<true>, 1),
        ("clearTimeout", worker_clear_timer, 0),
        ("clearInterval", worker_clear_timer, 0),
    ] {
        let f = Value::object(agent.new_native_function(func, name, len)?);
        let k = agent.heap.key(name)?;
        agent.define_property_or_throw(
            global,
            k,
            PropertyDescriptor::data_with(f, true, true, true),
        )?;
    }

    agent.attach_execution_host(Rc::new(Page {
        tree,
        main,
        additional: RefCell::new(HashMap::new()),
        root: Value::UNDEFINED,
        window: Value::UNDEFINED,
        scheduler: Some(scheduler),
        events: events_state,
        rects,
        computed_styles,
        wrappers: RefCell::new(wrappers),
        child_lists: RefCell::new(HashMap::new()),
        child_index: RefCell::new(collections::ChildIndex::default()),
        observers,
        slot_signals: slots::Signals::default(),
        custom_elements,
        resize_observers,
        storage: RefCell::new(None),
        storage_objects: RefCell::new([None, None]),
        fetch: RefCell::new(None),
        pending_fetches: fetch::PendingFetches::default(),
        websockets: websocket::Sockets::default(),
        messaging,
        blob_urls: blob_url::BlobUrls::default(),
        wasm_compilation: RefCell::new(WasmCompilationPolicy::default()),
        wasm_jobs: wasm::Jobs::default(),
        wasm_links,
        wasm_calls,
        wasm_call_depth: std::cell::Cell::new(0),
        fetch_records,
        headers_iterator,
        urls,
        navigator: (Value::UNDEFINED, Value::UNDEFINED),
        activation: std::cell::Cell::new((None, false)),
        now: std::cell::Cell::new(std::time::Duration::ZERO),
        hidden: std::cell::Cell::new(false),
        popups: popups::Popups::default(),
        scrolls: scrolling::PendingScrolls::default(),
        animations,
        cssom,
        view_transitions,
        fonts: fonts_state,
        traversers,
        ranges,
        inline_styles,
        element_styles,
        tracked: ranges::Tracked::default(),
        elements: elements_state,
        token_lists,
        selection: selection::SelectionState::default(),
        editing: editing::Editing::default(),
        media_queries,
        pointer_capture: pointer_touch::PointerCaptureState::default(),
        fullscreen: fullscreen::FullscreenState::default(),
        navigation,
        canvases,
        profile: RefCell::new(None),
        indexeddb: indexeddb::IdbState::default(),
        cache_api: cache_api::CacheApiState::default(),
        workers: workers::WorkersState::default(),
        service_worker: service_worker::ServiceWorkerStateMap::default(),
        privacy: RefCell::new(privacy),
        performance,
        filesystem: filesystem::FilesystemState::default(),
        webgpu: webgpu::WebGpuState::default(),
        media: media::MediaState::default(),
        media_elements: media_element::MediaElements::default(),
        devices: devices::DevicesState::default(),
        modern_web,
        cookies: RefCell::new(None),
        compat,
    }))
}

/// Configure per-page privacy and anti-fingerprinting settings (canvas
/// farbling, GPC, and bucketed navigator surfaces).
pub fn set_privacy_settings(agent: &mut Agent, settings: PrivacySettings) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.privacy.borrow_mut().settings = settings;
        Ok(())
    })
}

/// Read the attached page's current [`PrivacySettings`].
pub fn privacy_settings(agent: &mut Agent) -> JsResult<PrivacySettings> {
    with_page(agent, |_, page| Ok(page.privacy.borrow().settings.clone()))
}

/// Attach the active document URL for `window.isSecureContext` and
/// `[SecureContext]` member gating (TD-263).
pub fn set_document_url(agent: &mut Agent, url: rustic_url::Url) -> JsResult<()> {
    set_document_url_with_parent(agent, url, None)
}

/// Attach the active document URL together with an optional parent browsing
/// context's secure-context status for nested frames (Secure Contexts §3).
pub fn set_document_url_with_parent(
    agent: &mut Agent,
    url: rustic_url::Url,
    parent_is_secure: Option<bool>,
) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.modern_web.set_document_url(url.clone(), true);
        page.privacy.borrow_mut().document_url = Some((url, parent_is_secure));
        Ok(())
    })
}

fn worker_set_timer<const REPEAT: bool>(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let handler = args.first().copied().unwrap_or(Value::UNDEFINED);
    let delay_ms = args
        .get(1)
        .copied()
        .and_then(Value::as_number)
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n.min(2_147_483_647.0) as u64)
        .unwrap_or(0);
    let extra = if args.len() > 2 { &args[2..] } else { &[] };
    let delay = std::time::Duration::from_millis(delay_ms);
    let id = with_page(agent, |agent, page| {
        let Some(scheduler) = &page.scheduler else {
            return agent.type_error("worker scheduler unavailable");
        };
        if agent.is_callable(handler) {
            scheduler.set_timer(agent, TimerHandler::Function(handler, extra), delay, REPEAT)
        } else {
            let sid = crate::webidl::coerce_string(agent, handler)?;
            scheduler.set_timer(agent, TimerHandler::Source(sid), delay, REPEAT)
        }
    })?;
    Ok(Value::number(f64::from(id)))
}

fn worker_clear_timer(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = args
        .first()
        .copied()
        .and_then(Value::as_number)
        .map(|n| n as i32)
        .unwrap_or(0);
    with_page(agent, |agent, page| {
        if let Some(scheduler) = &page.scheduler {
            scheduler.clear_timer(agent, id)?;
        }
        Ok(Value::UNDEFINED)
    })
}

/// The nodes of the page's main document that have live script wrappers
/// in `agent`. A host running several agents over one document (an
/// extension's isolated worlds, ADR 0102) reports each agent's nodes to the
/// others' collections through [`PageTree::retained_nodes`], so no agent
/// destroys a detached node another still reaches.
pub fn wrapped_nodes(agent: &Agent) -> Result<Vec<NodeId>, OutOfMemory> {
    let host = agent.execution_host();
    let Some(page) = host
        .as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
    else {
        return Ok(Vec::new());
    };
    let wrappers = page.wrappers.try_borrow().map_err(|_| OutOfMemory)?;
    let mut nodes = wrappers.live_wrapped_nodes(agent);
    nodes.retain(|node| node.document() == page.main);
    Ok(nodes)
}

/// Give the attached page its network for `fetch()`.
pub fn attach_fetch(agent: &mut Agent, host: Rc<dyn FetchHost>) -> JsResult<()> {
    with_page(agent, |_, page| {
        if let Some(base) = host.base_url() {
            page.modern_web.set_document_url(base, false);
        }
        *page.fetch.borrow_mut() = Some(host);
        Ok(())
    })
}

/// Give the attached page its WebSocket connections. Without a host
/// every `WebSocket` fails (an `error` event, then `close`).
pub fn attach_websockets(agent: &mut Agent, host: Rc<dyn WebSocketHost>) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.websockets.attach(host);
        Ok(())
    })
}

/// Queue tasks for WebSocket events the host has ready (the WebSocket task
/// source); the number queued. The event loop calls this between tasks.
pub fn poll_websockets(agent: &mut Agent) -> JsResult<usize> {
    websocket::poll(agent)
}

/// Queue tasks for asynchronous `fetch()` and `XMLHttpRequest` transfers that
/// have completed; the number queued. Never runs script and never blocks.
pub fn poll_fetches(agent: &mut Agent) -> JsResult<usize> {
    fetch::poll(agent)
}

/// Whether any asynchronous `fetch()` or `XMLHttpRequest` transfer is still in flight.
pub fn has_pending_fetches(agent: &mut Agent) -> JsResult<bool> {
    with_page(agent, |_, page| Ok(page.pending_fetches.has_pending()))
}

/// Why the back/forward cache cannot keep this page (ADR 0118), in a
/// fixed order; empty when it can: an `unload` listener on the Window, a
/// live `WebSocket`, an open IndexedDB connection.
pub fn bfcache_blockers(agent: &mut Agent) -> JsResult<Vec<&'static str>> {
    let window = with_page(agent, |_, page| Ok(page.window))?;
    let mut blockers = Vec::new();
    if events::has_listener_for(agent, window, "unload")? {
        blockers.push("unload-listener");
    }
    if has_live_websockets(agent)? {
        blockers.push("websocket");
    }
    if indexeddb::has_open_connections(agent)? {
        blockers.push("indexeddb");
    }
    Ok(blockers)
}

/// Whether a `WebSocket` is connecting, open or closing, so the event loop
/// should keep waiting for its events.
pub fn has_live_websockets(agent: &mut Agent) -> JsResult<bool> {
    with_page(agent, |_, page| Ok(page.websockets.has_live()))
}

/// Let WebAssembly compile on helper threads. A helper bumps `signal` when
/// it finishes; the host then calls [`poll_wasm_compilations`] to queue the
/// task that settles its promise. Without a signal, compilation stays in
/// promise jobs on the agent.
pub fn attach_compilation_signal(
    agent: &mut Agent,
    signal: std::sync::Arc<rustic_net::Signal>,
) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.wasm_jobs.attach(signal);
        Ok(())
    })
}

/// Queue the settling task of every finished helper compilation; the number
/// queued. It never runs script and never blocks.
pub fn poll_wasm_compilations(agent: &mut Agent) -> JsResult<usize> {
    wasm::poll_jobs(agent)
}

/// Whether a helper compilation has not been collected yet, so the event
/// loop should wait for the compilation signal.
pub fn has_pending_wasm_compilations(agent: &mut Agent) -> JsResult<bool> {
    with_page(agent, |_, page| Ok(page.wasm_jobs.pending()))
}

/// Attach the document's CSP verdict for WebAssembly byte compilation.
pub fn set_wasm_compilation_policy(
    agent: &mut Agent,
    verdict: WasmCompilationPolicy,
) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.wasm_compilation.borrow_mut() = verdict;
        Ok(())
    })
}

/// Decide which event handler content attributes compile (CSP
/// `script-src-attr`); without a policy every attribute compiles.
pub fn set_handler_policy(agent: &mut Agent, policy: HandlerPolicy) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.events.handler_policy.borrow_mut() = Some(policy);
        Ok(())
    })
}

/// Give the attached page its Web Storage areas (`localStorage` and
/// `sessionStorage`). Without a host both getters throw `SecurityError`.
pub fn attach_storage(agent: &mut Agent, host: Rc<dyn StorageHost>) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.storage.borrow_mut() = Some(host);
        Ok(())
    })
}

/// Attach a partitioned storage [`rustic_storage::Profile`] and
/// [`rustic_storage::StorageKey`] for IndexedDB, Cache API, Service Workers,
/// and `navigator.storage`. Without one those APIs throw `SecurityError`.
pub fn attach_profile(
    agent: &mut Agent,
    profile: Rc<RefCell<rustic_storage::Profile>>,
    storage_key: rustic_storage::StorageKey,
) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.profile.borrow_mut() = Some((profile, storage_key));
        Ok(())
    })
}

/// Host cookie jar access for `document.cookie`.
pub trait CookieHost: Debug {
    /// Serialized non-HttpOnly `name=value; ...` pairs for the document URL.
    fn cookie_string(&self) -> String;
    /// Parse and store a `document.cookie = ...` assignment.
    fn set_cookie(&self, raw: &str);
}

/// Attach the host's cookie jar for `document.cookie`.
pub fn attach_cookies(agent: &mut Agent, host: Rc<dyn CookieHost>) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.cookies.borrow_mut() = Some(host);
        Ok(())
    })
}

/// Collect active `adoptedStyleSheets` CSS texts for the main document (`None`)
/// and each shadow root (`Some(id)`).
pub fn adopted_stylesheets(agent: &mut Agent) -> Vec<(Option<NodeId>, String)> {
    browser_compat::adopted_stylesheets(agent)
}

/// Current document URL as observed by `document.URL` / `window.location`.
pub fn document_url(agent: &Agent) -> rustic_url::Url {
    agent
        .execution_host()
        .as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
        .map_or_else(
            || rustic_url::Url::parse("about:blank", None).expect("about:blank is valid"),
            |page| page.modern_web.current_url(),
        )
}

pub(super) fn page_profile(
    agent: &mut Agent,
) -> JsResult<(
    Rc<RefCell<rustic_storage::Profile>>,
    rustic_storage::StorageKey,
)> {
    let attached = with_page(agent, |_, page| Ok(page.profile.borrow().clone()))?;
    match attached {
        Some(pair) => Ok(pair),
        None => Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SecurityError",
            "storage is unavailable for this document",
        )?)),
    }
}

/// Whether a host input target has an unbroken parent path to this document.
pub fn connected_input_target(document: &Document, target: NodeId) -> bool {
    events::connected(document, target)
}

/// Deliver host input in the active page. A target that went away is skipped.
pub fn deliver_input(agent: &mut Agent, target: NodeId, input: &InputEvent) -> JsResult<()> {
    // Only trusted host input reaches here; it may activate the window
    // before its listeners run (HTML "activation notification").
    with_page(agent, |_, page| {
        activation::note_input(page, input);
        Ok(())
    })?;
    events::deliver(agent, target, input)
}

/// Tell the page the host's current time (user activation expiry).
pub fn set_time(agent: &mut Agent, now: std::time::Duration) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.now.set(now);
        Ok(())
    })
}

/// Deliver a trusted event owned by the scripted document lifecycle.
pub fn deliver_lifecycle(agent: &mut Agent, event: LifecycleEvent) -> JsResult<()> {
    events::deliver_lifecycle(agent, event)
}

/// CSSOM View "evaluate media queries and report changes", a step of the
/// rendering update after the scroll steps: fire `change` at each
/// `MediaQueryList` whose result changed.
pub fn evaluate_media_queries(agent: &mut Agent) -> JsResult<()> {
    media_queries::evaluate(agent)
}

/// The Resize Observer steps of a rendering turn: after animation frame
/// callbacks, broadcast resize observations until none is active. Call
/// before rendering; a page without observers returns at once.
pub fn broadcast_resize_observations(agent: &mut Agent) -> JsResult<()> {
    let host = agent.execution_host();
    if !host
        .as_ref()
        .is_some_and(|host| host.as_any().downcast_ref::<Page>().is_some())
    {
        return Ok(());
    }
    resize_observer::run(agent)
}

/// Queue mutation records for edits a host or parser made outside a binding
/// operation. Call before each microtask checkpoint; a page without
/// observers returns at once.
pub fn flush_mutation_records(agent: &mut Agent) -> JsResult<()> {
    let host = agent.execution_host();
    let Some(page) = host
        .as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
    else {
        return Ok(());
    };
    mutation_observer::flush(agent, page)?;
    slots::flush(agent, page)
}

/// HTML "report an exception" for a value thrown by a script, timer or
/// callback the host ran: a cancelable `error` ErrorEvent at Window, then a
/// console message unless a handler canceled it.
pub fn report_exception(agent: &mut Agent, error: Value) -> JsResult<()> {
    events::report_exception(agent, error)
}

/// Fire `unhandledrejection` and `rejectionhandled` for the rejection
/// tracker's events, as HTML "notify about rejected promises" does. Call
/// after a microtask checkpoint with [`Agent::take_rejection_events`].
pub fn report_rejections(
    agent: &mut Agent,
    events: Vec<rustic_js::runtime::RejectionEvent>,
) -> JsResult<()> {
    events::report_rejections(agent, events)
}

/// Take the page's console messages, oldest first, and the number dropped
/// because the bounded buffer was full.
pub fn take_console_messages(agent: &Agent) -> ConsoleLog {
    let host = agent.execution_host();
    host.as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
        .map(|page| page.events.reporting.take_console())
        .unwrap_or_default()
}

/// Take the form submissions that passed validation since the last call.
/// Rustic has no navigation yet, so a submission ends here.
pub fn take_form_submissions(agent: &Agent) -> FormSubmissions {
    let host = agent.execution_host();
    host.as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
        .map(|page| page.events.forms.take_submissions())
        .unwrap_or_default()
}

/// The loaded binary `FontFace`s script added to `document.fonts`, for
/// layout (CSS Font Loading 3 §2.2; TD-213). A page whose state cannot be
/// read reports none.
pub fn script_fonts(agent: &mut Agent) -> Vec<ScriptFontFace> {
    fonts::script_fonts(agent).unwrap_or_default()
}

/// Focus and live form-control state for the accessibility tree.
pub fn accessible_controls(agent: &mut Agent) -> AccessibleControls {
    events::accessible_controls(agent).unwrap_or_default()
}

/// "Update animations and send events" of a rendering opportunity: advance
/// the document timeline to `now` milliseconds and dispatch transition,
/// animation and playback events. A page without animations returns at
/// once.
pub fn update_animations(agent: &mut Agent, now: f64) -> JsResult<()> {
    let host = agent.execution_host();
    if !host
        .as_ref()
        .is_some_and(|host| host.as_any().downcast_ref::<Page>().is_some())
    {
        return Ok(());
    }
    animations::update(agent, now)
}

/// The view transition steps of a rendering opportunity at `now`
/// milliseconds (capture, update callback, ready and finished).
pub fn update_view_transitions(agent: &mut Agent, now: f64) -> JsResult<()> {
    let host = agent.execution_host();
    if !host
        .as_ref()
        .is_some_and(|host| host.as_any().downcast_ref::<Page>().is_some())
    {
        return Ok(());
    }
    view_transitions::update(agent, now)
}

/// Whether a view transition waits for the next rendering opportunity.
pub fn wants_view_transition_frame(agent: &Agent) -> bool {
    let host = agent.execution_host();
    host.as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
        .is_some_and(|page| page.view_transitions.wants_frame())
}

/// HTML "update the visibility state": the host shows or hides the page
/// (tab switch, window minimized). When the state changes,
/// `document.visibilityState` follows and `visibilitychange` fires at the
/// document. Returns whether it changed.
pub fn set_page_hidden(agent: &mut Agent, hidden: bool) -> JsResult<bool> {
    let changed = with_page(agent, |_, page| Ok(page.hidden.replace(hidden) != hidden))?;
    if changed {
        events::deliver_lifecycle(agent, LifecycleEvent::VisibilityChange)?;
    }
    Ok(changed)
}

/// Whether the host has hidden the page ([`set_page_hidden`]).
pub fn page_hidden(agent: &Agent) -> bool {
    let host = agent.execution_host();
    host.as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
        .is_some_and(|page| page.hidden.get())
}

/// What a page is doing that discarding it would interrupt or lose
/// (ADR 0119). The host's tab lifecycle never discards a page with any.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiscardBlockers {
    /// A realtime `AudioContext` is running.
    pub audio: bool,
    /// A WebSocket is open or connecting.
    pub websocket: bool,
    /// The user typed into a form field and has not submitted it.
    pub unsaved_form: bool,
}

impl DiscardBlockers {
    /// Whether anything blocks discarding.
    pub fn any(self) -> bool {
        self.audio || self.websocket || self.unsaved_form
    }
}

/// The page's [`DiscardBlockers`] now.
pub fn discard_blockers(agent: &Agent) -> DiscardBlockers {
    let host = agent.execution_host();
    let Some(page) = host
        .as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
    else {
        return DiscardBlockers::default();
    };
    DiscardBlockers {
        audio: page.media.audible(),
        websocket: page.websockets.has_live(),
        unsaved_form: page.events.forms.unsaved(),
    }
}

/// "Run the scroll steps" of a rendering opportunity: fire the `scroll`
/// events queued since the last one, the viewport's at the document
/// (bubbling) and each scroll container's at its element.
pub fn fire_scroll_events(agent: &mut Agent) -> JsResult<()> {
    let targets = with_page(agent, |_, page| Ok(page.scrolls.take()))?;
    for target in targets {
        events::deliver_lifecycle(agent, LifecycleEvent::Scroll(target))?;
    }
    Ok(())
}

/// The user scrolled the viewport to `(x, y)` CSS pixels (clamped to the
/// scroll range); its `scroll` event fires at the next rendering
/// opportunity. Returns whether the viewport moved.
pub fn scroll_viewport(agent: &mut Agent, x: f64, y: f64) -> JsResult<bool> {
    scrolling::host_scroll(agent, x, y)
}

/// The element keyboard input goes to (HTML "focused area"): the focused
/// element while it is connected, else `None` (the host then picks the
/// body or the document element, as `document.activeElement` does).
pub fn focused_element(agent: &Agent, document: &Document) -> Option<NodeId> {
    let host = agent.execution_host();
    let page = host.as_ref()?.as_any().downcast_ref::<Page>()?;
    page.events
        .forms
        .focused()
        .filter(|&id| id.document() == page.main && events::connected(document, id))
}

/// Take the popups the page opened (with transient activation) since the
/// last call, oldest first.
pub fn take_popups(agent: &Agent) -> Vec<PopupRequest> {
    let host = agent.execution_host();
    host.as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
        .map(|page| page.popups.take())
        .unwrap_or_default()
}

/// Read and clear the number of exceptions reported by event listeners.
pub fn take_listener_error_count(agent: &Agent) -> u64 {
    let host = agent.execution_host();
    host.as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
        .map_or(0, |page| page.events.take_listener_error_count())
}

fn install_interface(
    agent: &mut Agent,
    interface: &'static str,
    parent: Option<&'static str>,
    constructor: NativeFn,
    length: u32,
    attributes: &[(&str, &str, NativeFn)],
    initialize: impl FnOnce(&mut Agent, ObjectId) -> JsResult<()>,
) -> JsResult<()> {
    let (parent_prototype, parent_constructor) = match parent {
        Some(parent) => {
            let prototype = prototype(agent, parent)?;
            let key = PropertyKey::String(agent.names.constructor);
            (prototype, agent.get(prototype, key)?.as_object())
        }
        None => (agent.intrinsics.object_prototype, None),
    };
    let prototype = agent.new_object_with(Some(parent_prototype))?;
    let tag = Value::string(agent.heap.intern_str(interface)?);
    agent.define_property_or_throw(
        prototype,
        PropertyKey::Symbol(agent.symbols.to_string_tag),
        PropertyDescriptor::data_with(tag, false, false, true),
    )?;
    for &(name, getter_name, behavior) in attributes {
        let getter = Value::object(agent.new_native_function(behavior, getter_name, 0)?);
        let key = agent.heap.key(name)?;
        agent.define_property_or_throw(
            prototype,
            key,
            PropertyDescriptor::accessor(getter, Value::UNDEFINED, true, true),
        )?;
    }
    initialize(agent, prototype)?;
    agent.install_host_interface(
        interface,
        constructor,
        length,
        prototype,
        |agent, constructor| {
            if let Some(parent) = parent_constructor {
                agent.set_prototype_of(constructor, Some(parent))?;
            }
            Ok(())
        },
    )
}

/// The `Node` type and document-position constants on the interface object
/// and prototype.
fn install_node_constants(agent: &mut Agent) -> JsResult<()> {
    let prototype = prototype(agent, "Node")?;
    let key = PropertyKey::String(agent.names.constructor);
    let Some(constructor) = agent.get(prototype, key)?.as_object() else {
        return agent.type_error("Node constructor is missing");
    };
    for (value, name) in [
        "ELEMENT_NODE",
        "ATTRIBUTE_NODE",
        "TEXT_NODE",
        "CDATA_SECTION_NODE",
        "ENTITY_REFERENCE_NODE",
        "ENTITY_NODE",
        "PROCESSING_INSTRUCTION_NODE",
        "COMMENT_NODE",
        "DOCUMENT_NODE",
        "DOCUMENT_TYPE_NODE",
        "DOCUMENT_FRAGMENT_NODE",
        "NOTATION_NODE",
    ]
    .into_iter()
    .enumerate()
    {
        let key = agent.heap.key(name)?;
        let number = Value::number(f64::from(
            u8::try_from(value + 1).expect("twelve constants"),
        ));
        let desc = PropertyDescriptor::data_with(number, false, true, false);
        agent.define_property_or_throw(prototype, key, desc)?;
        agent.define_property_or_throw(constructor, key, desc)?;
    }
    for (name, bit) in [
        ("DOCUMENT_POSITION_DISCONNECTED", 0x01),
        ("DOCUMENT_POSITION_PRECEDING", 0x02),
        ("DOCUMENT_POSITION_FOLLOWING", 0x04),
        ("DOCUMENT_POSITION_CONTAINS", 0x08),
        ("DOCUMENT_POSITION_CONTAINED_BY", 0x10),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 0x20),
    ] {
        let key = agent.heap.key(name)?;
        let desc = PropertyDescriptor::data_with(Value::number(f64::from(bit)), false, true, false);
        agent.define_property_or_throw(prototype, key, desc)?;
        agent.define_property_or_throw(constructor, key, desc)?;
    }
    Ok(())
}

fn illegal_constructor(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    agent.type_error("illegal DOM constructor")
}

fn prototype(agent: &mut Agent, interface: &'static str) -> JsResult<ObjectId> {
    match agent.host_interface_prototype(interface) {
        Some(prototype) => Ok(prototype),
        None => agent.type_error("DOM interface is not installed"),
    }
}

fn wrap(
    wrappers: &mut DomHeap,
    agent: &mut Agent,
    document: &Document,
    id: NodeId,
) -> JsResult<Value> {
    let node = document
        .node(id)
        .map_err(|error| dom_exception::from_dom_error(agent, error))?;
    let interface = match node.kind() {
        NodeKind::Document => match document.format() {
            DocumentFormat::Html | DocumentFormat::Xml => "Document",
            _ => "XMLDocument",
        },
        NodeKind::Element(element)
            if element.name().namespace() == Some(rustic_dom::HTML_NAMESPACE) =>
        {
            custom_elements::builtins::wrapper(element.name().local())
        }
        NodeKind::Element(element)
            if element.name().namespace() == Some(rustic_dom::SVG_NAMESPACE) =>
        {
            if element.name().local() == "svg" {
                "SVGSVGElement"
            } else {
                "SVGElement"
            }
        }
        NodeKind::Element(_) => "Element",
        NodeKind::Text(_) => "Text",
        NodeKind::Comment(_) => "Comment",
        NodeKind::CdataSection(_) => "CDATASection",
        NodeKind::ProcessingInstruction(_) => "ProcessingInstruction",
        NodeKind::DocumentFragment if node.shadow_host().is_some() => "ShadowRoot",
        NodeKind::DocumentFragment => "DocumentFragment",
        NodeKind::DocumentType(_) => "DocumentType",
    };
    let proto = prototype(agent, interface)?;
    wrap_using(wrappers, agent, document, id, proto)
}

fn wrap_using(
    wrappers: &mut DomHeap,
    agent: &mut Agent,
    document: &Document,
    id: NodeId,
    proto: ObjectId,
) -> JsResult<Value> {
    wrappers
        .wrap_with_prototype(agent, document, id, proto)
        .map(Value::object)
        .map_err(|error| match error {
            DomGcError::Dom(error) => dom_exception::from_dom_error(agent, error),
            _ => agent.throw(
                rustic_js::runtime::ErrorKind::TypeError,
                "node is outside this document host",
            ),
        })
}

fn with_page<T>(
    agent: &mut Agent,
    operation: impl FnOnce(&mut Agent, &Page) -> JsResult<T>,
) -> JsResult<T> {
    let host = agent.execution_host();
    let Some(page) = host
        .as_ref()
        .and_then(|host| host.as_any().downcast_ref::<Page>())
    else {
        return agent.type_error("no DOM document is attached");
    };
    let result = operation(agent, page);
    if page.observers.is_active() || page.custom_elements.active() {
        // Records are queued as soon as the outermost operation releases the
        // page, so interested observers see the tree as it was changed.
        mutation_observer::flush(agent, page)?;
    }
    slots::flush(agent, page)?;
    result
}

fn identity(
    agent: &mut Agent,
    wrappers: &DomHeap,
    value: Value,
    kind: WrapperKind,
) -> JsResult<NodeId> {
    match value
        .as_object()
        .and_then(|object| wrappers.identity(agent, object, kind))
    {
        Some(id) => Ok(id),
        None => agent.type_error("invalid DOM receiver or node argument"),
    }
}

fn require_receiver(
    agent: &mut Agent,
    receiver: Value,
    brand: fn(&NodeKind) -> bool,
    interface: &str,
) -> JsResult<NodeId> {
    read_node(agent, receiver, |agent, _, _, id, node| {
        if brand(node.kind()) {
            Ok(id)
        } else {
            agent.type_error(interface)
        }
    })
}

fn offset_width(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let width = read_layout(agent, receiver, true, 0, |tree, id| tree.offset_width(id))?;
    Ok(Value::number(f64::from(width)))
}

fn bounding_client_rect(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let rect = read_layout(agent, receiver, false, [0.0; 4], |tree, id| {
        tree.client_rect(id)
    })?;
    dom_rect::new_mutable(agent, rect)
}

pub(super) fn read_layout<T>(
    agent: &mut Agent,
    receiver: Value,
    html_only: bool,
    empty: T,
    read: impl FnOnce(&dyn PageTree, NodeId) -> Result<T, LayoutReadError>,
) -> JsResult<T> {
    let element = read_node(agent, receiver, |agent, _, document, id, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected Element");
        };
        if html_only && element.name().namespace() != Some(rustic_dom::HTML_NAMESPACE) {
            return agent.type_error("expected HTMLElement");
        }
        events::reaches_root(document, id, || agent.check_native_work())
            .map(|connected| connected.then_some(id))
    })?;
    with_page(agent, |agent, page| {
        let Some(id) = element.filter(|id| id.document() == page.main) else {
            return Ok(empty);
        };
        let value = read(page.tree.as_ref(), id);
        agent.check_native_work()?;
        match value {
            Ok(value) => Ok(value),
            Err(LayoutReadError::Limit) => Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "layout flush budget exhausted",
            )?)),
            Err(LayoutReadError::Unavailable) => Err(Abrupt::Throw(dom_exception::new(
                agent,
                "InvalidStateError",
                "layout snapshot unavailable",
            )?)),
        }
    })
}

fn with_mut_tree<T>(
    agent: &mut Agent,
    receiver: Value,
    operation: impl FnOnce(&mut Agent, &mut Document, &mut DomHeap, NodeId) -> JsResult<T>,
) -> JsResult<T> {
    with_page(agent, |agent, page| {
        let Ok(mut wrappers) = page.wrappers.try_borrow_mut() else {
            return agent.type_error("DOM bindings are busy");
        };
        let id = identity(agent, &wrappers, receiver, WrapperKind::Node)?;
        page.write(agent, id.document(), |agent, document| {
            document
                .node(id)
                .map_err(|error| dom_exception::from_dom_error(agent, error))?;
            operation(agent, document, &mut wrappers, id)
        })
    })
}

fn create_node(
    agent: &mut Agent,
    receiver: Option<Value>,
    custom_prototype: Option<ObjectId>,
    create: impl FnOnce(&mut Document) -> Result<NodeId, DomError>,
) -> JsResult<Value> {
    let create = |agent: &mut Agent, document: &mut Document, wrappers: &mut DomHeap| {
        let id = create(document).map_err(|error| dom_exception::from_dom_error(agent, error))?;
        finish_creation(agent, document, wrappers, id, custom_prototype)
    };
    if let Some(receiver) = receiver {
        return with_mut_tree(agent, receiver, |agent, document, wrappers, _| {
            create(agent, document, wrappers)
        });
    }
    with_page(agent, |agent, page| {
        let Ok(mut wrappers) = page.wrappers.try_borrow_mut() else {
            return agent.type_error("DOM bindings are busy");
        };
        page.write(agent, page.main, |agent, document| {
            create(agent, document, &mut wrappers)
        })
    })
}

fn finish_creation(
    agent: &mut Agent,
    document: &mut Document,
    wrappers: &mut DomHeap,
    id: NodeId,
    custom_prototype: Option<ObjectId>,
) -> JsResult<Value> {
    let result = match custom_prototype {
        Some(proto) => wrap_using(wrappers, agent, document, id, proto),
        None => wrap(wrappers, agent, document, id),
    };
    if result.is_err() {
        document
            .destroy_subtree(id)
            .expect("detached node from factory");
    }
    result
}

fn required_arg(agent: &mut Agent, args: &[Value], at: usize) -> JsResult<Value> {
    match args.get(at) {
        Some(&value) => Ok(value),
        None => agent.type_error("required Web IDL argument is missing"),
    }
}

fn read_node<T>(
    agent: &mut Agent,
    receiver: Value,
    read: impl FnOnce(&mut Agent, &mut DomHeap, &Document, NodeId, &Node) -> JsResult<T>,
) -> JsResult<T> {
    with_page(agent, |agent, page| {
        let Ok(mut wrappers) = page.wrappers.try_borrow_mut() else {
            return agent.type_error("DOM bindings are busy");
        };
        let id = identity(agent, &wrappers, receiver, WrapperKind::Node)?;
        page.read(agent, id.document(), |agent, document| {
            let node = document
                .node(id)
                .map_err(|error| dom_exception::from_dom_error(agent, error))?;
            // These operations never run script while the tree or cache is borrowed.
            read(agent, &mut wrappers, document, id, node)
        })
    })
}

fn node_type(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    read_node(agent, receiver, |_, _, _, _, node| {
        let kind = match node.kind() {
            NodeKind::Element(_) => 1,
            NodeKind::Text(_) => 3,
            NodeKind::CdataSection(_) => 4,
            NodeKind::ProcessingInstruction(_) => 7,
            NodeKind::Comment(_) => 8,
            NodeKind::Document => 9,
            NodeKind::DocumentType(_) => 10,
            NodeKind::DocumentFragment => 11,
        };
        Ok(Value::number(f64::from(kind)))
    })
}

fn related(
    agent: &mut Agent,
    receiver: Value,
    relation: impl FnOnce(&Document, &Node) -> Option<NodeId>,
) -> JsResult<Value> {
    read_node(
        agent,
        receiver,
        |agent, wrappers, document, _, node| match relation(document, node) {
            Some(other) => wrap(wrappers, agent, document, other),
            None => Ok(Value::NULL),
        },
    )
}

fn first_child(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    related(agent, receiver, |_, node| node.first_child())
}

fn next_sibling(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    related(agent, receiver, |_, node| node.next_sibling())
}

fn parent_node(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    related(agent, receiver, |_, node| node.parent())
}

fn owner_document(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    related(agent, receiver, |document, node| {
        (!matches!(node.kind(), NodeKind::Document)).then(|| document.root())
    })
}

fn document_element(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    read_node(agent, receiver, |agent, wrappers, document, _, node| {
        if !matches!(node.kind(), NodeKind::Document) {
            return agent.type_error("expected a Document receiver");
        }
        match document_element_id(agent, document)? {
            Some(id) => wrap(wrappers, agent, document, id),
            None => Ok(Value::NULL),
        }
    })
}

fn document_element_id(agent: &mut Agent, document: &Document) -> JsResult<Option<NodeId>> {
    let children = document
        .children(document.root())
        .map_err(|error| dom_exception::from_dom_error(agent, error))?;
    for id in children {
        agent.check_native_work()?;
        if matches!(document.node(id).map(Node::kind), Ok(NodeKind::Element(_))) {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn local_name(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    read_node(agent, receiver, |agent, _, _, _, node| match node.kind() {
        NodeKind::Element(element) => agent.string(element.name().local()),
        _ => agent.type_error("expected an Element receiver"),
    })
}

fn append_child(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let value = required_arg(agent, args, 0)?;
    insert_child(agent, receiver, value, Value::NULL)
}

fn insert_before(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let value = required_arg(agent, args, 0)?;
    let before = required_arg(agent, args, 1)?;
    insert_child(agent, receiver, value, before)
}

fn insert_child(
    agent: &mut Agent,
    receiver: Value,
    value: Value,
    before: Value,
) -> JsResult<Value> {
    let mut activated = Vec::new();
    let result = with_mut_tree(agent, receiver, |agent, target, wrappers, parent| {
        let child = identity(agent, wrappers, value, WrapperKind::Node)?;
        let collect_diff = child.document() != parent.document()
            || matches!(
                target.node(child).map(Node::kind),
                Ok(NodeKind::DocumentFragment)
            );
        let prev_children = if collect_diff {
            target
                .children(parent)
                .map(|c| c.collect::<std::collections::HashSet<_>>())
                .unwrap_or_default()
        } else {
            std::collections::HashSet::new()
        };
        let before = if before.is_nullish() {
            None
        } else {
            let node = identity(agent, wrappers, before, WrapperKind::Node)?;
            if node.document() != parent.document() {
                return Err(dom_exception::from_dom_error(
                    agent,
                    DomError::InvalidReference,
                ));
            }
            Some(node)
        };
        insert_node(agent, target, wrappers, child, parent, before)?;
        if collect_diff {
            if let Ok(children) = target.children(parent) {
                for id in children {
                    if !prev_children.contains(&id) {
                        activated.push(id);
                    }
                }
            }
        } else {
            activated.push(child);
        }
        Ok(value)
    })?;
    browser_compat::maybe_activate_nodes(agent, &activated)?;
    Ok(result)
}

fn insert_node(
    agent: &mut Agent,
    target: &mut Document,
    wrappers: &mut DomHeap,
    child: NodeId,
    parent: NodeId,
    before: Option<NodeId>,
) -> JsResult<()> {
    if child.document() == parent.document() {
        return target
            .insert_before(parent, child, before)
            .map_err(|error| append_error(agent, error));
    }
    with_page(agent, |agent, page| {
        page.write_adoption_source(agent, child, |agent, source| {
            documents::charge_copy(agent, source, child, true, true)?;
            wrappers
                .insert_adopted(target, source, child, parent, before)
                .map_err(|error| match error {
                    DomGcError::Dom(error) => append_error(agent, error),
                    error => documents::binding_error(agent, error),
                })?;
            Ok(())
        })
    })
}

fn append_error(agent: &mut Agent, error: DomError) -> rustic_js::runtime::Abrupt {
    dom_exception::from_dom_error(
        agent,
        match error {
            DomError::ProtectedRoot => DomError::InvalidHierarchy,
            error => error,
        },
    )
}

fn remove_child(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let value = required_arg(agent, args, 0)?;
    with_mut_tree(agent, receiver, |agent, document, wrappers, parent| {
        let child = identity(agent, wrappers, value, WrapperKind::Node)?;
        if child.document() != parent.document()
            || document.node(child).ok().and_then(Node::parent) != Some(parent)
        {
            return Err(dom_exception::from_dom_error(
                agent,
                DomError::InvalidReference,
            ));
        }
        document
            .detach(child)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(value)
    })
}

/// Extract `(DocumentId, NodeId)` from an `Element` script wrapper.
fn element_handle(agent: &mut Agent, receiver: Value) -> JsResult<(DocumentId, NodeId)> {
    with_page(agent, |agent, page| {
        let Ok(wrappers) = page.wrappers.try_borrow() else {
            return agent.type_error("DOM bindings are busy");
        };
        let id = identity(agent, &wrappers, receiver, WrapperKind::Node)?;
        let Some(doc) = page.tree.read() else {
            return agent.type_error("DOM document is busy");
        };
        match doc.node(id).ok().map(Node::kind) {
            Some(NodeKind::Element(_)) => Ok((id.document(), id)),
            _ => agent.type_error("expected an Element"),
        }
    })
}

/// Borrow the main document for reading.
fn with_tree_read<T>(agent: &mut Agent, f: impl FnOnce(&Document) -> JsResult<T>) -> JsResult<T> {
    with_page(agent, |agent, page| {
        let Some(doc) = page.tree.read() else {
            return agent.type_error("DOM document is busy");
        };
        f(&doc)
    })
}

/// Borrow the main document for writing.
fn with_tree_write<T>(
    agent: &mut Agent,
    f: impl FnOnce(&mut Document) -> JsResult<T>,
) -> JsResult<T> {
    with_page(agent, |agent, page| {
        let Some(mut doc) = page.tree.write() else {
            return agent.type_error("DOM document is busy");
        };
        f(&mut doc)
    })
}

/// Wrap an existing main-document `NodeId` into its live script wrapper.
fn wrap_existing_node(agent: &mut Agent, node: NodeId) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        let Ok(mut wrappers) = page.wrappers.try_borrow_mut() else {
            return agent.type_error("DOM bindings are busy");
        };
        let Some(doc) = page.tree.read() else {
            return agent.type_error("DOM document is busy");
        };
        wrap(&mut wrappers, agent, &doc, node)
    })
}

/// Host hook: mark a pointer ID as active (e.g. on `pointerdown`) or inactive
/// (on `pointerup`/`pointercancel`) for `Element.setPointerCapture`.
pub fn set_active_pointer(agent: &mut Agent, pointer_id: i32, active: bool) -> JsResult<()> {
    pointer_touch::set_active_pointer(agent, pointer_id, active)
}

/// Host hook: query which element currently holds pointer capture for `pointer_id`.
pub fn captured_pointer_element(agent: &mut Agent, pointer_id: i32) -> JsResult<Option<NodeId>> {
    pointer_touch::captured_element(agent, pointer_id)
}

/// Host / `:fullscreen` pseudo-class hook: the element currently in fullscreen
/// mode, if still connected to the document.
pub fn fullscreen_element(agent: &mut Agent) -> JsResult<Option<NodeId>> {
    fullscreen::current_element(agent)
}

/// Host hook: configure whether `document.fullscreenEnabled` is true or false.
pub fn set_fullscreen_enabled(agent: &mut Agent, enabled: bool) -> JsResult<()> {
    fullscreen::set_enabled(agent, enabled)
}

/// Paint compositing hook: export a `<canvas>` element's current backing store
/// as a `rustic_paint::Image`.
pub fn canvas_paint_image(
    agent: &mut Agent,
    node: NodeId,
) -> Option<std::sync::Arc<rustic_paint::Image>> {
    canvas::canvas_paint_image(agent, node)
}

/// Paint compositing hook: collect all active `<canvas>` backing stores in this
/// page for `rustic_paint::PaintResources::images`.
pub fn collect_canvas_images(
    agent: &mut Agent,
) -> HashMap<NodeId, std::sync::Arc<rustic_paint::Image>> {
    canvas::collect_canvas_images(agent)
}

/// Host hook: mark a `<canvas>` element as origin-dirty (tainted) so
/// `toDataURL`, `toBlob`, and `getImageData` throw `SecurityError`.
pub fn mark_canvas_tainted(agent: &mut Agent, node: NodeId) -> JsResult<()> {
    canvas::mark_canvas_tainted(agent, node)
}

#[cfg(test)]
mod computed_style_snapshot_tests {
    use super::{ComputedStyleRecord, ComputedStyleSnapshot};
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn lazy_snapshots_serialize_once_on_first_read_and_share_clones() {
        // TD-148: a layout flush only creates the lazy record; reads build it once.
        let builds = Rc::new(Cell::new(0));
        let counter = Rc::clone(&builds);
        let snapshot = ComputedStyleSnapshot::lazy(move || {
            counter.set(counter.get() + 1);
            ComputedStyleRecord {
                longhands: vec![("width", "10px".to_owned())],
                custom_properties: vec![("--x".to_owned(), "1".to_owned())],
            }
        });
        let copy = snapshot.clone();
        assert!(!snapshot.is_built());
        assert_eq!(builds.get(), 0);
        assert_eq!(copy.get("width"), Some("10px"));
        assert_eq!(snapshot.get("--x"), Some("1"));
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot.name_at(1), Some("--x"));
        assert!(snapshot.is_built());
        assert_eq!(builds.get(), 1);
    }
}

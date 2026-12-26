//! Isolated script worlds over a page's document (EXT-03, ADR 0102).
//!
//! An extension's content scripts run in an isolated world: an agent of
//! their own, with their own realm, globals, prototypes and DOM wrappers,
//! over the *same* document tree as the page. The page cannot see the
//! world's variables or patched prototypes and the world cannot see the
//! page's; both see and change the same nodes. Wrapper identity is per
//! world, so an expando property on a node in one world is invisible in the
//! other.
//!
//! Each agent's collector must not destroy a detached node that another
//! agent still reaches. Before a world runs, the page agent's wrapped nodes
//! are published to the document; after it runs, the world's are. Every
//! agent's collection keeps the nodes the others published
//! ([`crate::scripting`] `retained_for`).

use std::cell::{Ref, RefCell, RefMut};
use std::fmt;
use std::rc::Rc;

use rustic_base::Clock;
use rustic_bindings::dom_exception;
use rustic_bindings::page::{
    self, BoxSizes, ComputedStyleSnapshot, ElementMetrics, ImageState, LayoutReadError, PageTree,
};
use rustic_dom::{Document, NodeId};
use rustic_js::runtime::{Agent, JsResult, OutOfMemory};

use crate::scripting::{ScriptStop, ScriptTree, ScriptedDocument};

/// The page agent's key among the document's agents.
const PAGE_AGENT: u64 = 0;

/// The document as one isolated world sees it.
struct WorldTree {
    tree: Rc<ScriptTree>,
    key: u64,
}

impl fmt::Debug for WorldTree {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorldTree")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl PageTree for WorldTree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.tree.read()
    }
    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.tree.write()
    }
    fn quirks_mode(&self) -> bool {
        self.tree.quirks_mode()
    }
    fn encoding_name(&self) -> &'static str {
        self.tree.encoding_name()
    }
    fn retained_nodes(&self) -> Result<Vec<NodeId>, OutOfMemory> {
        self.tree.retained_for(self.key)
    }
    fn offset_width(&self, node: NodeId) -> Result<i32, LayoutReadError> {
        self.tree.offset_width(node)
    }
    fn element_metrics(&self, node: NodeId) -> Result<ElementMetrics, LayoutReadError> {
        self.tree.element_metrics(node)
    }
    fn element_from_point(&self, x: f64, y: f64) -> Result<Option<NodeId>, LayoutReadError> {
        self.tree.element_from_point(x, y)
    }
    fn elements_from_point(&self, x: f64, y: f64) -> Result<Vec<NodeId>, LayoutReadError> {
        self.tree.elements_from_point(x, y)
    }
    fn client_rect(&self, node: NodeId) -> Result<[f64; 4], LayoutReadError> {
        self.tree.client_rect(node)
    }
    fn computed_style(&self, node: NodeId) -> Result<ComputedStyleSnapshot, LayoutReadError> {
        self.tree.computed_style(node)
    }
    fn scroll_position(&self, node: Option<NodeId>) -> (f64, f64) {
        self.tree.scroll_position(node)
    }
    fn scroll_to(&self, node: Option<NodeId>, x: f64, y: f64) -> Result<bool, LayoutReadError> {
        self.tree.scroll_to(node, x, y)
    }
    fn box_sizes(&self, node: NodeId) -> Result<Option<BoxSizes>, LayoutReadError> {
        self.tree.box_sizes(node)
    }
    fn image_state(&self, node: NodeId) -> Result<Option<ImageState>, LayoutReadError> {
        self.tree.image_state(node)
    }
    fn allows_adoption_from_main(&self, agent: &mut Agent, node: NodeId) -> JsResult<bool> {
        self.tree.allows_adoption_from_main(agent, node)
    }
    fn animations(&self) -> Option<Rc<RefCell<rustic_style::AnimationController>>> {
        self.tree.animations()
    }
    fn animations_changed(&self) {
        self.tree.animations_changed();
    }

    fn media_environment(&self) -> rustic_css::MediaEnvironment {
        self.tree.media_environment()
    }
}

/// An isolated world over a scripted document. Run script in it only
/// through [`ScriptedDocument::run_in_world`].
pub struct IsolatedWorld {
    agent: Agent,
    tree: Rc<ScriptTree>,
    key: u64,
}

impl fmt::Debug for IsolatedWorld {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IsolatedWorld")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl Drop for IsolatedWorld {
    fn drop(&mut self) {
        if let Ok(mut shared) = self.tree.shared_roots.try_borrow_mut() {
            shared.remove(&self.key);
        }
    }
}

impl IsolatedWorld {
    /// The world's key among the document's agents (never 0, the page's).
    pub fn key(&self) -> u64 {
        self.key
    }
}

impl<C: Clock> ScriptedDocument<C> {
    /// Create an isolated world over this document with a heap of
    /// `heap_bytes`: a separate agent and realm with the DOM bindings
    /// installed over the shared tree (no timers: worlds run when the host
    /// delivers an event). The world stops with the document.
    pub fn create_isolated_world(
        &mut self,
        heap_bytes: usize,
    ) -> Result<IsolatedWorld, ScriptStop> {
        self.check_alive()?;
        let tree = self.script_tree();
        let key = {
            let mut shared = tree.shared_roots.borrow_mut();
            let key = shared.keys().next_back().map_or(1, |last| last + 1).max(1);
            shared.insert(key, Vec::new());
            key
        };
        let mut agent = Agent::with_heap_limit(heap_bytes).map_err(|_| ScriptStop::OutOfMemory)?;
        agent.set_cancellation(Some(self.cancellation_token()));
        agent.set_can_block(false);
        agent.set_jit(rustic_js::JitConfig::browser_default());
        let world_tree = Rc::new(WorldTree {
            tree: Rc::clone(&tree),
            key,
        });
        let installed =
            dom_exception::install(&mut agent).and_then(|()| page::install(&mut agent, world_tree));
        let world = IsolatedWorld { agent, tree, key };
        installed.map_err(|_| ScriptStop::OutOfMemory)?;
        Ok(world)
    }

    /// Run `run` with the world's agent, publishing each side's wrapped
    /// nodes so neither collection destroys a node the other reaches. The
    /// layout is invalidated afterwards, since the world may have changed
    /// the tree.
    pub fn run_in_world<T>(
        &mut self,
        world: &mut IsolatedWorld,
        run: impl FnOnce(&mut Agent) -> T,
    ) -> Result<T, ScriptStop> {
        self.check_alive()?;
        let tree = self.script_tree();
        if !Rc::ptr_eq(&tree, &world.tree) {
            return Err(ScriptStop::DocumentCancelled);
        }
        let page_nodes =
            page::wrapped_nodes(self.page_agent()?).map_err(|_| ScriptStop::OutOfMemory)?;
        tree.shared_roots
            .borrow_mut()
            .insert(PAGE_AGENT, page_nodes);
        let result = run(&mut world.agent);
        let _ = page::flush_mutation_records(&mut world.agent);
        let world_nodes = page::wrapped_nodes(&world.agent).map_err(|_| ScriptStop::OutOfMemory)?;
        tree.shared_roots
            .borrow_mut()
            .insert(world.key, world_nodes);
        self.rendering_inputs_changed()?;
        Ok(result)
    }
}

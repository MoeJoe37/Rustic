use rustic_base::{DocumentId, NodeId};

use crate::storage::Arena;
use crate::{
    Attribute, DocumentType, DomError, DomString, Element, Node, NodeKind, ProcessingInstruction,
    QualifiedName, Walk,
};

mod adoption;
mod character_data;
mod invariants;
mod journal;
mod live;
mod slots;

pub use slots::{FlatWalk, SlotMap};
pub(crate) mod marking;
mod top_layer;

pub use journal::MutationEntry;

pub use live::{BoundaryPoint, IteratorState, LiveId, MAX_LIVE_ENTRIES};

pub use top_layer::TopLayer;

pub use invariants::InvariantViolation;

pub use adoption::Adopted;

/// Per-document limits, covering connected and detached nodes alike.
///
/// String accounting includes UTF-8 name bytes and UTF-16 text/attribute/doctype
/// bytes. It excludes allocator overhead/capacity and caller-owned input buffers.
#[derive(Clone, Copy, Debug)]
pub struct DocumentLimits {
    /// Maximum live nodes, including the protected document root.
    pub max_nodes: usize,
    /// Maximum parent-child edges from any tree root to a descendant.
    pub max_depth: usize,
    /// Maximum retained name/string payload bytes.
    pub max_data_bytes: usize,
}

impl Default for DocumentLimits {
    fn default() -> Self {
        Self {
            max_nodes: 100_000,
            max_depth: 256,
            max_data_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Document readiness from the HTML Standard's document lifecycle.
///
/// Readiness only moves forward: `Loading` → `Interactive` → `Complete`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ReadyState {
    /// A parser is still producing the document.
    Loading,
    /// Parsing finished; deferred work has not yet completed.
    Interactive,
    /// The document has fully loaded.
    Complete,
}

/// The document type and content type exposed by DOM bindings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DocumentFormat {
    /// An HTML document, typically from the HTML parser.
    Html,
    /// The XML document returned by the Document constructor.
    Xml,
    /// An XMLDocument returned by DOMImplementation.
    XmlDocument,
    /// An XMLDocument whose document element is XHTML.
    XhtmlDocument,
    /// An XMLDocument whose document element is SVG.
    SvgDocument,
}

impl DocumentFormat {
    /// MIME type initialized by the corresponding DOM factory.
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Html => "text/html",
            Self::Xml | Self::XmlDocument => "application/xml",
            Self::XhtmlDocument => "application/xhtml+xml",
            Self::SvgDocument => "image/svg+xml",
        }
    }
}

/// A lightweight DOM mutation recorded for incremental restyling.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StyleMutation {
    /// An attribute of `element` was set, changed or removed.
    Attribute {
        /// The element.
        element: NodeId,
        /// The attribute's local name.
        local: String,
    },
    /// Nodes were inserted into, removed from or moved within `parent`.
    Children {
        /// The parent node.
        parent: NodeId,
    },
    /// The data of a character-data node changed.
    Text {
        /// The character-data node.
        node: NodeId,
    },
    /// A broader change (shadow root, top layer, manual slot assignment)
    /// that requires restyling the full document.
    Everything,
}

const MAX_STYLE_MUTATIONS: usize = 128;

#[derive(Debug, Default)]
struct StyleMutationLog {
    enabled: bool,
    entries: std::collections::VecDeque<(u64, StyleMutation)>,
    base_revision: u64,
}

/// Cached first-in-tree-order `id -> NodeId` index for
/// [`Document::get_element_by_id`], invalidated automatically whenever
/// `mutation_revision` advances.
#[derive(Debug)]
struct IdIndex {
    revision: u64,
    map: std::collections::HashMap<Vec<u16>, NodeId>,
}

/// Sole owner of an arena and its tree links; it is deliberately not `Clone`.
///
/// Checked moves operate within one document; [`Self::clone_node`] copies within
/// a document and [`Self::adopt_node`] moves a subtree between documents. An
/// optional journal ([`Self::set_mutation_journal`]) records the facts mutation
/// observers need; observers themselves live in the binding layer.
#[derive(Debug)]
pub struct Document {
    arena: Arena,
    root: NodeId,
    limits: DocumentLimits,
    ready_state: ReadyState,
    format: DocumentFormat,
    child_revision: u64,
    mutation_revision: u64,
    journal: Option<Vec<MutationEntry>>,
    journal_character_data: bool,
    style_log: StyleMutationLog,
    /// Controls the HTML parser associated with its form element pointer.
    form_associations: Vec<(NodeId, NodeId)>,
    /// Live ranges and node iterators that mutations update.
    live_set: live::LiveSet,
    /// Modal dialogs and showing popovers, bottom first.
    top_layer: Vec<(NodeId, TopLayer)>,
    shadow_roots: usize,
    manual_slots: std::collections::HashMap<NodeId, Vec<NodeId>>,
    manual_owners: std::collections::HashMap<NodeId, NodeId>,
    id_index: std::sync::Mutex<Option<IdIndex>>,
}

impl Document {
    /// Create a script-style document, which is `Complete` from the start.
    ///
    /// The root is charged against the node limit.
    pub fn new(limits: DocumentLimits) -> Result<Self, DomError> {
        Self::new_with_format(limits, DocumentFormat::Html)
    }

    /// Create a complete, empty document with the given format.
    pub fn new_with_format(
        limits: DocumentLimits,
        format: DocumentFormat,
    ) -> Result<Self, DomError> {
        let mut document = Self::with_ready_state(limits, ReadyState::Complete)?;
        document.format = format;
        Ok(document)
    }

    /// The document's HTML/XML type and content type.
    pub fn format(&self) -> DocumentFormat {
        self.format
    }

    /// Whether the document applies HTML case folding to DOM names.
    pub fn is_html(&self) -> bool {
        self.format == DocumentFormat::Html
    }

    /// Create a document for a parser to fill, starting in `Loading`.
    pub fn new_for_parsing(limits: DocumentLimits) -> Result<Self, DomError> {
        Self::with_ready_state(limits, ReadyState::Loading)
    }

    fn with_ready_state(limits: DocumentLimits, ready_state: ReadyState) -> Result<Self, DomError> {
        let mut arena = Arena::new(limits.max_nodes, limits.max_data_bytes)?;
        let root = arena.insert(NodeKind::Document)?;
        Ok(Self {
            arena,
            root,
            limits,
            ready_state,
            format: DocumentFormat::Html,
            child_revision: 0,
            mutation_revision: 0,
            journal: None,
            journal_character_data: true,
            style_log: StyleMutationLog::default(),
            form_associations: Vec::new(),
            live_set: live::LiveSet::default(),
            top_layer: Vec::new(),
            shadow_roots: 0,
            manual_slots: std::collections::HashMap::new(),
            manual_owners: std::collections::HashMap::new(),
            id_index: std::sync::Mutex::new(None),
        })
    }

    /// Look up the first element in tree order beneath `root` whose no-namespace
    /// `id` attribute equals `id` (DOM `NonElementParentNode.getElementById`).
    ///
    /// For document-root lookups (`root == self.root()`), builds and reuses a
    /// `mutation_revision`-keyed `HashMap` index so repeated lookups are O(1).
    pub fn get_element_by_id(
        &self,
        root: NodeId,
        id: &DomString,
    ) -> Result<Option<NodeId>, DomError> {
        let sought = id.as_units();
        if sought.is_empty() {
            return Ok(None);
        }
        if root == self.root && self.mutation_revision != u64::MAX {
            let mut guard = self.id_index.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(index) = guard.as_ref() {
                if index.revision == self.mutation_revision {
                    return Ok(index.map.get(sought).copied());
                }
            }
            let mut map = std::collections::HashMap::new();
            for (node_id, _) in self.walk(self.root)?.skip(1) {
                let node = self.node(node_id)?;
                if let NodeKind::Element(element) = node.kind() {
                    for attr in element.attributes() {
                        let name = attr.name();
                        if name.namespace().is_none()
                            && name.local() == "id"
                            && !attr.value().as_units().is_empty()
                        {
                            map.entry(attr.value().as_units().to_vec())
                                .or_insert(node_id);
                            break;
                        }
                    }
                }
            }
            let found = map.get(sought).copied();
            *guard = Some(IdIndex {
                revision: self.mutation_revision,
                map,
            });
            return Ok(found);
        }
        for (node_id, _) in self.walk(root)?.skip(1) {
            let node = self.node(node_id)?;
            if let NodeKind::Element(element) = node.kind() {
                for attr in element.attributes() {
                    let name = attr.name();
                    if name.namespace().is_none()
                        && name.local() == "id"
                        && attr.value().as_units() == sought
                    {
                        return Ok(Some(node_id));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Current readiness.
    pub fn ready_state(&self) -> ReadyState {
        self.ready_state
    }

    /// Move readiness forward. Staying put or going back fails with `InvalidState`.
    ///
    /// Skipping `Interactive` is allowed, as when a parser is aborted.
    pub fn advance_ready_state(&mut self, next: ReadyState) -> Result<(), DomError> {
        if next <= self.ready_state {
            return Err(DomError::InvalidState);
        }
        self.ready_state = next;
        Ok(())
    }

    /// The limits this document was created with.
    pub fn limits(&self) -> DocumentLimits {
        self.limits
    }

    /// Process-local identity, also embedded in all node handles.
    pub fn id(&self) -> DocumentId {
        self.arena.id()
    }
    /// The document's permanent root.
    pub fn root(&self) -> NodeId {
        self.root
    }
    /// Current live node count, including root and detached nodes.
    pub fn node_count(&self) -> usize {
        self.arena.node_count()
    }
    /// Currently accounted string/name payload bytes.
    pub fn data_bytes(&self) -> usize {
        self.arena.data_bytes()
    }
    /// Immutable access after validating document, slot, generation and occupancy.
    pub fn node(&self, id: NodeId) -> Result<&Node, DomError> {
        self.arena.get(id)
    }

    /// Whether the node's shadow-including root is this document.
    pub fn is_connected(&self, id: NodeId) -> bool {
        let mut current = Some(id);
        while let Some(id) = current {
            if id == self.root {
                return true;
            }
            let Ok(node) = self.node(id) else {
                return false;
            };
            current = node.parent().or_else(|| node.shadow_host());
        }
        false
    }

    /// Create an unattached element without normalizing the supplied parsed name.
    pub fn create_element(&mut self, name: QualifiedName) -> Result<NodeId, DomError> {
        self.create_element_with_is(name, None)
    }

    /// Create an unattached element with an immutable customized built-in name.
    pub fn create_element_with_is(
        &mut self,
        name: QualifiedName,
        custom_is: Option<DomString>,
    ) -> Result<NodeId, DomError> {
        self.arena
            .insert(NodeKind::Element(Element::new(name, custom_is)))
    }

    /// Record that the element was explicitly created without a registry.
    pub fn keep_element_registry_null(&mut self, id: NodeId) -> Result<(), DomError> {
        self.element(id)?;
        self.element_mut(id).rare_mut().keep_registry_null = true;
        Ok(())
    }

    /// Mark a successfully constructed custom element as form-associated.
    pub fn mark_form_associated(&mut self, id: NodeId) -> Result<(), DomError> {
        self.element(id)?;
        self.element_mut(id).rare_mut().form_associated = true;
        Ok(())
    }

    /// Attach an empty shadow root to `host`, as `attachShadow` does.
    ///
    /// The host must be an HTML element that may host a shadow root: a valid
    /// custom element name or one of `article`, `aside`, `blockquote`,
    /// `body`, `div`, `footer`, `h1`–`h6`, `header`, `main`, `nav`, `p`,
    /// `section` and `span` (`WrongNodeKind` otherwise). An element has at
    /// most one shadow root (`InvalidHierarchy`). Like template contents, the
    /// shadow root is a separate tree root: not a child, skipped by
    /// [`Self::walk`] of the host, never inserted, detached or destroyed on
    /// its own, and destroyed with its host.
    pub fn attach_shadow(
        &mut self,
        host: NodeId,
        mode: crate::ShadowRootMode,
    ) -> Result<NodeId, DomError> {
        self.attach_shadow_with_options(host, crate::ShadowRootOptions::new(mode))
    }

    /// Attach a shadow root, or claim and clear a same-mode declarative root.
    pub fn attach_shadow_with_options(
        &mut self,
        host: NodeId,
        options: crate::ShadowRootOptions,
    ) -> Result<NodeId, DomError> {
        let element = self.element(host)?;
        if element.name.namespace() != Some(crate::HTML_NAMESPACE)
            || !can_host_shadow(element.name.local())
        {
            return Err(DomError::WrongNodeKind);
        }
        if let Some((root, existing)) = element.shadow_root_entry() {
            if !existing.declarative || options.declarative || existing.mode != options.mode {
                return Err(DomError::InvalidHierarchy);
            }
            self.replace_children_with_text(root, DomString::from(""))?;
            self.element_mut(host).rare_mut().shadow_root = Some((
                root,
                crate::ShadowRootOptions {
                    declarative: false,
                    ..existing
                },
            ));
            self.note_mutation();
            self.record_style_mutation(StyleMutation::Everything);
            return Ok(root);
        }
        let root = self.arena.insert(NodeKind::DocumentFragment)?;
        self.live_mut(root).shadow_host = Some(host);
        self.element_mut(host).rare_mut().shadow_root = Some((root, options));
        self.shadow_roots += 1;
        self.note_mutation();
        self.record_style_mutation(StyleMutation::Everything);
        Ok(root)
    }

    /// Create and associate the empty contents fragment of an HTML `template`.
    ///
    /// The fragment is a separate tree root: it is not a child, is skipped by
    /// [`Self::walk`] of the template, cannot be inserted, detached or destroyed
    /// on its own, and is destroyed together with its template element.
    pub fn create_template_contents(&mut self, template: NodeId) -> Result<NodeId, DomError> {
        let element = self.element(template)?;
        if element.name.namespace() != Some(crate::HTML_NAMESPACE)
            || element.name.local() != "template"
        {
            return Err(DomError::WrongNodeKind);
        }
        if element.template_contents().is_some() {
            return Err(DomError::InvalidHierarchy);
        }
        let fragment = self.arena.insert(NodeKind::DocumentFragment)?;
        self.live_mut(fragment).template_host = Some(template);
        self.element_mut(template).rare_mut().template_contents = Some(fragment);
        Ok(fragment)
    }

    /// Create an empty, free-standing document fragment.
    ///
    /// Unlike template contents it has no host: it can be destroyed or adopted
    /// on its own. Inserting it moves its children and leaves it empty.
    pub fn create_document_fragment(&mut self) -> Result<NodeId, DomError> {
        self.arena.insert(NodeKind::DocumentFragment)
    }

    /// Create an unattached processing instruction.
    ///
    /// The target must be an XML `Name` (`InvalidName`) and the data must not
    /// contain `?>` (`InvalidCharacterData`), as for `createProcessingInstruction`.
    pub fn create_processing_instruction(
        &mut self,
        target: &str,
        data: impl Into<DomString>,
    ) -> Result<NodeId, DomError> {
        if !crate::name::is_xml_name(target) {
            return Err(DomError::InvalidName);
        }
        let data = data.into();
        if contains_units(data.as_units(), "?>") {
            return Err(DomError::InvalidCharacterData);
        }
        self.arena
            .insert(NodeKind::ProcessingInstruction(ProcessingInstruction {
                target: target.into(),
                data,
            }))
    }

    /// Create an unattached CDATA section; `]]>` fails with `InvalidCharacterData`.
    pub fn create_cdata_section(
        &mut self,
        value: impl Into<DomString>,
    ) -> Result<NodeId, DomError> {
        let value = value.into();
        if contains_units(value.as_units(), "]]>") {
            return Err(DomError::InvalidCharacterData);
        }
        self.arena.insert(NodeKind::CdataSection(value))
    }

    /// Create unattached text, preserving UTF-16 code units.
    pub fn create_text(&mut self, value: impl Into<DomString>) -> Result<NodeId, DomError> {
        self.arena.insert(NodeKind::Text(value.into()))
    }

    /// Create an unattached comment.
    pub fn create_comment(&mut self, value: impl Into<DomString>) -> Result<NodeId, DomError> {
        self.arena.insert(NodeKind::Comment(value.into()))
    }

    /// Create an unattached document type declaration.
    pub fn create_doctype(&mut self, value: DocumentType) -> Result<NodeId, DomError> {
        self.arena.insert(NodeKind::DocumentType(Box::new(value)))
    }

    /// Version of the document's child links for a transient positional index.
    /// Returns `None` if the counter has saturated and caching must stop.
    pub fn child_revision(&self) -> Option<u64> {
        (self.child_revision != u64::MAX).then_some(self.child_revision)
    }

    /// Version of tree links and content, for consumers of a document snapshot.
    /// Returns `None` after saturation, when snapshots cannot be reused.
    pub fn mutation_revision(&self) -> Option<u64> {
        (self.mutation_revision != u64::MAX).then_some(self.mutation_revision)
    }

    /// Enable or disable recording lightweight [`StyleMutation`] entries for
    /// incremental restyling. Turning logging on clears prior entries and
    /// sets the base revision to the current [`Self::mutation_revision`].
    pub fn set_style_mutation_log(&mut self, enabled: bool) {
        self.style_log.entries.clear();
        self.style_log.enabled = enabled;
        self.style_log.base_revision = self.mutation_revision;
    }

    /// Whether lightweight style mutations are being recorded.
    pub fn style_mutation_log_enabled(&self) -> bool {
        self.style_log.enabled
    }

    /// Mutations recorded strictly after `since_revision`, or `None` if the
    /// log is disabled, saturated, or older entries were dropped.
    pub fn style_mutations_since(
        &self,
        since_revision: u64,
    ) -> Option<impl Iterator<Item = &StyleMutation>> {
        if self.mutation_revision == u64::MAX || since_revision > self.mutation_revision {
            return None;
        }
        let empty = since_revision == self.mutation_revision;
        if !empty && (!self.style_log.enabled || since_revision < self.style_log.base_revision) {
            return None;
        }
        let limit = if empty { 0 } else { usize::MAX };
        Some(
            self.style_log
                .entries
                .iter()
                .take(limit)
                .filter(move |(rev, _)| *rev > since_revision)
                .map(|(_, mutation)| mutation),
        )
    }

    fn note_mutation(&mut self) {
        self.mutation_revision = self.mutation_revision.saturating_add(1);
    }

    fn note_child_change(&mut self) {
        self.child_revision = self.child_revision.saturating_add(1);
        self.note_mutation();
    }

    fn record_style_mutation(&mut self, mutation: StyleMutation) {
        if !self.style_log.enabled {
            return;
        }
        if self.style_log.entries.len() >= MAX_STYLE_MUTATIONS {
            if let Some((dropped_rev, _)) = self.style_log.entries.pop_front() {
                self.style_log.base_revision = self.style_log.base_revision.max(dropped_rev);
            }
        }
        if self.style_log.entries.try_reserve(1).is_err() {
            self.style_log.entries.clear();
            self.style_log.base_revision = self.mutation_revision;
            return;
        }
        self.style_log
            .entries
            .push_back((self.mutation_revision, mutation));
    }

    /// Visit direct children in order, without copying IDs or allocating a stack.
    pub fn children(&self, parent: NodeId) -> Result<impl Iterator<Item = NodeId> + '_, DomError> {
        Ok(std::iter::successors(
            self.node(parent)?.first_child(),
            move |id| self.node(*id).expect("validated child link").next_sibling(),
        ))
    }

    /// Walk an attached or detached subtree in preorder, including its root.
    ///
    /// Template contents are separate roots and are not visited; use
    /// [`crate::Element::template_contents`] to walk them explicitly.
    pub fn walk(&self, root: NodeId) -> Result<Walk<'_>, DomError> {
        self.node(root)?;
        Ok(Walk::new(self, root))
    }

    /// Move a node to the end of a parent's children after full validation.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        self.insert_before(parent, child, None)
    }

    /// Replace the children of an element or fragment with a single text node.
    /// An empty value detaches all children. Removed nodes retain their identity.
    pub fn replace_children_with_text(
        &mut self,
        parent: NodeId,
        value: DomString,
    ) -> Result<(), DomError> {
        if !matches!(
            self.node(parent)?.kind(),
            NodeKind::Element(_) | NodeKind::DocumentFragment
        ) {
            return Err(DomError::WrongNodeKind);
        }
        // DOM "replace all": one record lists every removed child and the text.
        let entry = if self.reserve_journal(1)? {
            let mut removed = Vec::new();
            let count = self.children(parent)?.count();
            removed
                .try_reserve_exact(count)
                .map_err(|_| DomError::AllocationFailed)?;
            removed.extend(self.children(parent)?);
            let mut added = Vec::new();
            added
                .try_reserve_exact(1)
                .map_err(|_| DomError::AllocationFailed)?;
            Some((removed, added))
        } else {
            None
        };
        // Append first, so any budget or depth failure preserves every original child.
        let replacement = if value.as_units().is_empty() {
            None
        } else {
            let node = self.create_text(value)?;
            // The DOM suppresses observers for the inner insertion.
            let journal = self.journal.take();
            let result = self.append_child(parent, node);
            self.journal = journal;
            if let Err(error) = result {
                self.destroy_unchecked(node);
                return Err(error);
            }
            Some(node)
        };
        while let Some(child) = self
            .live(parent)
            .first_child()
            .filter(|id| Some(*id) != replacement)
        {
            self.unlink(child);
        }
        if let Some((removed, mut added)) = entry {
            added.extend(replacement);
            if !removed.is_empty() || !added.is_empty() {
                self.push_reserved(MutationEntry::ChildList {
                    target: parent,
                    connected: self.is_connected(parent),
                    added,
                    removed,
                    previous: None,
                    next: None,
                });
            }
        }
        Ok(())
    }

    /// Move a node before a direct child, or append when `before` is absent.
    ///
    /// When `child` is a document fragment (including template contents), its
    /// children move instead, in order, and the fragment stays behind empty.
    /// All hierarchy, cycle, reference, and depth checks happen before unlinking,
    /// so a rejected fragment insertion moves none of its children. This
    /// low-level operation has no browser callbacks; with the journal enabled it
    /// records the DOM's removal and insertion records, even for a move that
    /// leaves the node where it was.
    pub fn insert_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        before: Option<NodeId>,
    ) -> Result<(), DomError> {
        let parent_node = self.node(parent)?;
        let child_node = self.node(child)?;
        if !matches!(
            parent_node.kind(),
            NodeKind::Document | NodeKind::Element(_) | NodeKind::DocumentFragment
        ) {
            return Err(DomError::InvalidHierarchy);
        }
        // DOM "ensure pre-insert validity" order: host-including ancestors
        // (hopping from template contents to their template) before the reference.
        // A child with no children and no template contents can only be its own
        // ancestor, so hopping is skipped; this keeps the parser's insertion of a
        // fresh template into nested contents linear instead of quadratic.
        if child_node.shadow_host().is_some() {
            return Err(DomError::InvalidHierarchy);
        }
        let child_is_leaf = child_node.first_child().is_none()
            && !matches!(child_node.kind(), NodeKind::Element(element)
                if element.owned_roots().next().is_some());
        let mut depth = 0usize;
        let mut in_parent_tree = true;
        let mut ancestor = Some(parent);
        while let Some(id) = ancestor {
            if id == child {
                return Err(DomError::Cycle);
            }
            let node = self.node(id)?;
            ancestor = match node.parent() {
                Some(next) => {
                    depth += usize::from(in_parent_tree);
                    Some(next)
                }
                None if child_is_leaf => None,
                None => {
                    in_parent_tree = false;
                    node.owner_host()
                }
            };
        }
        if let Some(reference) = before {
            if self.node(reference)?.parent() != Some(parent) {
                return Err(DomError::InvalidReference);
            }
        }
        // Step 4: a document node is never insertable. A connected parent
        // already failed the ancestor check above with `Cycle`.
        if child == self.root {
            return Err(DomError::ProtectedRoot);
        }
        let fragment = matches!(child_node.kind(), NodeKind::DocumentFragment);
        let mut moved = Vec::new();
        if fragment {
            let count = self.children(child)?.count();
            moved
                .try_reserve_exact(count)
                .map_err(|_| DomError::AllocationFailed)?;
            moved.extend(self.children(child)?);
        } else {
            moved
                .try_reserve_exact(1)
                .map_err(|_| DomError::AllocationFailed)?;
            moved.push(child);
        }
        for &id in &moved {
            if matches!(self.live(id).kind(), NodeKind::DocumentType(_)) && parent != self.root {
                return Err(DomError::InvalidHierarchy);
            }
        }
        // A fragment's children land one level shallower than in the fragment.
        // The cached bound decides most insertions in constant time; only a
        // bound that would fail is replaced by the exact height (TD-03).
        if !moved.is_empty() {
            let max_depth = self.limits.max_depth;
            let fits = |height: usize| {
                let height = if fragment {
                    height.saturating_sub(1)
                } else {
                    height
                };
                depth
                    .checked_add(1)
                    .and_then(|depth| depth.checked_add(height))
                    .is_some_and(|depth| depth <= max_depth)
            };
            let bound = usize::try_from(self.live(child).height_bound).unwrap_or(usize::MAX);
            if !fits(bound) {
                let exact = self.refresh_height(child)?;
                if !fits(exact) {
                    return Err(DomError::DepthLimit);
                }
            }
        }
        let before = if before == Some(child) {
            self.live(child).next_sibling()
        } else {
            before
        };
        if parent == self.root {
            self.validate_document_order(&moved, before)?;
        }
        let entries = self.insertion_entries(parent, child, fragment, &moved, before)?;
        let child_node = self.live(child);
        if !fragment && child_node.parent() == Some(parent) && child_node.next_sibling() == before {
            entries
                .into_iter()
                .flatten()
                .for_each(|entry| self.push_reserved(entry));
            // The DOM still removes and inserts the node: ranges inside it
            // move to its parent.
            self.live_before_remove(child, parent);
            self.live_after_insert(parent, child);
            return Ok(());
        }
        for entry in entries.into_iter().flatten() {
            self.push_reserved(entry);
        }

        for id in moved {
            self.unlink(id);
            self.link_before(parent, id, before);
        }
        Ok(())
    }

    /// Replace `child` of `parent` with `node`, as DOM `replaceChild` does.
    ///
    /// `node` is validated like an insertion before `child` (for the
    /// document node, after `child` leaves, so its one-element and
    /// one-doctype rules see the final children); a failure leaves the tree
    /// unchanged. With the journal enabled this records the DOM's entries: a
    /// removal from `node`'s old parent (or the emptying of a fragment), then
    /// one entry listing the inserted nodes and `child` as removed. When
    /// `node` is `child` the tree is unchanged and the second entry lists only
    /// the insertion, as engines and WPT expect.
    pub fn replace_child(
        &mut self,
        parent: NodeId,
        node: NodeId,
        child: NodeId,
    ) -> Result<(), DomError> {
        self.node(node)?;
        // DOM "ensure replace validity" steps 1-3: the parent's kind, then a
        // cycle through host-including ancestors, then `child`'s parent.
        if !matches!(
            self.node(parent)?.kind(),
            NodeKind::Document | NodeKind::Element(_) | NodeKind::DocumentFragment
        ) {
            return Err(DomError::InvalidHierarchy);
        }
        let mut ancestor = Some(parent);
        while let Some(id) = ancestor {
            if id == node {
                return Err(DomError::Cycle);
            }
            let current = self.node(id)?;
            ancestor = current.parent().or_else(|| current.owner_host());
        }
        if self.node(child)?.parent() != Some(parent) {
            return Err(DomError::InvalidReference);
        }
        let mut reference = self.live(child).next_sibling();
        if reference == Some(node) {
            reference = self.live(node).next_sibling();
        }
        let mut previous = self.live(child).previous_sibling();
        if previous == Some(node) {
            previous = self.live(node).previous_sibling();
        }
        let fragment = matches!(self.live(node).kind(), NodeKind::DocumentFragment);
        let recording = self.reserve_journal(2)?;
        let (moved, first) = if recording {
            let mut moved = Vec::new();
            if fragment {
                let count = self.children(node)?.count();
                moved
                    .try_reserve_exact(count)
                    .map_err(|_| DomError::AllocationFailed)?;
                moved.extend(self.children(node)?);
            } else {
                moved
                    .try_reserve_exact(1)
                    .map_err(|_| DomError::AllocationFailed)?;
                moved.push(node);
            }
            let old = self.live(node);
            let first = match (fragment, old.parent()) {
                (true, _) if !moved.is_empty() => Some(MutationEntry::ChildList {
                    target: node,
                    connected: self.is_connected(node),
                    added: Vec::new(),
                    removed: journal::nodes(&moved)?,
                    previous: None,
                    next: None,
                }),
                // Adoption removes `node` from its old parent first, even
                // when `node` is `child`.
                (false, Some(old_parent)) => Some(MutationEntry::ChildList {
                    target: old_parent,
                    connected: self.is_connected(old_parent),
                    added: Vec::new(),
                    removed: journal::nodes(&moved)?,
                    previous: old.previous_sibling(),
                    next: old.next_sibling(),
                }),
                _ => None,
            };
            (moved, first)
        } else {
            (Vec::new(), None)
        };
        // A child that the adoption already removed is not listed again.
        let removed = if !recording {
            None
        } else if node == child {
            Some(Vec::new())
        } else {
            Some(journal::nodes(&[child])?)
        };
        // The DOM suppresses observers for the steps below and queues the
        // combined record itself.
        let log = self.journal.take();
        let result = if node == child {
            self.live_before_remove(child, parent);
            self.live_after_insert(parent, child);
            Ok(())
        } else if parent == self.root || !self.live_set.is_empty() {
            // The DOM removes `child` before inserting `node` (which live
            // ranges observe); a rejected insertion puts both back.
            let saved = (!self.live_set.is_empty()).then(|| self.live_set.clone());
            self.unlink(child);
            let inserted = self.insert_before(parent, node, reference);
            if inserted.is_err() {
                self.link_before(parent, child, reference);
                if let Some(saved) = saved {
                    self.live_set = saved;
                }
            }
            inserted
        } else {
            self.insert_before(parent, node, Some(child)).map(|()| {
                self.unlink(child);
            })
        };
        self.journal = log;
        result?;
        if let Some(removed) = removed {
            if let Some(entry) = first {
                self.push_reserved(entry);
            }
            self.push_reserved(MutationEntry::ChildList {
                target: parent,
                connected: self.is_connected(parent),
                added: moved,
                removed,
                previous,
                next: reference,
            });
        }
        Ok(())
    }

    /// Record that the HTML parser associated `control` with `form` through
    /// its form element pointer, for a control that is not the form's
    /// descendant (`<table><form><tr><td><input>`). Moving the control
    /// drops the association.
    pub fn associate_parser_form(&mut self, control: NodeId, form: NodeId) -> Result<(), DomError> {
        self.element(control)?;
        self.element(form)?;
        self.form_associations
            .try_reserve(1)
            .map_err(|_| DomError::AllocationFailed)?;
        self.form_associations.retain(|&(id, _)| id != control);
        self.form_associations.push((control, form));
        Ok(())
    }

    /// The form the parser associated with `control`, while both are live.
    pub fn parser_form(&self, control: NodeId) -> Option<NodeId> {
        self.form_associations
            .iter()
            .find(|&&(id, form)| id == control && self.node(form).is_ok())
            .map(|&(_, form)| form)
    }

    /// The removal and insertion records for a validated [`Self::insert_before`].
    fn insertion_entries(
        &mut self,
        parent: NodeId,
        child: NodeId,
        fragment: bool,
        moved: &[NodeId],
        before: Option<NodeId>,
    ) -> Result<[Option<MutationEntry>; 2], DomError> {
        if moved.is_empty() || !self.reserve_journal(2)? {
            return Ok([None, None]);
        }
        let node = self.live(child);
        let removal = match (fragment, node.parent()) {
            (true, _) => Some(MutationEntry::ChildList {
                target: child,
                connected: self.is_connected(child),
                added: Vec::new(),
                removed: journal::nodes(moved)?,
                previous: None,
                next: None,
            }),
            (false, Some(old)) => Some(MutationEntry::ChildList {
                target: old,
                connected: self.is_connected(old),
                added: Vec::new(),
                removed: journal::nodes(moved)?,
                previous: node.previous_sibling(),
                next: node.next_sibling(),
            }),
            (false, None) => None,
        };
        // The sibling before the insertion point once `child` has been removed.
        let mut previous = match before {
            Some(id) => self.live(id).previous_sibling(),
            None => self.live(parent).last_child(),
        };
        if !fragment && previous == Some(child) {
            previous = self.live(child).previous_sibling();
        }
        let insertion = MutationEntry::ChildList {
            target: parent,
            connected: self.is_connected(parent),
            added: journal::nodes(moved)?,
            removed: Vec::new(),
            previous,
            next: before,
        };
        Ok([removal, Some(insertion)])
    }

    /// Unchecked link of a detached node before `before` (or last).
    fn link_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        self.note_child_change();
        self.record_style_mutation(StyleMutation::Children { parent });
        let previous = before
            .map(|id| self.live(id).previous_sibling())
            .unwrap_or_else(|| self.live(parent).last_child());
        if let Some(id) = previous {
            self.live_mut(id).next_sibling = Some(child);
        } else {
            self.live_mut(parent).first_child = Some(child);
        }
        if let Some(id) = before {
            self.live_mut(id).previous_sibling = Some(child);
        } else {
            self.live_mut(parent).last_child = Some(child);
        }
        let node = self.live_mut(child);
        node.parent = Some(parent);
        node.previous_sibling = previous;
        node.next_sibling = before;
        self.raise_height_bounds(parent, child);
        self.live_after_insert(parent, child);
    }

    /// Raise the cached height bounds of `parent` and its ancestors after
    /// `child` was linked under it. Stops at the first ancestor whose bound
    /// already covers the new subtree, so the cost is at most the depth.
    fn raise_height_bounds(&mut self, parent: NodeId, child: NodeId) {
        let mut height = self.live(child).height_bound.saturating_add(1);
        let mut current = Some(parent);
        while let Some(id) = current {
            let node = self.live_mut(id);
            if node.height_bound >= height {
                break;
            }
            node.height_bound = height;
            height = height.saturating_add(1);
            current = node.parent;
        }
    }

    /// Recompute the exact subtree heights below `root` (inclusive) and
    /// return the root's. Linear in the subtree; called only when the cached
    /// bound would reject an insertion, and leaves every bound in the subtree
    /// exact, so a repeated check of the same subtree is constant time.
    fn refresh_height(&mut self, root: NodeId) -> Result<usize, DomError> {
        let count = self.walk(root)?.count();
        let mut order = Vec::new();
        order
            .try_reserve_exact(count)
            .map_err(|_| DomError::AllocationFailed)?;
        order.extend(self.walk(root)?.map(|(id, _)| id));
        for &id in &order {
            self.live_mut(id).height_bound = 0;
        }
        // Reverse preorder visits every node after all of its descendants.
        for &id in order.iter().skip(1).rev() {
            let height = self.live(id).height_bound.saturating_add(1);
            let parent = self
                .live(id)
                .parent()
                .expect("non-root walk node has a parent");
            let node = self.live_mut(parent);
            node.height_bound = node.height_bound.max(height);
        }
        Ok(usize::try_from(self.live(root).height_bound).unwrap_or(usize::MAX))
    }

    /// Disconnect a subtree while preserving all node IDs and accounted payload.
    pub fn detach(&mut self, node: NodeId) -> Result<(), DomError> {
        if node == self.root {
            return Err(DomError::ProtectedRoot);
        }
        let current = self.node(node)?;
        if current.owner_host().is_some() {
            return Err(DomError::InvalidHierarchy);
        }
        if let Some(parent) = current.parent() {
            let (previous, next) = (current.previous_sibling(), current.next_sibling());
            if self.reserve_journal(1)? {
                let entry = MutationEntry::ChildList {
                    target: parent,
                    connected: self.is_connected(parent),
                    added: Vec::new(),
                    removed: journal::nodes(&[node])?,
                    previous,
                    next,
                };
                self.push_reserved(entry);
            }
        }
        self.unlink(node);
        Ok(())
    }

    /// Permanently destroy a subtree and invalidate every ID within it.
    ///
    /// This explicit engine operation must not be used as future JS-visible DOM
    /// removal: detached nodes can remain reachable from script. No recursion or
    /// depth-sized temporary stack is needed to destroy a deeply nested tree.
    pub fn destroy_subtree(&mut self, root: NodeId) -> Result<(), DomError> {
        if root == self.root {
            return Err(DomError::ProtectedRoot);
        }
        if self.node(root)?.owner_host().is_some() {
            return Err(DomError::InvalidHierarchy);
        }
        self.destroy_unchecked(root);
        Ok(())
    }

    /// Destroy any non-root subtree, including template contents, iteratively.
    fn destroy_unchecked(&mut self, root: NodeId) {
        self.unlink(root);
        let mut current = root;
        loop {
            // Splice template contents and shadow roots in as final children
            // so the same allocation-free walk destroys arbitrarily nested
            // owned trees.
            let owned = match &mut self.live_mut(current).kind {
                NodeKind::Element(element) => match element.rare.as_mut() {
                    Some(rare) => [
                        rare.template_contents.take(),
                        rare.shadow_root.take().map(|(id, _)| id),
                    ],
                    None => [None, None],
                },
                _ => [None, None],
            };
            self.shadow_roots -= usize::from(owned[1].is_some());
            for fragment in owned.into_iter().flatten() {
                self.link_last_child(current, fragment);
            }
            if let Some(child) = self.live(current).first_child() {
                current = child;
                continue;
            }
            let parent = self.live(current).parent();
            self.unlink(current);
            self.forget_manual_slot(current);
            self.forget_manual_assignee(current);
            self.arena.remove_detached_leaf(current);
            if current == root {
                break;
            }
            current = parent.expect("non-root destruction node has parent");
        }
    }

    /// Set an attribute by expanded name; replacement keeps its insertion order.
    pub fn set_attribute(
        &mut self,
        id: NodeId,
        name: QualifiedName,
        value: impl Into<DomString>,
    ) -> Result<Option<DomString>, DomError> {
        let element = self.element(id)?;
        let position = element
            .attributes
            .iter()
            .position(|attribute| attribute.name.same_expanded_name(&name));
        let old_bytes = position
            .map(|index| element.attributes[index].data_bytes())
            .transpose()?
            .unwrap_or(0);
        let attribute = Attribute {
            name,
            value: value.into(),
        };
        let changed = position.is_none_or(|index| element.attributes[index] != attribute);
        let entry = if self.reserve_journal(1)? {
            let element = self.element(id)?;
            let old_value = position
                .map(|index| journal::copy_string(&element.attributes[index].value))
                .transpose()?;
            Some(MutationEntry::Attribute {
                target: id,
                name: attribute.name.clone(),
                old_value,
                new_value: Some(journal::copy_string(&attribute.value)?),
            })
        } else {
            None
        };
        let attribute_bytes = attribute.data_bytes()?;
        let bytes = self
            .node(id)?
            .data_bytes
            .checked_sub(old_bytes)
            .and_then(|bytes| bytes.checked_add(attribute_bytes))
            .ok_or(DomError::DataLimit)?;
        if position.is_none() {
            self.element_mut(id)
                .attributes
                .try_reserve(1)
                .map_err(|_| DomError::AllocationFailed)?;
        }
        self.arena.resize_data(id, bytes)?;
        if changed {
            self.note_mutation();
            if self.style_log.enabled {
                let local = attribute.name.local().to_owned();
                self.record_style_mutation(StyleMutation::Attribute { element: id, local });
            }
        }
        if let Some(entry) = entry {
            self.push_reserved(entry);
        }
        let attributes = &mut self.element_mut(id).attributes;
        Ok(if let Some(index) = position {
            Some(std::mem::replace(&mut attributes[index], attribute).value)
        } else {
            attributes.push(attribute);
            None
        })
    }

    /// Remove an attribute by namespace/local name, returning its previous value.
    pub fn remove_attribute(
        &mut self,
        id: NodeId,
        namespace: Option<&str>,
        local: &str,
    ) -> Result<Option<DomString>, DomError> {
        let namespace = namespace.filter(|value| !value.is_empty());
        let element = self.element(id)?;
        let Some(index) = element.attributes.iter().position(|attribute| {
            attribute.name.namespace() == namespace && attribute.name.local() == local
        }) else {
            return Ok(None);
        };
        let bytes = self.node(id)?.data_bytes - element.attributes[index].data_bytes()?;
        let entry = if self.reserve_journal(1)? {
            let attribute = &self.element(id)?.attributes[index];
            Some(MutationEntry::Attribute {
                target: id,
                name: attribute.name.clone(),
                old_value: Some(journal::copy_string(&attribute.value)?),
                new_value: None,
            })
        } else {
            None
        };
        self.arena.resize_data(id, bytes)?;
        self.note_mutation();
        if self.style_log.enabled {
            self.record_style_mutation(StyleMutation::Attribute {
                element: id,
                local: local.to_owned(),
            });
        }
        if let Some(entry) = entry {
            self.push_reserved(entry);
        }
        Ok(Some(self.element_mut(id).attributes.remove(index).value))
    }

    fn element(&self, id: NodeId) -> Result<&Element, DomError> {
        match self.node(id)?.kind() {
            NodeKind::Element(element) => Ok(element),
            _ => Err(DomError::WrongNodeKind),
        }
    }

    fn element_mut(&mut self, id: NodeId) -> &mut Element {
        match &mut self.live_mut(id).kind {
            NodeKind::Element(element) => element,
            _ => unreachable!("validated element"),
        }
    }

    fn live(&self, id: NodeId) -> &Node {
        self.node(id).expect("validated internal node link")
    }
    fn live_mut(&mut self, id: NodeId) -> &mut Node {
        self.arena
            .get_mut(id)
            .expect("validated internal node link")
    }

    /// Unchecked append of a detached node, used only during destruction.
    fn link_last_child(&mut self, parent: NodeId, child: NodeId) {
        self.note_child_change();
        self.record_style_mutation(StyleMutation::Children { parent });
        let previous = self.live(parent).last_child();
        if let Some(id) = previous {
            self.live_mut(id).next_sibling = Some(child);
        } else {
            self.live_mut(parent).first_child = Some(child);
        }
        self.live_mut(parent).last_child = Some(child);
        let node = self.live_mut(child);
        node.parent = Some(parent);
        node.previous_sibling = previous;
        self.raise_height_bounds(parent, child);
    }

    fn unlink(&mut self, id: NodeId) {
        // HTML resets a moved control's form owner; the parser's association
        // does not survive the control leaving its parent.
        if !self.form_associations.is_empty() {
            self.form_associations.retain(|&(control, _)| control != id);
        }
        let Some(parent) = self.live(id).parent() else {
            return;
        };
        self.live_before_remove(id, parent);
        self.top_layer_before_remove(id);
        let node = self.live(id);
        let (previous, next) = (node.previous_sibling(), node.next_sibling());
        self.note_child_change();
        self.record_style_mutation(StyleMutation::Children { parent });
        if let Some(previous) = previous {
            self.live_mut(previous).next_sibling = next;
        } else {
            self.live_mut(parent).first_child = next;
        }
        if let Some(next) = next {
            self.live_mut(next).previous_sibling = previous;
        } else {
            self.live_mut(parent).last_child = previous;
        }
        let node = self.live_mut(id);
        node.parent = None;
        node.previous_sibling = None;
        node.next_sibling = None;
    }

    /// Check the document's children after inserting `inserted` before `before`.
    fn validate_document_order(
        &self,
        inserted: &[NodeId],
        before: Option<NodeId>,
    ) -> Result<(), DomError> {
        // The DOM counts the node itself ("parent has an element/doctype
        // child"), so re-inserting the document element or doctype is rejected
        // rather than treated as a reorder.
        if inserted.iter().any(|id| {
            let node = self.live(*id);
            node.parent() == Some(self.root)
                && matches!(
                    node.kind(),
                    NodeKind::Element(_) | NodeKind::DocumentType(_)
                )
        }) {
            return Err(DomError::InvalidHierarchy);
        }
        let mut element_seen = false;
        let mut doctype_seen = false;
        let mut check = |id| {
            match self.live(id).kind() {
                NodeKind::Comment(_) | NodeKind::ProcessingInstruction(_) => {}
                NodeKind::Element(_) if !element_seen => {
                    element_seen = true;
                }
                NodeKind::DocumentType(_) if !doctype_seen && !element_seen => {
                    doctype_seen = true;
                }
                _ => return Err(DomError::InvalidHierarchy),
            }
            Ok(())
        };
        let has_moved_child = inserted
            .iter()
            .any(|&id| self.live(id).parent() == Some(self.root));
        for existing in self.children(self.root)? {
            if has_moved_child && inserted.contains(&existing) {
                continue;
            }
            if Some(existing) == before {
                inserted.iter().try_for_each(|id| check(*id))?;
            }
            check(existing)?;
        }
        if before.is_none() {
            inserted.iter().try_for_each(|id| check(*id))?;
        }
        Ok(())
    }
}

fn contains_units(units: &[u16], needle: &str) -> bool {
    let needle: Vec<u16> = needle.encode_utf16().collect();
    units.windows(needle.len()).any(|window| window == needle)
}

/// Whether an HTML element named `local` may host a shadow root (DOM
/// `attachShadow` step 2 and HTML's valid custom element name).
fn can_host_shadow(local: &str) -> bool {
    const HOSTS: &[&str] = &[
        "article",
        "aside",
        "blockquote",
        "body",
        "div",
        "footer",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "main",
        "nav",
        "p",
        "section",
        "span",
    ];
    HOSTS.contains(&local) || is_custom_element_name(local)
}

/// Whether a string is a valid HTML custom element name.
pub fn is_custom_element_name(local: &str) -> bool {
    const RESERVED: &[&str] = &[
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ];
    local.starts_with(|c: char| c.is_ascii_lowercase())
        && local.contains('-')
        && !RESERVED.contains(&local)
        && local.chars().all(|c| {
            matches!(
                c,
                '-' | '.' | '_' | '0'..='9' | 'a'..='z' | '\u{b7}'
                    | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{37d}'
                    | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}'
                    | '\u{203f}'..='\u{2040}' | '\u{2070}'..='\u{218f}'
                    | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
                    | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}'
                    | '\u{10000}'..='\u{effff}'
            )
        })
}

#[cfg(test)]
mod id_index_tests {
    use super::*;

    #[test]
    fn get_element_by_id_caches_first_tree_order_match_and_invalidates_on_mutation() {
        let mut doc = Document::new(DocumentLimits::default()).unwrap();
        let root = doc.root();
        let html = doc
            .create_element(QualifiedName::html("html").unwrap())
            .expect("html");
        doc.append_child(root, html).unwrap();
        let first = doc
            .create_element(QualifiedName::html("div").unwrap())
            .unwrap();
        let second = doc
            .create_element(QualifiedName::html("div").unwrap())
            .unwrap();
        let id_attr = || QualifiedName::from_parsed(None, None, "id").unwrap();
        doc.set_attribute(first, id_attr(), DomString::from("dup"))
            .unwrap();
        doc.set_attribute(second, id_attr(), DomString::from("dup"))
            .unwrap();
        doc.append_child(html, first).unwrap();
        doc.append_child(html, second).unwrap();

        // First lookup populates the index and returns the first node in tree order.
        let dup = DomString::from("dup");
        assert_eq!(doc.get_element_by_id(root, &dup).unwrap(), Some(first));
        // Second lookup hits the cached index at the same mutation_revision.
        assert_eq!(doc.get_element_by_id(root, &dup).unwrap(), Some(first));
        assert_eq!(
            doc.get_element_by_id(root, &DomString::from("")).unwrap(),
            None
        );

        // Removing the id on `first` bumps mutation_revision and invalidates the index.
        doc.remove_attribute(first, None, "id").unwrap();
        assert_eq!(doc.get_element_by_id(root, &dup).unwrap(), Some(second));

        // Detached fragment lookup works without polluting the document root index.
        let frag = doc.create_document_fragment().unwrap();
        let in_frag = doc
            .create_element(QualifiedName::html("span").unwrap())
            .unwrap();
        doc.set_attribute(in_frag, id_attr(), DomString::from("frag-only"))
            .unwrap();
        doc.append_child(frag, in_frag).unwrap();
        assert_eq!(
            doc.get_element_by_id(frag, &DomString::from("frag-only"))
                .unwrap(),
            Some(in_frag)
        );
        assert_eq!(
            doc.get_element_by_id(root, &DomString::from("frag-only"))
                .unwrap(),
            None
        );
    }
}

//! The winit/softbuffer window behind [`crate::run`] (desktop targets).

use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

use crate::accessibility;
use crate::{
    Content, Fallback, Ime, Input, Key, Lifecycle, Modifiers, Response, ScrollInput, Step,
    WindowConfig, fallback, present_with_sidebar, strip_rows, usable_scale,
};

/// How often pending content work is checked.
const POLL: Duration = Duration::from_millis(15);
/// How long a scripted resize, minimize or restore waits for the window
/// system to report it.
const WINDOW_WAIT: Duration = Duration::from_secs(3);
/// Times in a row a lost window surface is recreated before the window
/// gives up (`compositor.recovery`): a surface that fails again right
/// after recreation will not come back.
pub const MAX_SURFACE_RECREATIONS: u32 = 3;

type DrawSurface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

/// What a script step waits for before the next frame.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wait {
    /// A `Resized` event.
    Resize(Instant),
    /// The window becoming hidden.
    Hidden(Instant),
    /// The window becoming visible.
    Visible(Instant),
}

impl Wait {
    fn deadline(self) -> Instant {
        match self {
            Self::Resize(at) | Self::Hidden(at) | Self::Visible(at) => at,
        }
    }
}

/// Custom user events delivered to the winit event loop.
enum ShellEvent {
    AccessKit(accesskit_winit::Event),
    Wake,
}

impl From<accesskit_winit::Event> for ShellEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::AccessKit(event)
    }
}

struct Shell<C: Content> {
    config: WindowConfig,
    content: C,
    window: Option<Rc<Window>>,
    surface: Option<DrawSurface>,
    /// Surface recreations since the last frame presented.
    recreations: u32,
    /// Settled frames presented.
    presented: u32,
    trace_start: Option<Instant>,
    settled_input: Option<Instant>,
    sequence: u64,
    last_input: Option<Instant>,
    error: Option<String>,
    /// The cursor, in device pixels.
    cursor: (f64, f64),
    /// The trusted strip's height in device pixels at the last frame.
    strip: u32,
    /// The trusted left vertical sidebar's width in device pixels at the last frame.
    sidebar: u32,
    sidebar_pressed: bool,
    /// The platform accessibility bridge (ADR 0073).
    adapter: Option<accesskit_winit::Adapter>,
    proxy: EventLoopProxy<ShellEvent>,
    /// An assistive technology is listening: send the tree each frame.
    accessible: bool,
    /// The page tree last sent, for mapping actions back.
    tree: Option<rustic_a11y::AxTree>,
    /// The strip's controls as last given to assistive technology.
    chrome_nodes: Vec<crate::ChromeNode>,
    modifiers: Modifiers,
    /// Whether the window system reports the window fully occluded.
    occluded: bool,
    /// Whether the window is shown (not minimized, occluded or empty).
    visible: bool,
    /// The input method's state as last set, and whether a composition
    /// is in progress (text from key presses is then not sent).
    ime_allowed: bool,
    /// Whether the window fills the screen.
    fullscreen: bool,
    composing: bool,
    title: Option<String>,
    /// The next script step to run, and what the current one waits for.
    step: usize,
    wait: Option<Wait>,
    /// Whether the current step needs a settled frame before the next.
    awaiting_frame: bool,
    /// Native cursor shape last applied to the OS window.
    cursor_shape: crate::CursorShape,
}

/// The modifier state winit reports, as the shell's own.
fn modifiers_of(state: ModifiersState) -> Modifiers {
    Modifiers {
        ctrl: state.control_key(),
        shift: state.shift_key(),
        alt: state.alt_key(),
        meta: state.super_key(),
    }
}

/// The shell's key for a winit logical key.
fn key_of(key: &WinitKey) -> Option<Key> {
    Some(match key {
        WinitKey::Named(named) => match named {
            NamedKey::Enter => Key::Enter,
            NamedKey::Escape => Key::Escape,
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Delete => Key::Delete,
            NamedKey::Tab => Key::Tab,
            NamedKey::ArrowLeft => Key::Left,
            NamedKey::ArrowRight => Key::Right,
            NamedKey::ArrowUp => Key::Up,
            NamedKey::ArrowDown => Key::Down,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            NamedKey::Space => Key::Space,
            NamedKey::F1 => Key::Function(1),
            NamedKey::F2 => Key::Function(2),
            NamedKey::F3 => Key::Function(3),
            NamedKey::F4 => Key::Function(4),
            NamedKey::F5 => Key::Function(5),
            NamedKey::F6 => Key::Function(6),
            NamedKey::F7 => Key::Function(7),
            NamedKey::F8 => Key::Function(8),
            NamedKey::F9 => Key::Function(9),
            NamedKey::F10 => Key::Function(10),
            NamedKey::F11 => Key::Function(11),
            NamedKey::F12 => Key::Function(12),
            _ => return None,
        },
        WinitKey::Character(text) => {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(' '), None) => Key::Space,
                (Some(c), None) => Key::Character(c.to_lowercase().next().unwrap_or(c)),
                _ => return None,
            }
        }
        _ => return None,
    })
}

/// Text a key press typed: printable characters only.
fn typed(text: &str) -> Option<String> {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    (!text.is_empty()).then_some(text)
}

impl<C: Content> Shell<C> {
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: String) {
        self.error.get_or_insert(error);
        event_loop.exit();
    }

    fn log(&self, line: &str) {
        if self.config.script.is_some() {
            println!("window: {line}");
        }
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn scale(&self) -> f64 {
        usable_scale(self.window.as_ref().map_or(1.0, |w| w.scale_factor()))
    }

    /// The window's surface failed: drop it and draw again into a new
    /// one, at most [`MAX_SURFACE_RECREATIONS`] times in a row.
    fn surface_lost(&mut self, event_loop: &ActiveEventLoop, error: String) {
        self.surface = None;
        if self.recreations >= MAX_SURFACE_RECREATIONS {
            let message = format!(
                "{error}; the window surface was recreated {MAX_SURFACE_RECREATIONS} times and still fails"
            );
            return self.fail(event_loop, message);
        }
        self.recreations += 1;
        self.log(&format!("surface lost: {error}"));
        eprintln!("rustic: {error}; recreating the window surface");
        self.request_redraw();
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        if !self.visible {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        if self.surface.is_none() {
            match new_surface(&window) {
                Ok(surface) => {
                    self.surface = Some(surface);
                    self.log("surface recreated");
                }
                Err(error) => return self.surface_lost(event_loop, error),
            }
        }
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        if let Err(error) = surface.resize(width, height) {
            let error = format!("cannot size the window buffer: {error}");
            return self.surface_lost(event_loop, error);
        }
        // The page gets the area below the trusted top strip and to the right
        // of the trusted left vertical sidebar; both chrome and sidebar are
        // drawn by the host after the page, so page pixels never cover them.
        let scale = usable_scale(window.scale_factor());
        let top = strip_rows(self.content.chrome_height(), scale, size.height);
        let left = strip_rows(self.content.sidebar_width(), scale, size.width);
        let page_width = (size.width - left).max(1);
        let page_height = (size.height - top).max(1);
        let painted = match self.content.paint((page_width, page_height), scale) {
            Ok(painted) => painted,
            Err(error) => return self.fail(event_loop, error),
        };
        let chrome = match self.content.chrome(size.width, scale) {
            Ok(chrome) => chrome,
            Err(error) => return self.fail(event_loop, error),
        };
        let sidebar = if left > 0 {
            match self.content.sidebar(left, page_height, scale) {
                Ok(sidebar) => sidebar,
                Err(error) => return self.fail(event_loop, error),
            }
        } else {
            None
        };
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        let mut buffer = match surface.buffer_mut() {
            Ok(buffer) => buffer,
            Err(error) => {
                let error = format!("cannot map the window buffer: {error}");
                return self.surface_lost(event_loop, error);
            }
        };
        let (strip_h, sidebar_w) = present_with_sidebar(
            &painted.surface,
            chrome.as_deref(),
            sidebar.as_deref(),
            size.width,
            size.height,
            &mut buffer,
        );
        self.strip = strip_h;
        self.sidebar = sidebar_w;
        let capture = match (&self.config.capture, painted.settled) {
            (Some(dir), true) => {
                crate::buffer_surface(&buffer, size.width, size.height).map(|surface| {
                    (
                        dir.join(format!("frame-{}.png", self.presented + 1)),
                        surface,
                    )
                })
            }
            _ => None,
        };
        if let Err(error) = buffer.present() {
            let error = format!("cannot present the frame: {error}");
            return self.surface_lost(event_loop, error);
        }
        if let Some(origin) = self.trace_start {
            // Timestamp before encoding any screenshot. A submitted buffer
            // may still be an intermediate frame while the renderer is busy.
            let now = Instant::now();
            if painted.settled {
                let response = self
                    .settled_input
                    .take()
                    .map(|t| now.duration_since(t).as_micros());
                eprintln!(
                    "rustic-live {{\"event\":\"settled_present\",\"frame\":{},\"input\":{},\"elapsed_us\":{},\"input_us\":{}}}",
                    u64::from(self.presented) + 1,
                    self.sequence,
                    now.duration_since(origin).as_micros(),
                    response.map_or_else(|| "null".to_owned(), |us| us.to_string())
                );
            }
            if let Some(start) = self.last_input.take() {
                eprintln!(
                    "rustic-live {{\"event\":\"next_present\",\"input\":{},\"us\":{},\"settled\":{}}}",
                    self.sequence,
                    now.duration_since(start).as_micros(),
                    painted.settled
                );
            }
        }
        self.recreations = 0;
        self.sync_window_state();
        if self.accessible {
            self.update_accessibility();
        }
        if !painted.settled {
            return;
        }
        self.presented += 1;
        self.log(&format!(
            "frame {}x{} scale {scale} strip {}",
            size.width, size.height, self.strip
        ));
        if self.config.script.is_some() {
            if let Some(state) = self.content.describe() {
                self.log(&format!("state {state}"));
            }
        }
        if let Some((path, surface)) = capture {
            let written = rustic_raster::encode_png(&surface, usize::MAX)
                .map_err(|error| format!("{error:?}"))
                .and_then(|png| std::fs::write(&path, png).map_err(|error| error.to_string()));
            if let Err(error) = written {
                let message = format!("cannot write {}: {error}", path.display());
                return self.fail(event_loop, message);
            }
        }
        if self.config.script.is_some() {
            self.awaiting_frame = false;
            return self.advance(event_loop);
        }
        match self.config.exit_after {
            Some(frames) if self.presented >= frames => event_loop.exit(),
            // A counted run presents its frames without waiting for the
            // window system to ask (a bare X server never does).
            Some(_) => self.request_redraw(),
            None => {}
        }
    }

    /// Send the page's current tree to the platform bridge.
    fn update_accessibility(&mut self) {
        let (Some(window), Some(adapter)) = (&self.window, &mut self.adapter) else {
            return;
        };
        self.tree = self.content.accessibility();
        self.chrome_nodes = self.content.chrome_accessibility();
        let size = window.inner_size();
        let scale = window.scale_factor();
        let top = f64::from(self.strip) / scale;
        let title = &self.config.title;
        let tree = self.tree.as_ref();
        let chrome = &self.chrome_nodes;
        adapter.update_if_active(|| {
            accessibility::tree_update(
                tree,
                chrome,
                title,
                (size.width, size.height),
                scale,
                (f64::from(self.sidebar) / scale, top),
            )
        });
    }

    /// Bring the title and the input method in line with the content.
    fn sync_window_state(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let title = self.content.title();
        if title.is_some() && title != self.title {
            window.set_title(title.as_deref().unwrap_or_default());
            self.title = title;
        }
        let fullscreen = self.content.fullscreen();
        if fullscreen != self.fullscreen {
            self.fullscreen = fullscreen;
            window
                .set_fullscreen(fullscreen.then_some(winit::window::Fullscreen::Borderless(None)));
        }
        let cursor_shape = self.content.cursor();
        if cursor_shape != self.cursor_shape {
            self.cursor_shape = cursor_shape;
            let icon = match cursor_shape {
                crate::CursorShape::Default => winit::window::CursorIcon::Default,
                crate::CursorShape::Pointer => winit::window::CursorIcon::Pointer,
                crate::CursorShape::Text => winit::window::CursorIcon::Text,
            };
            window.set_cursor(icon);
        }
        let entry = self.content.text_entry();
        if entry.is_some() != self.ime_allowed {
            self.ime_allowed = entry.is_some();
            window.set_ime_allowed(self.ime_allowed);
        }
        if let Some((x, y, w, h)) = entry {
            let finite = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
            window.set_ime_cursor_area(
                LogicalPosition::new(finite(x), finite(y)),
                LogicalSize::new(finite(w).max(1.0), finite(h).max(1.0)),
            );
        }
    }

    /// Run the next script step once the previous one is done.
    fn advance(&mut self, event_loop: &ActiveEventLoop) {
        let Some(script) = self.config.script.clone() else {
            return;
        };
        while self.wait.is_none() && !self.awaiting_frame {
            let Some(step) = script.steps().get(self.step).cloned() else {
                self.log("done");
                return event_loop.exit();
            };
            self.step += 1;
            self.log(&format!("step {step:?}"));
            let Some(window) = self.window.clone() else {
                return;
            };
            let now = Instant::now();
            match step {
                Step::Resize(w, h) => {
                    match window.request_inner_size(LogicalSize::new(w, h)) {
                        // Applied at once (Wayland): no event follows.
                        Some(size) => {
                            let scale = self.scale();
                            let _ = self.content.lifecycle(Lifecycle::Resized {
                                size: (size.width, size.height),
                                scale,
                            });
                            self.log(&format!(
                                "resized {}x{} scale {scale}",
                                size.width, size.height
                            ));
                            self.awaiting_frame = true;
                            window.request_redraw();
                        }
                        None => self.wait = Some(Wait::Resize(now + WINDOW_WAIT)),
                    }
                }
                Step::Minimize => {
                    window.set_minimized(true);
                    if self.visible {
                        self.wait = Some(Wait::Hidden(now + WINDOW_WAIT));
                    }
                }
                Step::Restore => {
                    window.set_minimized(false);
                    window.focus_window();
                    if self.visible {
                        self.awaiting_frame = true;
                        window.request_redraw();
                    } else {
                        self.wait = Some(Wait::Visible(now + WINDOW_WAIT));
                    }
                }
                Step::Frame => {
                    self.awaiting_frame = true;
                    window.request_redraw();
                }
                Step::Click(x, y) => {
                    let scale = self.scale();
                    self.cursor = (x * scale, y * scale);
                    self.click(event_loop);
                    self.awaiting_frame = true;
                    self.request_redraw();
                }
                Step::Input(input) => {
                    self.deliver(event_loop, &input);
                    self.awaiting_frame = true;
                    self.request_redraw();
                }
                Step::LoseSurface => {
                    self.surface = None;
                    self.log("surface dropped");
                    self.awaiting_frame = true;
                    window.request_redraw();
                }
            }
            if !self.visible && self.awaiting_frame {
                // A hidden window presents nothing; the step is done.
                self.awaiting_frame = false;
            }
        }
    }

    /// The window system answered (or did not answer in time) a step's
    /// request.
    fn finish_wait(&mut self, event_loop: &ActiveEventLoop, outcome: &str) {
        if self.wait.take().is_some() {
            self.log(outcome);
            if self.visible {
                self.awaiting_frame = true;
                self.request_redraw();
            }
            self.advance(event_loop);
        }
    }

    fn set_visible(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = &self.window else {
            return;
        };
        let size = window.inner_size();
        let visible = !self.occluded
            && size.width > 0
            && size.height > 0
            && window.is_minimized() != Some(true);
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        self.log(if visible { "visible" } else { "hidden" });
        if self.content.lifecycle(Lifecycle::Visible(visible)) || visible {
            self.request_redraw();
        }
        match (self.wait, visible) {
            (Some(Wait::Hidden(_)), false) => self.finish_wait(event_loop, "minimized"),
            (Some(Wait::Visible(_)), true) => self.finish_wait(event_loop, "restored"),
            _ => {}
        }
    }

    /// Hand one input to the content and apply the shell's defaults to
    /// what it leaves.
    fn deliver(&mut self, event_loop: &ActiveEventLoop, input: &Input) {
        if self.trace_start.is_some() && !matches!(input, Input::PageHover(..)) {
            self.sequence += 1;
            self.last_input = Some(Instant::now());
            self.settled_input = self.last_input;
        }
        let response = self.content.input(input);
        self.respond(event_loop, response);
        if response.handled {
            return;
        }
        if let Input::Key(key, modifiers) = input {
            match fallback(key, *modifiers) {
                Some(Fallback::Close) => event_loop.exit(),
                Some(Fallback::Scroll(scroll)) => {
                    let response = self.content.input(&Input::Scroll(scroll));
                    self.respond(event_loop, response);
                }
                None => {}
            }
        }
    }

    fn respond(&mut self, event_loop: &ActiveEventLoop, response: Response) {
        if response.close {
            event_loop.exit();
        }
        if response.redraw {
            self.request_redraw();
        }
        self.sync_window_state();
    }

    fn click(&mut self, event_loop: &ActiveEventLoop) {
        // Only real clicks inside the strip or sidebar reach them; the page
        // never sees them and cannot synthesize them.
        let (x, y) = self.cursor;
        let scale = self.scale();
        let input = if (0.0..f64::from(self.strip)).contains(&y) {
            Input::ChromeClick(x / scale, y / scale)
        } else if (0.0..f64::from(self.sidebar)).contains(&x) {
            Input::SidebarClick(x / scale, (y - f64::from(self.strip)) / scale)
        } else {
            Input::PageClick(
                (x - f64::from(self.sidebar)) / scale,
                (y - f64::from(self.strip)) / scale,
                self.modifiers,
            )
        };
        self.deliver(event_loop, &input);
    }

    fn middle_click(&mut self, event_loop: &ActiveEventLoop) {
        let (x, y) = self.cursor;
        if y < f64::from(self.strip) {
            return;
        }
        let scale = self.scale();
        if x < f64::from(self.sidebar) {
            self.deliver(
                event_loop,
                &Input::SidebarMiddleClick(x / scale, (y - f64::from(self.strip)) / scale),
            );
            return;
        }
        let input = Input::PageMiddleClick(
            (x - f64::from(self.sidebar)) / scale,
            (y - f64::from(self.strip)) / scale,
            self.modifiers,
        );
        self.deliver(event_loop, &input);
    }

    fn pointer_moved(&mut self, event_loop: &ActiveEventLoop) {
        let (x, y) = self.cursor;
        if y < f64::from(self.strip) || x < f64::from(self.sidebar) {
            self.sync_window_state();
            return;
        }
        let scale = self.scale();
        let input = Input::PageHover(
            (x - f64::from(self.sidebar)) / scale,
            (y - f64::from(self.strip)) / scale,
        );
        self.deliver(event_loop, &input);
    }
}

impl<C: Content> ApplicationHandler<ShellEvent> for Shell<C> {
    fn user_event(&mut self, _: &ActiveEventLoop, event: ShellEvent) {
        let event = match event {
            ShellEvent::Wake => {
                if self.content.poll() {
                    self.request_redraw();
                }
                return;
            }
            ShellEvent::AccessKit(event) => event,
        };
        match event.window_event {
            accesskit_winit::WindowEvent::InitialTreeRequested => {
                self.accessible = true;
                self.update_accessibility();
            }
            accesskit_winit::WindowEvent::ActionRequested(request) => {
                // A strip control: a click at its centre.
                if let Some(index) = accessibility::strip_index(request.target_node) {
                    if let Some(control) = self.chrome_nodes.get(index) {
                        let (x, y, w, h) = control.bounds;
                        let top = f64::from(self.strip) / self.scale();
                        let centre = (x + w / 2., y + h / 2.);
                        let input = if centre.1 >= top {
                            Input::SidebarClick(centre.0, centre.1 - top)
                        } else {
                            Input::ChromeClick(centre.0, centre.1)
                        };
                        let response = self.content.input(&input);
                        if response.redraw || response.handled {
                            self.update_accessibility();
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                        }
                    }
                    return;
                }
                let Some(tree) = &self.tree else {
                    return;
                };
                if let Some((node, action)) = accessibility::page_action(tree, &request) {
                    if self.content.accessibility_action(node, action) {
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                }
            }
            accesskit_winit::WindowEvent::AccessibilityDeactivated => self.accessible = false,
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            // Back from a suspend: the next frame makes a new surface.
            self.request_redraw();
            return;
        }
        // The accessibility adapter must exist before the window is first
        // shown, so it opens hidden.
        let attributes = Window::default_attributes()
            .with_title(self.config.title.clone())
            .with_inner_size(LogicalSize::new(self.config.size.0, self.config.size.1))
            .with_visible(false);
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Rc::new(window),
            Err(error) => return self.fail(event_loop, format!("cannot open a window: {error}")),
        };
        self.adapter = Some(accesskit_winit::Adapter::with_event_loop_proxy(
            event_loop,
            &window,
            self.proxy.clone(),
        ));
        window.set_visible(true);
        match new_surface(&window) {
            Ok(surface) => self.surface = Some(surface),
            Err(error) => return self.fail(event_loop, error),
        }
        let size = window.inner_size();
        let scale = usable_scale(window.scale_factor());
        self.window = Some(Rc::clone(&window));
        self.visible = size.width > 0 && size.height > 0;
        let _ = self.content.lifecycle(Lifecycle::Resized {
            size: (size.width, size.height),
            scale,
        });
        self.log(&format!(
            "opened {}x{} scale {scale}",
            size.width, size.height
        ));
        if self.config.script.is_some() {
            // The first step waits for the first settled frame.
            self.awaiting_frame = true;
        }
        window.request_redraw();
    }

    fn suspended(&mut self, _: &ActiveEventLoop) {
        // Android and iOS take the native surface away while suspended;
        // on desktop this does not happen. Either way it is made again.
        self.surface = None;
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let (Some(window), Some(adapter)) = (&self.window, &mut self.adapter) {
            adapter.process_event(window, &event);
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                let Some(window) = &self.window else {
                    return;
                };
                let size = window.inner_size();
                let scale = usable_scale(window.scale_factor());
                let _ = self.content.lifecycle(Lifecycle::Resized {
                    size: (size.width, size.height),
                    scale,
                });
                self.set_visible(event_loop);
                self.request_redraw();
                if matches!(self.wait, Some(Wait::Resize(_))) {
                    let outcome = format!("resized {}x{} scale {scale}", size.width, size.height);
                    self.finish_wait(event_loop, &outcome);
                }
            }
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                self.set_visible(event_loop);
            }
            WindowEvent::Focused(focused) => {
                if self.content.lifecycle(Lifecycle::Focused(focused)) {
                    self.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            WindowEvent::ModifiersChanged(state) => self.modifiers = modifiers_of(state.state()),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                self.pointer_moved(event_loop);
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                self.sidebar_pressed = self.cursor.0 < f64::from(self.sidebar)
                    && self.cursor.1 >= f64::from(self.strip);
                self.click(event_loop);
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } if std::mem::take(&mut self.sidebar_pressed) => {
                let (x, y) = self.cursor;
                let top = f64::from(self.strip);
                let pos = (x >= 0. && x < f64::from(self.sidebar) && y >= top)
                    .then(|| (x / self.scale(), (y - top) / self.scale()));
                self.deliver(event_loop, &Input::SidebarDrop(pos));
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Middle,
                ..
            } => self.middle_click(event_loop),
            WindowEvent::MouseWheel { delta, .. } => {
                let scroll = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        ScrollInput::Lines(f64::from(x), f64::from(y))
                    }
                    MouseScrollDelta::PixelDelta(p) => ScrollInput::Pixels(p.x, p.y),
                };
                let over_sidebar = self.cursor.0 < f64::from(self.sidebar)
                    && self.cursor.1 >= f64::from(self.strip);
                self.deliver(
                    event_loop,
                    &if over_sidebar {
                        Input::SidebarScroll(scroll)
                    } else {
                        Input::Scroll(scroll)
                    },
                );
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key,
                        state: ElementState::Pressed,
                        text,
                        ..
                    },
                ..
            } => {
                if let Some(key) = key_of(&logical_key) {
                    self.deliver(event_loop, &Input::Key(key, self.modifiers));
                }
                // Typed text goes to the content as text (the address
                // field, an editable element); shortcuts type nothing.
                if let Some(text) = text.as_deref().and_then(typed) {
                    if self.modifiers.plain() && !self.composing {
                        self.deliver(event_loop, &Input::Text(text));
                    }
                }
            }
            WindowEvent::Ime(ime) => {
                let ime = match ime {
                    winit::event::Ime::Enabled => Ime::Enabled,
                    winit::event::Ime::Preedit(text, cursor) => {
                        self.composing = !text.is_empty();
                        Ime::Preedit(text, cursor)
                    }
                    winit::event::Ime::Commit(text) => {
                        self.composing = false;
                        Ime::Commit(text)
                    }
                    winit::event::Ime::Disabled => {
                        self.composing = false;
                        Ime::Disabled
                    }
                };
                self.deliver(event_loop, &Input::Ime(ime));
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(wait) = self.wait {
            if Instant::now() >= wait.deadline() {
                let outcome = match wait {
                    Wait::Resize(_) => "resize not reported",
                    Wait::Hidden(_) => "minimize not reported",
                    Wait::Visible(_) => "restore not reported",
                };
                self.finish_wait(event_loop, outcome);
            }
        }
        if self.content.poll() {
            self.request_redraw();
        }
        let mut wake = self.wait.map(Wait::deadline);
        if let Some(at) = self.content.next_wake() {
            wake = Some(wake.map_or(at, |existing| existing.min(at)));
        }
        if self.content.busy() && !self.content.waker_driven() {
            let poll = Instant::now() + POLL;
            wake = Some(wake.map_or(poll, |at| at.min(poll)));
        }
        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// Open the window and run its event loop on this thread until it closes.
pub fn run(config: WindowConfig, mut content: impl Content) -> Result<(), String> {
    // winit panics when a display exists but a library it loads at run time
    // (libxkbcommon-x11) does not: that is a missing window system too,
    // reported like the others instead of as a crash.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let built = std::panic::catch_unwind(|| EventLoop::<ShellEvent>::with_user_event().build());
    std::panic::set_hook(hook);
    let event_loop = match built {
        Ok(Ok(event_loop)) => event_loop,
        Ok(Err(error)) => return Err(format!("cannot reach the window system: {error}")),
        Err(panic) => {
            let reason = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("the window library failed to start");
            return Err(format!("cannot reach the window system: {reason}"));
        }
    };
    let wake_proxy = event_loop.create_proxy();
    content.set_waker(crate::Waker::new(move || {
        let _ = wake_proxy.send_event(ShellEvent::Wake);
    }));
    let mut shell = Shell {
        adapter: None,
        proxy: event_loop.create_proxy(),
        accessible: false,
        tree: None,
        chrome_nodes: Vec::new(),
        config,
        content,
        window: None,
        surface: None,
        recreations: 0,
        presented: 0,
        trace_start: std::env::var_os("RUSTIC_PHASE_TIMING").map(|_| Instant::now()),
        settled_input: None,
        sequence: 0,
        last_input: None,
        error: None,
        cursor: (0.0, 0.0),
        strip: 0,
        sidebar: 0,
        sidebar_pressed: false,
        modifiers: Modifiers::default(),
        occluded: false,
        visible: false,
        ime_allowed: false,
        fullscreen: false,
        composing: false,
        title: None,
        step: 0,
        wait: None,
        awaiting_frame: false,
        cursor_shape: crate::CursorShape::Default,
    };
    event_loop
        .run_app(&mut shell)
        .map_err(|error| format!("the window system failed: {error}"))?;
    shell.error.map_or(Ok(()), Err)
}

/// A drawing surface for `window`.
fn new_surface(window: &Rc<Window>) -> Result<DrawSurface, String> {
    softbuffer::Context::new(Rc::clone(window))
        .and_then(|context| softbuffer::Surface::new(&context, Rc::clone(window)))
        .map_err(|error| format!("cannot draw into the window: {error}"))
}

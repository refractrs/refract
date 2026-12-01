//! Mount lifecycle, event delegation, and retained DOM patching.
//!
//! Each mount owns a portable app and a browser registry. Events and queued
//! mutations update the app, then the adapter applies and acknowledges its patches.
//! Core state is committed only after the corresponding DOM update succeeds.

// Scroll sampling shares private mount state but lives in a separate source file.
#[path = "canvas.rs"]
mod canvas;
#[path = "events.rs"]
mod events;
#[path = "field_sizing.rs"]
mod field_sizing;
#[path = "scroll.rs"]
mod scroll;
#[path = "surface.rs"]
mod surface;

use js_sys::Function;
use refract_core::{
    App, Element, ElementId, ElementKind, Event as UiEvent, Interaction, Patch, Runtime,
    ScopeToken, Update, View,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    rc::{Rc, Weak},
};
use wasm_bindgen::{prelude::*, JsCast};
use web_sys::{
    Document, HtmlElement, HtmlInputElement, HtmlTextAreaElement, Node, ShadowRootInit,
    ShadowRootMode,
};

/// Choose whether the root sizes to its content or fills a definite host size.
#[derive(Clone, Copy, Default)]
pub enum RootSizing {
    /// Let the mounted tree determine the root's height.
    #[default]
    Content,
    /// Fill a host whose width and height are already nonzero.
    Fill,
}

/// Configure the mount boundary, root sizing, and stylesheet policy.
#[derive(Clone)]
pub struct MountOptions {
    /// Attach an open shadow root to isolate the application's styles.
    pub shadow: bool,
    pub sizing: RootSizing,
    /// Claim document title/history control. Only one mount per document may own it.
    pub manage_document: bool,
    /// CSP nonce applied to the mount's injected base stylesheet.
    pub style_nonce: Option<String>,
}

impl Default for MountOptions {
    fn default() -> Self {
        Self {
            shadow: true,
            sizing: RootSizing::Content,
            manage_document: false,
            style_nonce: None,
        }
    }
}

/// Last applied properties and browser-owned resources for one retained element.
struct Entry {
    node: HtmlElement,
    element: Element,
    styles: BTreeMap<&'static str, String>,
    composing: bool,
    // Keep model writes separate from the browser's provisional IME text.
    pending_value: Option<String>,
    image_url: Option<Rc<crate::image::ImageUrl>>,
    scroll_tracker: refract_core::ScrollTracker,
    canvas: canvas::CanvasDom,
}

/// Host registry and revision used to validate and apply core patches.
struct ExitDom {
    container: HtmlElement,
    node: HtmlElement,
    transform: String,
    opacity: f32,
    _images: Vec<Rc<crate::image::ImageUrl>>,
}

struct Dom {
    document: Document,
    root: HtmlElement,
    stylesheet: web_sys::Element,
    entries: HashMap<ElementId, Entry>,
    revision: u64,
    calls: u64,
    adopting: bool,
    pending_focus_recovery: Option<ElementId>,
    hydrated: bool,
    presentation: refract_core::PresentationState,
    exits: HashMap<ElementId, ExitDom>,
    canvas_prefix: String,
    canvas_ids: HashSet<ElementId>,
    canvas_active: bool,
}

/// Own the JS callback until its root listener has been detached.
struct Listener {
    root: web_sys::EventTarget,
    name: &'static str,
    callback: Closure<dyn FnMut(web_sys::Event)>,
    capture: bool,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.root.remove_event_listener_with_callback_and_bool(
            self.name,
            self.callback.as_ref().unchecked_ref(),
            self.capture,
        );
    }
}

type Mutation = Box<dyn FnOnce(&mut Runtime)>;

/// Model mutations and deferred input share one FIFO queue.
enum Queued {
    Mutation(Option<ScopeToken>, Mutation),
    Event(ElementId, UiEvent),
    Focus(Option<ElementId>),
}

/// Shared mount state. Browser callbacks hold weak references to avoid cycles.
struct Inner {
    app: RefCell<Option<App>>,
    queue: RefCell<VecDeque<Queued>>,
    dom: RefCell<Dom>,
    listeners: RefCell<Vec<Listener>>,
    captures: RefCell<HashMap<u64, ElementId>>,
    suppressed_clicks: RefCell<HashMap<u64, Rc<()>>>,
    suppressed_context_menu: Cell<bool>,
    scroll: RefCell<Option<scroll::ScrollObserver>>,
    canvases: RefCell<Option<canvas::CanvasObserver>>,
    surface_driver: refract_core::SurfaceDriver,
    surface: RefCell<Option<surface::SurfaceObserver>>,
    surface_dirty: Cell<bool>,
    scheduled: Cell<bool>,
    // A failed DOM update stops work without marking resource cleanup complete.
    active: Cell<bool>,
    disposed: Cell<bool>,
    error: RefCell<Option<String>>,
    microtasks: Cell<u8>,
    animation_frame: Cell<Option<i32>>,
    animation_callback: RefCell<Option<Closure<dyn FnMut(f64)>>>,
}

/// Own this handle for the mount's lifetime. Dropping it releases browser resources.
pub struct Mount(Rc<Inner>);

/// A browser mount and the host-owned handles created before its first render.
/// Dropping this owner disposes the mount, just like dropping [`Mount`].
pub struct InputMount<I> {
    mount: Mount,
    inputs: I,
}

impl<I> InputMount<I> {
    pub fn mount(&self) -> &Mount {
        &self.mount
    }

    pub fn inputs(&self) -> &I {
        &self.inputs
    }
}

impl<I: Clone + 'static> InputMount<I> {
    /// Queue one mutation batch against this mount's input handles.
    ///
    /// Use `State::set_if_changed` to skip equal values. Admission, scheduling,
    /// and disposal checks are the same as [`UpdateHandle::update`].
    pub fn update_inputs(
        &self,
        update: impl FnOnce(&I, &mut Runtime) + 'static,
    ) -> Result<(), JsValue> {
        let inputs = self.inputs.clone();
        self.mount.handle().update(move |rt| update(&inputs, rt))
    }
}

/// A weak handle for submitting model updates from browser callbacks.
#[derive(Clone)]
pub struct UpdateHandle {
    inner: Weak<Inner>,
    scope: Option<ScopeToken>,
}

impl UpdateHandle {
    /// Admit a mutation to the owning UI queue. Success means admitted, not painted.
    pub fn update(&self, f: impl FnOnce(&mut Runtime) + 'static) -> Result<(), JsValue> {
        let inner = self
            .inner
            .upgrade()
            .filter(|m| m.active.get())
            .ok_or_else(|| JsValue::from_str("mount disposed"))?;

        if self.scope.as_ref().is_some_and(|s| !s.is_alive()) {
            return Err(JsValue::from_str("view scope disposed"));
        }

        if inner.queue.borrow().len() >= 1024 {
            return Err(JsValue::from_str("Refract update queue is full"));
        }

        inner
            .queue
            .borrow_mut()
            .push_back(Queued::Mutation(self.scope.clone(), Box::new(f)));
        schedule(&inner);
        Ok(())
    }
}

impl Mount {
    /// Whether startup reused a matching prerendered tree instead of mounting anew.
    pub fn hydrated(&self) -> bool {
        self.0.dom.borrow().hydrated
    }
    /// Read metadata or submit requests through the normal update handle.
    pub fn surface(&self) -> Rc<refract_core::Surface> {
        self.0.surface_driver.surface()
    }

    /// Resample after an embedding router calls pushState/replaceState itself.
    pub fn refresh_location(&self) {
        surface::request(&self.0);
    }

    /// Submit work for as long as this mount remains active.
    pub fn handle(&self) -> UpdateHandle {
        UpdateHandle {
            inner: Rc::downgrade(&self.0),
            scope: None,
        }
    }

    /// Drop queued work if its owning view unmounts before it runs.
    pub fn scoped_handle(&self, scope: ScopeToken) -> UpdateHandle {
        UpdateHandle {
            inner: Rc::downgrade(&self.0),
            scope: Some(scope),
        }
    }

    /// Latest update revision applied to the DOM.
    pub fn revision(&self) -> u64 {
        self.0.dom.borrow().revision
    }

    /// Cumulative patch-operation count for diagnostics, not an exact browser API count.
    pub fn dom_calls(&self) -> u64 {
        self.0.dom.borrow().calls
    }

    /// Most recent error recorded by an asynchronous flush or scroll request.
    pub fn last_error(&self) -> Option<String> {
        self.0.error.borrow().clone()
    }

    /// Release listeners, observers, app state, and DOM resources. Safe to repeat.
    pub fn dispose(&self) {
        dispose(&self.0)
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        self.dispose()
    }
}

fn dispose(inner: &Inner) {
    if inner.disposed.replace(true) {
        return;
    }

    // Stop incoming work before dropping callbacks and the application they use.
    inner.active.set(false);
    if let Some(id) = inner.animation_frame.take() {
        if let Some(window) = web_sys::window() {
            let _ = window.cancel_animation_frame(id);
        }
    }
    inner.animation_callback.borrow_mut().take();
    inner.queue.borrow_mut().clear();
    inner.listeners.borrow_mut().clear();
    inner.scroll.borrow_mut().take();
    inner.canvases.borrow_mut().take();
    inner.surface.borrow_mut().take();
    if let Some(app) = inner.app.borrow_mut().as_mut() {
        inner.surface_driver.close(app.runtime_mut());
    }
    inner.app.borrow_mut().take();

    let mut dom = inner.dom.borrow_mut();
    dom.root.remove();
    dom.stylesheet.remove();
    for entry in dom.entries.values() {
        crate::rich_text::clear_highlight(&entry.node);
    }
    dom.entries.clear();
    dom.presentation.clear();
    dom.exits.clear();
}

/// Mount a view in a browser element and apply its initial tree synchronously.
pub fn mount(
    host: web_sys::Element,
    view: impl View,
    options: MountOptions,
) -> Result<Mount, JsValue> {
    mount_inner(host, App::new(view), options, false)
}

/// Initialize host inputs in the mount's runtime before the first evaluation.
/// The returned handles stay with the mount; views can receive read-only copies
/// through an environment object.
pub fn mount_with_inputs<V: View, I>(
    host: web_sys::Element,
    options: MountOptions,
    initialize: impl FnOnce(&mut Runtime) -> (V, I),
) -> Result<InputMount<I>, JsValue> {
    let (app, inputs) = App::with_inputs(initialize);
    let mount = mount_inner(host, app, options, false)?;
    Ok(InputMount { mount, inputs })
}

/// Adopt matching prerendered HTML, or mount normally when no snapshot exists.
/// A mismatching initial tree is replaced before effects start. Initial inputs
/// must match the build export; event handlers and reactive state are recreated.
pub fn hydrate(
    host: web_sys::Element,
    view: impl View,
    options: MountOptions,
) -> Result<Mount, JsValue> {
    mount_inner(host, App::new(view), options, true)
}

/// Hydrate using the same initializer and values used during prerendering.
/// Publish newer host values with [`InputMount::update_inputs`] after startup.
/// A mismatching initial tree follows the normal hydration fallback.
pub fn hydrate_with_inputs<V: View, I>(
    host: web_sys::Element,
    options: MountOptions,
    initialize: impl FnOnce(&mut Runtime) -> (V, I),
) -> Result<InputMount<I>, JsValue> {
    let (app, inputs) = App::with_inputs(initialize);
    let mount = mount_inner(host, app, options, true)?;
    Ok(InputMount { mount, inputs })
}

fn direct_child(parent: &Node, attribute: &str) -> Option<web_sys::Element> {
    let children = parent.child_nodes();
    (0..children.length())
        .filter_map(|index| children.item(index))
        .filter_map(|node| node.dyn_into::<web_sys::Element>().ok())
        .find(|element| element.has_attribute(attribute))
}

fn mount_inner(
    host: web_sys::Element,
    mut app: App,
    options: MountOptions,
    hydrate: bool,
) -> Result<Mount, JsValue> {
    let document = host
        .owner_document()
        .ok_or_else(|| JsValue::from_str("host has no document"))?;

    let lease = surface::DocumentLease::claim(&document, options.manage_document)?;

    if matches!(options.sizing, RootSizing::Fill)
        && (host.client_width() == 0 || host.client_height() == 0)
    {
        return Err(JsValue::from_str(
            "fill mount requires a host with nonzero definite dimensions",
        ));
    }

    // Own a root and stylesheet inside the chosen host boundary, leaving any
    // other host content alone when the mount is disposed.
    let parent: Node = if options.shadow {
        if let Some(shadow) = host.shadow_root() {
            if !hydrate
                || (shadow.has_child_nodes()
                    && direct_child(shadow.as_ref(), "data-refract-prerender").is_none())
            {
                return Err(JsValue::from_str(
                    "host already has a shadow root; use a new host element",
                ));
            }
            shadow.into()
        } else {
            let template = if hydrate {
                direct_child(host.as_ref(), "data-refract-prerender")
                    .and_then(|element| element.dyn_into::<web_sys::HtmlTemplateElement>().ok())
            } else {
                None
            };
            let shadow = host.attach_shadow(&ShadowRootInit::new(ShadowRootMode::Open))?;
            // innerHTML/client navigation does not activate declarative shadow
            // roots. Materialize the supplied template without parsing strings.
            if let Some(template) = template {
                shadow.append_child(&template.content())?;
                template.remove();
            }
            shadow.into()
        }
    } else {
        host.clone().into()
    };

    let existing = if hydrate {
        direct_child(&parent, "data-refract-prerender")
    } else {
        None
    };
    let adopting = existing.is_some();
    if existing
        .as_ref()
        .is_some_and(|root| root.get_attribute("data-refract-prerender").as_deref() != Some("1"))
    {
        return Err(JsValue::from_str("unsupported Refract prerender format"));
    }
    let root: HtmlElement = match existing {
        Some(root) => root,
        None => document.create_element("div")?,
    }
    .dyn_into()?;
    root.set_class_name("refract-root");
    if matches!(options.sizing, RootSizing::Fill) {
        root.style().set_property("width", "100%")?;
        root.style().set_property("height", "100%")?;
    }

    let existing_style = if adopting {
        direct_child(&parent, "data-refract-style")
    } else {
        None
    };
    let stylesheet = match existing_style {
        Some(style) if style.tag_name() == "STYLE" => style,
        _ => {
            let style = document.create_element("style")?;
            style.set_text_content(Some(BASE_STYLE));
            parent.append_child(&style)?;
            style
        }
    };
    if let Some(nonce) = options.style_nonce {
        stylesheet.set_attribute("nonce", &nonce)?;
    }

    if !adopting {
        parent.append_child(&root)?;
    }

    let surface_driver = refract_core::SurfaceDriver::install(
        &mut app,
        document.title(),
        None,
        refract_core::SurfaceCapabilities {
            title: options.manage_document,
            navigation: options.manage_document,
        },
    );
    let inner = Rc::new(Inner {
        app: RefCell::new(Some(app)),
        surface_driver,
        surface: RefCell::new(None),
        surface_dirty: Cell::new(true),
        queue: RefCell::new(VecDeque::new()),
        dom: RefCell::new(Dom {
            document,
            root: root.clone(),
            stylesheet,
            entries: HashMap::new(),
            revision: 0,
            calls: 0,
            adopting,
            pending_focus_recovery: None,
            hydrated: false,
            presentation: Default::default(),
            exits: HashMap::new(),
            canvas_ids: HashSet::new(),
            canvas_active: false,
            canvas_prefix: format!(
                "refract-{:x}",
                js_sys::Date::now().to_bits() ^ js_sys::Math::random().to_bits()
            ),
        }),
        listeners: RefCell::new(vec![]),
        captures: RefCell::new(HashMap::new()),
        suppressed_clicks: RefCell::new(HashMap::new()),
        suppressed_context_menu: Cell::new(false),
        scroll: RefCell::new(None),
        canvases: RefCell::new(None),
        scheduled: Cell::new(false),
        active: Cell::new(true),
        disposed: Cell::new(false),
        error: RefCell::new(None),
        microtasks: Cell::new(0),
        animation_frame: Cell::new(None),
        animation_callback: RefCell::new(None),
    });

    // Graph writes request a flush without keeping the mount alive on their own.
    let weak = Rc::downgrade(&inner);
    inner
        .app
        .borrow_mut()
        .as_mut()
        .unwrap()
        .runtime_mut()
        .set_waker(move || {
            if let Some(inner) = weak.upgrade() {
                schedule(&inner)
            }
        });

    let weak = Rc::downgrade(&inner);
    inner
        .app
        .borrow_mut()
        .as_mut()
        .unwrap()
        .runtime_mut()
        .set_message_waker(move || {
            if let Some(inner) = weak.upgrade() {
                schedule(&inner);
            }
        });

    // Observe Tab before it enters the mount, including after pointer use here.
    // Root-only key listeners miss navigation from elsewhere in the document.
    let weak = Rc::downgrade(&inner);
    let callback = Closure::new(move |event: web_sys::Event| {
        if event
            .dyn_ref::<web_sys::KeyboardEvent>()
            .is_some_and(|key| {
                key.key() == "Tab"
                    && !key.ctrl_key()
                    && !key.meta_key()
                    && !key.alt_key()
                    && !key.is_composing()
            })
        {
            if let Some(inner) = weak.upgrade() {
                let _ = inner
                    .dom
                    .borrow()
                    .root
                    .set_attribute("data-refract-input", "keyboard");
            }
        }
    });
    let target: web_sys::EventTarget = inner.dom.borrow().document.clone().into();
    target.add_event_listener_with_callback_and_bool(
        "keydown",
        callback.as_ref().unchecked_ref(),
        true,
    )?;
    inner.listeners.borrow_mut().push(Listener {
        root: target,
        name: "keydown",
        callback,
        capture: true,
    });

    let weak = Rc::downgrade(&inner);
    let callback = Closure::new(move |_: web_sys::Event| {
        if let Some(inner) = weak.upgrade() {
            events::observe_selection(&inner);
        }
    });
    let target: web_sys::EventTarget = inner.dom.borrow().document.clone().into();
    target
        .add_event_listener_with_callback("selectionchange", callback.as_ref().unchecked_ref())?;
    inner.listeners.borrow_mut().push(Listener {
        root: target,
        name: "selectionchange",
        callback,
        capture: false,
    });

    // A downloaded font can change plain content heights without resizing the
    // control's assigned box. Reuse the geometry pass once font loading settles.
    if let Ok(target) = js_sys::Reflect::get(
        inner.dom.borrow().document.as_ref(),
        &JsValue::from_str("fonts"),
    )
    .and_then(|fonts| fonts.dyn_into::<web_sys::EventTarget>())
    {
        let weak = Rc::downgrade(&inner);
        let callback = Closure::new(move |_: web_sys::Event| {
            if let Some(inner) = weak.upgrade() {
                scroll::request(&inner);
            }
        });
        target
            .add_event_listener_with_callback("loadingdone", callback.as_ref().unchecked_ref())?;
        inner.listeners.borrow_mut().push(Listener {
            root: target,
            name: "loadingdone",
            callback,
            capture: false,
        });
    }

    // Delegate input from the root. Scroll uses capture because native scroll
    // events do not bubble, and its geometry reads are batched separately.
    for name in [
        "click",
        "input",
        "compositionstart",
        "keydown",
        "keyup",
        "focusin",
        "focusout",
        "pointerdown",
        "pointermove",
        "pointerup",
        "pointercancel",
        "pointerenter",
        "pointerleave",
        "lostpointercapture",
        "compositionend",
        "scroll",
        "wheel",
        "copy",
        "cut",
        "paste",
        "contextmenu",
        "select",
    ] {
        let weak = Rc::downgrade(&inner);
        let callback = Closure::new(move |event: web_sys::Event| {
            if let Some(inner) = weak.upgrade() {
                if event.type_() == "scroll" {
                    scroll::request(&inner);
                } else {
                    dispatch(&inner, &event)
                }
            }
        });

        let registration = if name == "wheel" {
            let options = web_sys::AddEventListenerOptions::new();
            options.set_passive(false);
            root.add_event_listener_with_callback_and_add_event_listener_options(
                name,
                callback.as_ref().unchecked_ref(),
                &options,
            )
        } else {
            root.add_event_listener_with_callback_and_bool(
                name,
                callback.as_ref().unchecked_ref(),
                matches!(name, "scroll" | "pointerenter" | "pointerleave" | "select"),
            )
        };
        if let Err(error) = registration {
            dispose(&inner);
            return Err(error);
        }

        inner.listeners.borrow_mut().push(Listener {
            root: root.clone().into(),
            name,
            callback,
            capture: matches!(name, "scroll" | "pointerenter" | "pointerleave" | "select"),
        });
    }

    *inner.canvases.borrow_mut() = Some(canvas::CanvasObserver::new(&inner)?);

    match scroll::ScrollObserver::new(&inner) {
        Ok(scroll) => *inner.scroll.borrow_mut() = Some(scroll),
        Err(error) => {
            dispose(&inner);
            return Err(error);
        }
    }

    match surface::SurfaceObserver::new(
        &inner,
        host,
        matches!(options.sizing, RootSizing::Fill),
        lease,
    ) {
        Ok(observer) => *inner.surface.borrow_mut() = Some(observer),
        Err(error) => {
            dispose(&inner);
            return Err(error);
        }
    }

    // Return a usable initial tree, or clean up the partially initialized mount.
    if let Err(error) = flush(&inner) {
        dispose(&inner);
        return Err(error);
    }

    Ok(Mount(inner))
}

/// Coalesce pending writes into one flush; callbacks may outlive a disposed mount.
fn animation_now() -> std::time::Duration {
    std::time::Duration::from_secs_f64(
        web_sys::window().unwrap().performance().unwrap().now() / 1000.0,
    )
}

fn request_animation(inner: &Rc<Inner>) -> Result<(), JsValue> {
    if !inner.active.get()
        || inner.animation_frame.get().is_some()
        || !(inner.dom.borrow().presentation.is_animating() || inner.dom.borrow().canvas_active)
    {
        return Ok(());
    }
    if inner.animation_callback.borrow().is_none() {
        let weak = Rc::downgrade(inner);
        let callback = Closure::wrap(Box::new(move |timestamp: f64| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.animation_frame.set(None);
            if !inner.active.get() {
                return;
            }
            let result = (|| -> Result<(), JsValue> {
                let mut dom = inner.dom.borrow_mut();
                let samples = dom
                    .presentation
                    .advance(std::time::Duration::from_secs_f64(timestamp / 1000.0));
                for (id, element) in samples {
                    if let Some(entry) = dom.entries.get_mut(&id) {
                        let css = crate::style::css(&element);
                        let style = entry.node.style();
                        let mut calls = 0;
                        for key in entry.styles.keys() {
                            if !css.contains_key(key) {
                                style.remove_property(key)?;
                                calls += 1;
                            }
                        }
                        for (key, value) in &css {
                            if entry.styles.get(key) != Some(value) {
                                style.set_property(key, value)?;
                                calls += 1;
                            }
                        }
                        entry.styles = css;
                        dom.calls += calls;
                    }
                }
                dom.animate_exits(std::time::Duration::from_secs_f64(timestamp / 1000.0))?;
                dom.draw_canvases(std::time::Duration::from_secs_f64(timestamp / 1000.0))?;
                Ok(())
            })();
            if let Err(error) = result.and_then(|_| request_animation(&inner)) {
                inner.active.set(false);
                *inner.error.borrow_mut() = Some(format!("{error:?}"));
                web_sys::console::error_1(&error);
            }
            scroll::request(&inner);
        }) as Box<dyn FnMut(f64)>);
        *inner.animation_callback.borrow_mut() = Some(callback);
    }
    let callback = inner.animation_callback.borrow();
    let id = web_sys::window()
        .unwrap()
        .request_animation_frame(callback.as_ref().unwrap().as_ref().unchecked_ref())?;
    inner.animation_frame.set(Some(id));
    Ok(())
}

fn schedule(inner: &Rc<Inner>) {
    if !inner.active.get() || inner.scheduled.replace(true) {
        return;
    }

    let weak = Rc::downgrade(inner);
    let callback = Closure::once_into_js(move || {
        if let Some(inner) = weak.upgrade() {
            inner.scheduled.set(false);
            if !inner.active.get() {
                return;
            }

            if let Err(error) = flush(&inner) {
                web_sys::console::error_1(&error);
                *inner.error.borrow_mut() = Some(format!("{error:?}"));
            }
        }
    });

    let callback: &Function = callback.unchecked_ref();
    let window = web_sys::window().expect("browser window");

    // Yield to the browser when follow-up updates keep extending the microtask chain.
    let count = inner.microtasks.get();
    if count >= 16 {
        inner.microtasks.set(0);
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(callback, 0);
    } else {
        inner.microtasks.set(count + 1);
        window.queue_microtask(callback);
    }
}

/// Drain admitted work, apply the resulting host patches, then commit core state.
fn flush(inner: &Rc<Inner>) -> Result<(), JsValue> {
    let mut app = inner
        .app
        .try_borrow_mut()
        .map_err(|_| JsValue::from_str("reentrant commit"))?;
    let Some(app) = app.as_mut() else {
        return Ok(());
    };

    if inner.surface_dirty.replace(false) {
        if let Some(surface) = inner.surface.borrow().as_ref() {
            surface.sample(inner, app.runtime_mut())?;
        }
    }

    // Bound each drain so a sustained queue can still make progress through commit.
    for _ in 0..128 {
        let command = inner.queue.borrow_mut().pop_front();
        match command {
            Some(Queued::Mutation(scope, action)) => {
                // The owning view may have unmounted since this work was queued.
                if scope.is_none_or(|scope| scope.is_alive()) {
                    app.mutate(action);
                }
            }
            Some(Queued::Event(id, event)) => {
                app.dispatch_event_with_geometry(id, event, |id| inner.dom.borrow().geometry(id));
            }
            Some(Queued::Focus(target)) => app.observe_focus(target),
            None => break,
        }
    }

    if !inner.queue.borrow().is_empty() {
        schedule(inner);
    }

    app.runtime_mut().drain_messages();
    let pending = app
        .prepare()
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let committed = pending.is_some();
    if let Some(pending) = pending {
        inner.dom.borrow().validate(&pending.update)?;

        // Property-only updates keep the existing observer subscriptions unless
        // they change which scroll behavior needs to be tracked.
        let reconnect_scroll = pending.update.patches.iter().any(|patch| match patch {
            Patch::Create(..) | Patch::Remove(..) | Patch::Children(..) => true,
            Patch::Update(id, element) => {
                inner.dom.borrow().entries[id].element.scroll != element.scroll
            }
        });

        // Release the mutable DOM borrow before reconnecting observers.
        let result = inner.dom.borrow_mut().apply(&pending.update);
        let result = result.and_then(|()| {
            events::reconcile_capture(inner);
            if reconnect_scroll {
                if let Some(canvases) = inner.canvases.borrow().as_ref() {
                    canvases.reconnect(&inner.dom.borrow());
                }
                if let Some(scroll) = inner.scroll.borrow().as_ref() {
                    scroll.reconnect(&inner.dom.borrow())?;
                }
            }

            scroll::request(inner);
            Ok(())
        });

        match result {
            Ok(()) => app
                .commit(pending)
                .map_err(|e| JsValue::from_str(&e.to_string()))?,
            Err(error) => {
                // Once DOM mutation begins the previous tree is not a safe diff baseline.
                inner.active.set(false);
                inner.listeners.borrow_mut().clear();
                inner.surface.borrow_mut().take();
                inner.surface_driver.close(app.runtime_mut());
                app.dispose();

                let dom = inner.dom.borrow();
                dom.root.set_text_content(Some(
                    "Refract could not update this application. Remount to recover.",
                ));
                return Err(error);
            }
        }
    }

    field_sizing::measure(&inner.dom.borrow())?;
    let request = app
        .take_focus_request()
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let recovered = inner.dom.borrow_mut().pending_focus_recovery.take();
    if let Some(target) = request.or_else(|| recovered.map(Some)) {
        // Resolve the final target before focusing. An explicit request overrides
        // recovery; a surviving fallback gets normal browser reveal behavior.
        // Keep the DOM borrow during the native call to suppress reentrant pairs.
        // Confirm the actual result once the call returns.
        inner.dom.borrow_mut().request_focus(target)?;
    }
    if committed || request.is_some() {
        let focused = inner.dom.borrow().focused_id();
        app.confirm_focus(focused);
    }

    if let Some(surface) = inner.surface.borrow().as_ref() {
        surface.apply(inner, app.runtime_mut());
    }
    inner.dom.borrow_mut().draw_canvases(animation_now())?;
    request_animation(inner)?;
    Ok(())
}

/// Translate browser input into semantic events for the nearest eligible owner.
fn dispatch(inner: &Rc<Inner>, event: &web_sys::Event) {
    if !inner.active.get() {
        return;
    }

    if !inner.scheduled.get() {
        inner.microtasks.set(0);
    }
    if events::dispatch(inner, event) {
        return;
    }
    let event_type = event.type_();

    // Walk the composed path so delegation works inside the shadow root and
    // clicks on child content can reach their owning activation target.
    let path = event.composed_path();
    for target in path.iter() {
        let Ok(node) = target.dyn_into::<HtmlElement>() else {
            continue;
        };

        let Some(id) = node
            .get_attribute("data-refract-id")
            .and_then(|v| v.parse::<u64>().ok())
            .map(ElementId)
        else {
            continue;
        };

        let message = {
            let mut dom = match inner.dom.try_borrow_mut() {
                Ok(dom) => dom,
                Err(_) => return,
            };

            let Some(entry) = dom.entries.get_mut(&id) else {
                continue;
            };

            // IDs alone are not enough: an event may come from another mount
            // or a node that no longer matches this retained entry.
            if entry.node != node || entry.element.disabled {
                continue;
            }

            match event_type.as_str() {
                "click" if entry.element.interaction == Some(Interaction::Activate) => {
                    Some(UiEvent::Press)
                }
                "keydown" if !entry.composing => {
                    event.dyn_ref::<web_sys::KeyboardEvent>().and_then(|key| {
                        if entry.element.interaction == Some(Interaction::Activate)
                            && !key.is_composing()
                            && matches!(key.key().as_str(), "Enter" | " ")
                        {
                            key.prevent_default();
                            return (!key.repeat()).then_some(UiEvent::Press);
                        }

                        // Multiline Enter edits text; Command/Ctrl+Enter submits.
                        let submit = key.key() == "Enter"
                            && !key.is_composing()
                            && entry.element.kind == ElementKind::TextInput
                            && (entry
                                .element
                                .input
                                .as_ref()
                                .is_some_and(|input| !input.multiline)
                                || key.meta_key()
                                || key.ctrl_key());
                        if submit {
                            key.prevent_default();
                            (!key.repeat()).then_some(UiEvent::Submit)
                        } else {
                            None
                        }
                    })
                }
                "compositionstart" if entry.element.input.is_some() => {
                    entry.composing = true;
                    entry.pending_value = None;
                    None
                }
                "compositionend" if entry.element.input.is_some() => {
                    entry.composing = false;
                    // A model write during composition wins over provisional
                    // browser text; otherwise publish the completed IME edit.
                    let value = entry
                        .pending_value
                        .take()
                        .unwrap_or_else(|| input_value(&node));
                    let input = entry.element.input.as_ref().expect("composing input");
                    if input.rich_text {
                        let _ = crate::rich_text::render(
                            &node,
                            &value,
                            &input.spans,
                            input.highlight,
                            &input.highlights,
                        );
                    } else {
                        set_value(&node, &value);
                    }
                    Some(UiEvent::Input(value))
                }
                "input" if entry.element.kind == ElementKind::TextInput && !entry.composing => {
                    Some(UiEvent::Input(input_value(&node)))
                }
                _ => None,
            }
        };

        // Dispatch immediately when possible, preserving FIFO order if work is queued.
        if let Some(message) = message {
            if matches!(message, UiEvent::Input(_)) {
                events::publish_selection(inner, id);
            }
            if inner.queue.borrow().is_empty() {
                if let Ok(mut app) = inner.app.try_borrow_mut() {
                    if let Some(app) = app.as_mut() {
                        // Input handlers need the same scroll-aware geometry as
                        // pointer/key handlers (for example, inline suggestions).
                        if app
                            .dispatch_event_with_geometry(id, message, |id| {
                                inner.dom.borrow().geometry(id)
                            })
                            .handled
                        {
                            break;
                        }
                    }
                    continue;
                }
            }

            if inner.queue.borrow().len() < 1024 {
                inner
                    .queue
                    .borrow_mut()
                    .push_back(Queued::Event(id, message));
                schedule(inner);
            } else {
                web_sys::console::error_1(&JsValue::from_str("Refract event queue is full"));
            }

            break;
        }
    }
}

fn input_value(node: &HtmlElement) -> String {
    if node.has_attribute("data-refract-rich") {
        return crate::rich_text::value(node);
    }
    if let Some(input) = node.dyn_ref::<HtmlInputElement>() {
        input.value()
    } else if let Some(input) = node.dyn_ref::<HtmlTextAreaElement>() {
        input.value()
    } else {
        String::new()
    }
}

/// Browser controls and the public field API use UTF-16 offsets.
pub(super) fn input_selection(node: &HtmlElement) -> Option<refract_core::TextSelection> {
    if node.has_attribute("data-refract-rich") {
        return crate::rich_text::selection(node);
    }
    let (start, end, direction) = if let Some(input) = node.dyn_ref::<web_sys::HtmlInputElement>() {
        (
            input.selection_start().ok().flatten()?,
            input.selection_end().ok().flatten()?,
            input.selection_direction().ok().flatten(),
        )
    } else if let Some(input) = node.dyn_ref::<web_sys::HtmlTextAreaElement>() {
        (
            input.selection_start().ok().flatten()?,
            input.selection_end().ok().flatten()?,
            input.selection_direction().ok().flatten(),
        )
    } else {
        return None;
    };
    let (anchor, focus) = if direction.as_deref() == Some("backward") {
        (end, start)
    } else {
        (start, end)
    };
    Some(refract_core::TextSelection { anchor, focus })
}

fn set_input_selection(node: &HtmlElement, selection: refract_core::TextSelection) {
    if node.has_attribute("data-refract-rich") {
        crate::rich_text::set_selection(node, selection);
        return;
    }
    let start = selection.anchor.min(selection.focus);
    let end = selection.anchor.max(selection.focus);
    let direction = if selection.anchor > selection.focus {
        "backward"
    } else {
        "forward"
    };
    if let Some(input) = node.dyn_ref::<web_sys::HtmlInputElement>() {
        let _ = input.set_selection_range_with_direction(start, end, direction);
    } else if let Some(input) = node.dyn_ref::<web_sys::HtmlTextAreaElement>() {
        let _ = input.set_selection_range_with_direction(start, end, direction);
    }
}

/// Preserve selection when applying model text; equal values leave the editor alone.
fn set_value(node: &HtmlElement, value: &str) {
    if node.has_attribute("data-refract-rich") {
        let _ = crate::rich_text::render(node, value, &[], None, &[]);
        return;
    }
    // Browser selection offsets count UTF-16 code units, not Rust UTF-8 bytes.
    let length = value.encode_utf16().count() as u32;
    if let Some(input) = node.dyn_ref::<HtmlInputElement>() {
        if input.value() != value {
            let selection = (
                input.selection_start().ok().flatten(),
                input.selection_end().ok().flatten(),
            );
            input.set_value(value);
            if let (Some(start), Some(end)) = selection {
                let _ = input.set_selection_range(start.min(length), end.min(length));
            }
        }
    } else if let Some(input) = node.dyn_ref::<HtmlTextAreaElement>() {
        if input.value() != value {
            let selection = (
                input.selection_start().ok().flatten(),
                input.selection_end().ok().flatten(),
            );
            input.set_value(value);
            if let (Some(start), Some(end)) = selection {
                let _ = input.set_selection_range(start.min(length), end.min(length));
            }
        }
    }
}

impl Dom {
    /// Check IDs, properties and ordered element children before taking ownership.
    /// No app effects have run and no snapshot nodes have been changed yet.
    fn adopt(&mut self, update: &Update) -> Result<bool, JsValue> {
        let nodes = self.root.query_selector_all("[data-refract-id]")?;
        let mut available = HashMap::new();
        for index in 0..nodes.length() {
            let Some(node) = nodes
                .item(index)
                .and_then(|n| n.dyn_into::<HtmlElement>().ok())
            else {
                return Ok(false);
            };
            let Some(id) = node
                .get_attribute("data-refract-id")
                .and_then(|id| id.parse::<u64>().ok())
            else {
                return Ok(false);
            };
            if available.insert(ElementId(id), node).is_some() {
                return Ok(false);
            }
        }
        let mut entries = HashMap::new();
        for patch in &update.patches {
            if let Patch::Create(id, element) = patch {
                let Some(node) = available.remove(id) else {
                    return Ok(false);
                };
                if !node
                    .tag_name()
                    .eq_ignore_ascii_case(crate::html::tag(element))
                {
                    return Ok(false);
                }
                let attributes = crate::html::attributes(*id, element);
                if node.get_attribute_names().length() as usize != attributes.len() {
                    return Ok(false);
                }
                for (key, value) in attributes {
                    if node.get_attribute(key).as_deref() != Some(value.as_str()) {
                        return Ok(false);
                    }
                }
                if element.kind == ElementKind::Text
                    && node.text_content().as_deref() != Some(element.text.as_str())
                {
                    return Ok(false);
                }
                if element
                    .input
                    .as_ref()
                    .is_some_and(|input| input_value(&node) != input.value)
                {
                    // V1 has no event replay: a modified form value cannot silently
                    // become a different initial Rust model. Remount consistently.
                    return Ok(false);
                }
                entries.insert(
                    *id,
                    Entry {
                        node,
                        element: element.clone(),
                        styles: crate::style::css(element),
                        composing: false,
                        pending_value: None,
                        image_url: None,
                        scroll_tracker: Default::default(),
                        canvas: canvas::CanvasDom {
                            visible: true,
                            ..Default::default()
                        },
                    },
                );
            }
        }
        if !available.is_empty() {
            return Ok(false);
        }
        let children: HashMap<_, _> = update
            .patches
            .iter()
            .filter_map(|patch| {
                if let Patch::Children(parent, children) = patch {
                    Some((*parent, children.as_slice()))
                } else {
                    None
                }
            })
            .collect();
        for (parent, node) in std::iter::once((None, &self.root))
            .chain(entries.iter().map(|(id, entry)| (Some(*id), &entry.node)))
        {
            let expected = children.get(&parent).copied().unwrap_or_default();
            let actual = node.child_nodes();
            let text_leaf = parent.is_some_and(|id| {
                let element = &entries[&id].element;
                element.kind == ElementKind::Text
                    || element.input.as_ref().is_some_and(|input| input.multiline)
            });
            if parent.is_some_and(|id| {
                matches!(
                    entries[&id].element.kind,
                    ElementKind::Canvas | ElementKind::Shader
                )
            }) {
                if !expected.is_empty()
                    || actual.length() != 1
                    || !node.first_element_child().is_some_and(|svg| {
                        svg.local_name() == "svg"
                            && svg.namespace_uri().as_deref() == Some("http://www.w3.org/2000/svg")
                    })
                {
                    return Ok(false);
                }
            } else if text_leaf && expected.is_empty() {
                // Text must be literal text, not an unexpected element with the same contents.
                if (0..actual.length())
                    .filter_map(|index| actual.item(index))
                    .any(|node| node.node_type() != Node::TEXT_NODE)
                {
                    return Ok(false);
                }
            } else if actual.length() as usize != expected.len()
                || expected.iter().enumerate().any(|(index, id)| {
                    !actual
                        .item(index as u32)
                        .is_some_and(|node| node.is_same_node(Some(entries[id].node.as_ref())))
                })
            {
                return Ok(false);
            }
        }
        self.entries = entries;
        Ok(true)
    }

    /// Reject stale revisions and invalid patch targets before mutating the DOM.
    fn validate(&self, update: &Update) -> Result<(), JsValue> {
        if update.base_revision != self.revision {
            return Err(JsValue::from_str("DOM revision mismatch"));
        }

        // Validate only patch targets. Copying the retained registry here would
        // turn every single-leaf update into O(total mounted elements) work.
        let mut created = HashSet::new();
        for patch in &update.patches {
            match patch {
                Patch::Create(id, _) => {
                    if self.entries.contains_key(id) || !created.insert(*id) {
                        return Err(JsValue::from_str("duplicate DOM identity"));
                    }
                }
                Patch::Update(id, _) | Patch::Remove(id) => {
                    if !self.entries.contains_key(id) && !created.contains(id) {
                        return Err(JsValue::from_str("unknown DOM target"));
                    }
                }
                Patch::Children(parent, list) => {
                    let exists =
                        |id: &ElementId| self.entries.contains_key(id) || created.contains(id);
                    if parent.is_some_and(|id| !exists(&id)) || list.iter().any(|id| !exists(id)) {
                        return Err(JsValue::from_str("unknown DOM child"));
                    }
                }
            }
        }
        Ok(())
    }

    fn owned_id(&self, node: &web_sys::Element) -> Option<ElementId> {
        let id = ElementId(node.get_attribute("data-refract-id")?.parse().ok()?);
        self.entries
            .get(&id)
            .filter(|entry| entry.node.is_same_node(Some(node)))
            .map(|_| id)
    }

    fn focused_id(&self) -> Option<ElementId> {
        self.active_element()
            .as_ref()
            .and_then(|node| self.owned_id(node))
    }

    fn request_focus(&mut self, target: Option<ElementId>) -> Result<(), JsValue> {
        if let Some(id) = target {
            if let Some(entry) = self.entries.get(&id).filter(|e| !e.element.disabled) {
                entry.node.focus()?;
                if let Some(input) = entry.element.input.as_ref().filter(|input| input.rich_text) {
                    if let Some(selection) = input.selection {
                        set_input_selection(&entry.node, selection);
                    }
                }
            }
        } else if let Some(id) = self.focused_id() {
            self.entries[&id].node.blur()?;
        }
        Ok(())
    }

    fn active_element(&self) -> Option<web_sys::Element> {
        self.root
            .get_root_node()
            .dyn_into::<web_sys::ShadowRoot>()
            .ok()
            .and_then(|root| root.active_element())
            .or_else(|| self.document.active_element())
    }

    fn capture_exits(&mut self) -> Result<(), JsValue> {
        let ids: Vec<_> = self
            .presentation
            .exit_ids()
            .filter(|id| !self.exits.contains_key(id))
            .collect();
        for id in ids {
            let Some(entry) = self.entries.get(&id) else {
                continue;
            };
            let images = self
                .entries
                .values()
                .filter(|e| entry.node.contains(Some(&e.node)))
                .filter_map(|e| e.image_url.clone())
                .collect();
            let mut path = vec![entry.node.clone()];
            let mut parent = entry.node.parent_element();
            while let Some(node) = parent {
                if node.is_same_node(Some(self.root.as_ref())) {
                    break;
                }
                parent = node.parent_element();
                path.push(node.dyn_into::<HtmlElement>()?);
            }
            path.reverse();
            let container: HtmlElement = self.document.create_element("div")?.dyn_into()?;
            container.set_attribute("data-refract-exit", "")?;
            container.set_attribute("aria-hidden", "true")?;
            container.set_attribute("inert", "")?;
            let style = container.style();
            for (key, value) in [
                ("position", "absolute"),
                ("left", "0"),
                ("top", "0"),
                ("pointer-events", "none"),
            ] {
                style.set_property(key, value)?;
            }
            style.set_property("width", &format!("{}px", self.root.client_width()))?;
            style.set_property("height", &format!("{}px", self.root.client_height()))?;
            let mut parent = container.clone();
            let mut target = None;
            let mut scrolls = Vec::new();
            for (index, original) in path.iter().enumerate() {
                let deep = index + 1 == path.len();
                let clone: HtmlElement = original.clone_node_with_deep(deep)?.dyn_into()?;
                if deep {
                    crate::shader::copy_shader_canvases(original, &clone);
                }
                clone.remove_attribute("data-refract-id")?;
                let nodes = clone.query_selector_all("[data-refract-id]")?;
                for i in 0..nodes.length() {
                    if let Some(node) = nodes
                        .item(i)
                        .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
                    {
                        node.remove_attribute("data-refract-id")?;
                    }
                }
                let style = clone.style();
                if !deep {
                    // Ancestors preserve geometry and clipping, not their own paint.
                    style.set_property("background", "none")?;
                    style.set_property("border-color", "transparent")?;
                    style.set_property("box-shadow", "none")?;
                    style.set_property("outline", "none")?;
                    style.set_property("backdrop-filter", "none")?;
                }
                style.set_property("position", "absolute")?;
                style.set_property("left", &format!("{}px", original.offset_left()))?;
                style.set_property("top", &format!("{}px", original.offset_top()))?;
                style.set_property_with_priority(
                    "width",
                    &format!("{}px", original.offset_width()),
                    "important",
                )?;
                style.set_property_with_priority(
                    "height",
                    &format!("{}px", original.offset_height()),
                    "important",
                )?;
                style.set_property("max-width", "none")?;
                style.set_property("max-height", "none")?;
                style.set_property("min-width", "0")?;
                style.set_property("min-height", "0")?;
                style.set_property("pointer-events", "none")?;
                parent.append_child(&clone)?;
                scrolls.push((clone.clone(), original.scroll_left(), original.scroll_top()));
                if deep {
                    target = Some(clone.clone());
                }
                parent = clone;
            }
            self.root.append_child(&container)?;
            for (node, x, y) in scrolls {
                node.set_scroll_left(x);
                node.set_scroll_top(y);
            }
            let node = target.unwrap();
            let transform = node.style().get_property_value("transform")?;
            let opacity = node
                .style()
                .get_property_value("opacity")?
                .parse()
                .unwrap_or(1.0);
            self.exits.insert(
                id,
                ExitDom {
                    container,
                    node,
                    transform,
                    opacity,
                    _images: images,
                },
            );
        }
        Ok(())
    }

    fn animate_exits(&mut self, now: std::time::Duration) -> Result<(), JsValue> {
        let ids: Vec<_> = self.exits.keys().copied().collect();
        for id in ids {
            if let Some(effect) = self.presentation.exit_effect(id, now) {
                let exit = &self.exits[&id];
                let style = exit.node.style();
                style.set_property("opacity", &(exit.opacity * effect.opacity).to_string())?;
                style.set_property(
                    "transform",
                    &format!(
                        "translate({}px, {}px) scale({}) {}",
                        effect.offset_x, effect.offset_y, effect.scale, exit.transform
                    ),
                )?;
                self.calls += 2;
            } else if let Some(exit) = self.exits.remove(&id) {
                exit.container.remove();
                self.calls += 1;
            }
        }
        Ok(())
    }

    /// Apply a validated batch while retaining nodes and focus wherever possible.
    fn apply(&mut self, update: &Update) -> Result<(), JsValue> {
        let now = animation_now();
        self.presentation.apply(update, now);
        for patch in &update.patches {
            match patch {
                Patch::Create(id, e) if e.canvas.is_some() => {
                    self.canvas_ids.insert(*id);
                }
                Patch::Remove(id) => {
                    self.canvas_ids.remove(id);
                }
                _ => {}
            }
        }
        self.capture_exits()?;
        if std::mem::take(&mut self.adopting) {
            let adopted = self.adopt(update)?;
            self.root.remove_attribute("data-refract-prerender")?;
            if adopted {
                self.hydrated = true;
                for entry in self.entries.values() {
                    if entry
                        .element
                        .input
                        .as_ref()
                        .is_some_and(|input| input.rich_text && input.highlight.is_none())
                    {
                        crate::rich_text::refresh_active_highlight(&entry.node);
                    }
                }
                self.revision = update.revision;
                return Ok(());
            }
            // Validate the whole snapshot before adopting any of it. A changed
            // initial view gets one clean mount, without duplicate DOM or effects.
            self.root.set_text_content(None);
        }
        // Document.activeElement identifies the host when focus is in a shadow
        // tree, so consult that tree first to find the actual focused control.
        let active = self.active_element();

        let active_id = active.as_ref().and_then(|node| {
            let id = ElementId(node.get_attribute("data-refract-id")?.parse().ok()?);
            self.entries
                .get(&id)
                .filter(|entry| entry.node.is_same_node(Some(node)))
                .map(|_| id)
        });
        let retained_selection = active_id.and_then(|id| input_selection(&self.entries[&id].node));
        let recover = active_id.filter(|focused| {
            update.patches.iter().any(|patch| match patch {
                Patch::Remove(id) => id == focused,
                Patch::Update(id, element) => {
                    id == focused
                        && (element.disabled
                            || (self.entries[id].element.is_focusable() && !element.is_focusable()))
                }
                _ => false,
            })
        });
        let candidates = if let Some(focused) = recover {
            // DOM order is tab order for Refract's zero/-one tab indices.
            let nodes = self.root.query_selector_all("[data-refract-id]")?;
            let order: Vec<_> = (0..nodes.length())
                .filter_map(|i| {
                    let node = nodes.item(i)?.dyn_into::<HtmlElement>().ok()?;
                    let id = ElementId(node.get_attribute("data-refract-id")?.parse().ok()?);
                    self.entries
                        .get(&id)
                        .filter(|entry| entry.node == node)
                        .map(|_| id)
                })
                .collect();
            order
                .iter()
                .position(|id| *id == focused)
                .map(|index| {
                    order[index + 1..]
                        .iter()
                        .chain(order[..index].iter().rev())
                        .copied()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        for patch in &update.patches {
            match patch {
                Patch::Create(id, element) => {
                    let tag = crate::html::tag(element);

                    let node: HtmlElement = self.document.create_element(tag)?.dyn_into()?;
                    node.set_attribute("data-refract-id", &id.0.to_string())?;
                    node.set_class_name("refract-node");
                    let mut entry = Entry {
                        node,
                        element: element.clone(),
                        styles: BTreeMap::new(),
                        composing: false,
                        pending_value: None,
                        image_url: None,
                        scroll_tracker: Default::default(),
                        canvas: canvas::CanvasDom {
                            visible: true,
                            ..Default::default()
                        },
                    };
                    let displayed = self
                        .presentation
                        .element(*id, now)
                        .unwrap_or_else(|| element.clone());
                    self.calls += apply_properties(&mut entry, &displayed, true)?;
                    entry.element = element.clone();
                    self.calls += 1;
                    self.entries.insert(*id, entry);
                }
                Patch::Update(id, element) => {
                    let displayed = self
                        .presentation
                        .element(*id, now)
                        .unwrap_or_else(|| element.clone());
                    let entry = self.entries.get_mut(id).unwrap();
                    self.calls += apply_properties(entry, &displayed, false)?;
                    entry.element = element.clone();
                }
                Patch::Children(parent, list) => {
                    let parent = parent
                        .and_then(|id| self.entries.get(&id))
                        .map(|e| e.node.clone())
                        .unwrap_or_else(|| self.root.clone());

                    // Keep matching nodes in place and move only nodes out of order.
                    let mut anchor = parent.first_child();
                    for id in list {
                        let child: &Node = self.entries[id].node.as_ref();
                        if anchor.as_ref().is_some_and(|n| n.is_same_node(Some(child))) {
                            anchor = child.next_sibling();
                        } else {
                            parent.insert_before(child, anchor.as_ref())?;
                            self.calls += 1;
                        }
                    }
                    // Children removed or moved elsewhere are handled by subsequent operations.
                }
                Patch::Remove(id) => {
                    if let Some(entry) = self.entries.remove(id) {
                        crate::rich_text::clear_highlight(&entry.node);
                        entry.node.remove();
                        self.calls += 1;
                    }
                }
            }
        }

        if recover.is_some() {
            if let Some(element) = active
                .as_ref()
                .and_then(|node| node.dyn_ref::<HtmlElement>())
            {
                let _ = element.blur();
            }
            self.pending_focus_recovery = candidates.into_iter().find(|id| {
                self.entries
                    .get(id)
                    .is_some_and(|entry| entry.element.is_focusable())
            });
        } else if let Some(active) = active {
            // Moving a retained node may blur it. Restore only that same node;
            // unrelated updates must never steal focus from another mount.
            if self.root.contains(Some(&active)) && self.active_element().as_ref() != Some(&active)
            {
                if let Some(element) = active.dyn_ref::<HtmlElement>() {
                    let options = web_sys::FocusOptions::new();
                    options.set_prevent_scroll(true);
                    let _ = element.focus_with_options(&options);
                }
            }
        }

        // insertBefore can reset a retained contenteditable's caret even when
        // its text and model selection were already applied earlier in the patch.
        if recover.is_none()
            && update
                .patches
                .iter()
                .any(|p| matches!(p, Patch::Children(..)))
        {
            if let Some(entry) = active_id.and_then(|id| self.entries.get(&id)) {
                if !entry.composing {
                    if let Some(selection) = entry
                        .element
                        .input
                        .as_ref()
                        .and_then(|input| input.selection)
                        .or(retained_selection)
                    {
                        set_input_selection(&entry.node, selection);
                    }
                }
            }
        }
        for entry in self.entries.values() {
            if entry
                .element
                .input
                .as_ref()
                .is_some_and(|input| input.rich_text && input.highlight.is_none())
            {
                crate::rich_text::refresh_active_highlight(&entry.node);
            }
        }
        self.revision = update.revision;
        Ok(())
    }
}

/// Diff against the last applied description and retain browser-owned editing state.
fn apply_properties(entry: &mut Entry, new: &Element, initial: bool) -> Result<u64, JsValue> {
    let mut calls = 0;
    let old = &entry.element;
    let node = &entry.node;

    // Update the existing text node where possible to preserve its identity.
    if new.kind == ElementKind::Text && (initial || new.text != old.text) {
        if let Some(text) = node
            .first_child()
            .filter(|node| node.node_type() == Node::TEXT_NODE)
        {
            text.set_node_value(Some(&new.text));
        } else {
            node.set_text_content(Some(&new.text));
        }
        calls += 1;
    }

    // Optional attributes must be removed when their semantic value disappears.
    for (key, value, previous) in [
        ("aria-label", new.label.as_deref(), old.label.as_deref()),
        ("role", new.role.as_deref(), old.role.as_deref()),
        (
            "placeholder",
            new.input
                .as_ref()
                .and_then(|input| input.placeholder.as_deref()),
            old.input
                .as_ref()
                .and_then(|input| input.placeholder.as_deref()),
        ),
    ] {
        if initial || value != previous {
            if let Some(value) = value {
                node.set_attribute(key, value)?;
            } else {
                node.remove_attribute(key)?;
            }
            calls += 1;
        }
    }

    if initial || new.source != old.source {
        let image_url = new
            .source
            .as_ref()
            .map(|source| crate::image::ImageUrl::new(source).map(Rc::new))
            .transpose()?;
        if let Some(url) = &image_url {
            node.set_attribute("src", url.as_str())?;
        } else {
            node.remove_attribute("src")?;
        }
        // Release the previous Blob URL only after installing the new source.
        entry.image_url = image_url;
        calls += 1;
    }

    if initial || new.level != old.level {
        if let Some(level) = new.level {
            node.set_attribute("aria-level", &level.to_string())?;
        } else {
            node.remove_attribute("aria-level")?;
        }
        calls += 1;
    }

    if new.kind == ElementKind::Image && (initial || new.label != old.label) {
        node.set_attribute("alt", new.label.as_deref().unwrap_or_default())?;
        calls += 1;
    }

    // Native text controls and activatable elements use different disabled semantics.
    if let Some(input) = new
        .input
        .as_ref()
        .filter(|_| initial || new.disabled != old.disabled)
    {
        if input.rich_text {
            node.set_attribute(
                "contenteditable",
                if new.disabled {
                    "false"
                } else {
                    "plaintext-only"
                },
            )?;
            node.set_attribute("data-refract-rich", "")?;
            node.set_attribute("role", "textbox")?;
            node.set_attribute(
                "aria-multiline",
                if input.multiline { "true" } else { "false" },
            )?;
        }
        if new.disabled {
            node.set_attribute("disabled", "")?;
        } else {
            node.remove_attribute("disabled")?;
        }
        calls += 1;
    }

    if new.interaction == Some(Interaction::Activate) && (initial || new.disabled != old.disabled) {
        node.set_attribute("data-refract-activate", "")?;

        node.set_attribute("aria-disabled", if new.disabled { "true" } else { "false" })?;
        calls += 1;
    }

    if initial
        || new.focusable != old.focusable
        || new.disabled != old.disabled
        || new.focus_target != old.focus_target
    {
        if new.focus_target
            || new.focusable.is_some()
            || new.interaction == Some(Interaction::Activate)
            || new.kind == ElementKind::TextInput
        {
            node.set_tab_index(if new.is_focusable() { 0 } else { -1 });
        } else if old.focus_target || old.focusable.is_some() {
            node.remove_attribute("tabindex")?;
        }
        if new.disabled {
            let _ = node.blur();
        }
        calls += 1;
    }

    if initial || new.checked != old.checked {
        if let Some(checked) = new.checked {
            node.set_attribute("aria-checked", if checked { "true" } else { "false" })?;
            calls += 1;
        } else if old.checked.is_some() {
            node.remove_attribute("aria-checked")?;
            calls += 1;
        }
    }

    if let Some(input) = &new.input {
        // Identity changes replace the control, so retained inputs have the same mode.
        let previous = old.input.as_ref().expect("retained input");
        if initial || input.selection_color.is_some() != previous.selection_color.is_some() {
            if input.selection_color.is_some() {
                node.set_attribute("data-refract-selection-color", "")?;
            } else {
                node.remove_attribute("data-refract-selection-color")?;
            }
            calls += 1;
        }
        if initial || input.selection_visible != previous.selection_visible {
            if input.selection_visible {
                node.remove_attribute("data-refract-selection-hidden")?;
            } else {
                node.set_attribute("data-refract-selection-hidden", "")?;
            }
            calls += 1;
        }

        if initial
            || input.value != previous.value
            || input.spans != previous.spans
            || input.highlight != previous.highlight
            || input.highlights != previous.highlights
        {
            if entry.composing {
                // Defer model writes until compositionend so the IME can finish editing.
                entry.pending_value = Some(input.value.clone());
            } else if input.rich_text {
                crate::rich_text::render(
                    node,
                    &input.value,
                    &input.spans,
                    input.highlight,
                    &input.highlights,
                )?;
                calls += 1;
            } else if input_value(node) != input.value {
                set_value(node, &input.value);
                calls += 1;
            }
        }

        // Hand an application-painted range back to the native editor even if
        // its bound offsets did not change. Safari can clear the DOM selection
        // outside the field while a context menu owns its highlight.
        let restore_highlight = previous.highlight.is_some()
            && input.highlight.is_none()
            && !previous.selection_visible
            && input.selection_visible;
        if !entry.composing
            && (initial
                || input.selection != previous.selection
                || restore_highlight
                || (input.rich_text
                    && (input.value != previous.value || input.spans != previous.spans)))
        {
            if let Some(selection) = input.selection {
                set_input_selection(node, selection);
                calls += 1;
            }
        }
    }

    // Remove obsolete declarations as well as updating changed values, so style
    // resets do not leave properties from the previous description behind.
    let css = crate::style::css(new);
    let style = node.style();
    for key in entry.styles.keys() {
        if !css.contains_key(key) {
            style.remove_property(key)?;
            calls += 1;
        }
    }

    for (key, value) in &css {
        if entry.styles.get(key) != Some(value) {
            style.set_property(key, value)?;
            calls += 1;
        }
    }

    // Base CSS uses these markers for layout rules involving parent and child.
    if initial || new.style.layout != old.style.layout {
        node.set_attribute(
            "data-refract-layout",
            match new.style.layout {
                refract_core::Layout::Overlay => "overlay",
                refract_core::Layout::Row => "row",
                refract_core::Layout::Column => "column",
                _ => "box",
            },
        )?;
        calls += 1;
    }

    for (name, value, previous) in [
        (
            "data-fill-width",
            new.style.fill_width,
            old.style.fill_width,
        ),
        (
            "data-fill-height",
            new.style.fill_height,
            old.style.fill_height,
        ),
    ] {
        if initial || value != previous {
            if value {
                node.set_attribute(name, "")?;
            } else {
                node.remove_attribute(name)?;
            }
            calls += 1;
        }
    }

    // Publish the new diff baseline only after all property writes succeed.
    entry.styles = css;
    entry.element = new.clone();
    Ok(calls)
}

// Scoped defaults complement per-element inline styles, including child-fill
// behavior and interaction states that depend on CSS selectors.
const BASE_STYLE: &str = crate::html::BASE_STYLE;

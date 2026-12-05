//! The dock window's binding, on the UI thread. The dock mounts an invisible marker: a window of
//! its own class that `NativeShell` can first adopt under the hidden host. For the bind, the
//! marker moves to the explicit window its element belongs to, without waiting for a first paint.
//! The bind takes that parent as the dock's window only while it
//! is still the marker's immediate parent and a top-level window of this thread and process, and
//! records the surface it bound until that surface's retire or the marker's destruction, which it
//! tells the pump while a surface is bound. Nothing else finds it. Only the dock's placements,
//! handed the bound window, show or move it; nothing styles it. The typing panel's content mounts
//! a marker of its own, which keeps its parent at the first `true` of its prop, once the panel's
//! window has a state; that parent is the panel only while the same holds and it isn't the dock's.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::thread::LocalKey;

use async_channel::Sender;
use kumochi_shell_core::presence::surface::{Failure, Op, Outcome, Receipt, Request, SurfaceId};
use nsh_core::{JsonValue, NodeId, ROOT_ID};
use nsh_platform_windows::{Components, NativeComponent, element_bounds};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GA_PARENT, GA_ROOT, GetAncestor, GetWindowRect,
    GetWindowThreadProcessId, RegisterClassExW, SPI_SETWORKAREA, SetParent, WINDOW_EX_STYLE,
    WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCDESTROY, WM_SETTINGCHANGE, WNDCLASSEXW,
    WS_DISABLED, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::platform::shell::NativeEvent;

/// The marker's component name, which the root mounts.
pub(super) const MARKER: &str = "shell/marker";

/// The typing panel's marker, which its content mounts.
pub(super) const PANEL_MARKER: &str = "shell/panel-marker";

/// The panel marker's one prop: `true` once its parent is the panel.
pub(super) const ADOPTED: &str = "adopted";

/// The marker's window class, registered in this process only.
const CLASS: PCWSTR = w!("ShellPresenceMarker");

/// The marker class's atom once this process registered it with `procedure`, or `None` if that
/// failed: then no marker gets a window.
static REGISTERED: OnceLock<Option<u16>> = OnceLock::new();

/// The one marker of this thread, from its making until its Rust owner drops.
#[derive(Clone, Copy)]
struct Life {
    /// Its window, until Windows destroys it.
    window: Option<HWND>,
    /// Its confirmed parent, pinned before the bind.
    adopted: Option<HWND>,
    /// A bind was asked of it: a marker binds once at most.
    used: bool,
    /// The surface its bind bound, until that surface retires or the window goes.
    bound: Option<SurfaceId>,
}

/// Whose window a marker names.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    Dock,
    Panel,
}

thread_local! {
    static LIFE: Cell<Option<Life>> = const { Cell::new(None) };
    /// The typing panel's marker, from its making until its Rust owner drops.
    static PANEL: Cell<Option<Life>> = const { Cell::new(None) };
    /// Where the bound marker's end is told, once the root has handed it over.
    static NOTICES: OnceCell<Sender<NativeEvent>> = const { OnceCell::new() };
    /// Each marker's destruction witness, a new one for each marker.
    static DOCK_GONE: RefCell<Rc<Cell<bool>>> = RefCell::default();
    static PANEL_GONE: RefCell<Rc<Cell<bool>>> = RefCell::default();
}

/// The destruction witness of the marker of `kind`. `NativeShell` can move a marker off its
/// window when closing it; window lookups still require the pinned parent.
// shortcut: the marker's owner's drop sets it too, while that window may live on, which leaves
// a window covered then kept from capture; only the quit drops the dock's marker.
fn witness(kind: Kind) -> &'static LocalKey<RefCell<Rc<Cell<bool>>>> {
    match kind {
        Kind::Dock => &DOCK_GONE,
        Kind::Panel => &PANEL_GONE,
    }
}

/// The dock's or the panel's window, as [`dock`] and [`panel`] read it, with its destruction
/// witness, for a capture receipt.
pub(super) fn witnessed(kind: Kind) -> Option<(HWND, Rc<Cell<bool>>)> {
    let window = match kind {
        Kind::Dock => dock(),
        Kind::Panel => panel(),
    }?;
    Some((window, witness(kind).with_borrow(Rc::clone)))
}

/// The life of the one marker of `kind` on this thread.
fn life(kind: Kind) -> &'static LocalKey<Cell<Option<Life>>> {
    match kind {
        Kind::Dock => &LIFE,
        Kind::Panel => &PANEL,
    }
}

/// Registers both markers with the app's native components.
pub(super) fn register(components: &Components) {
    for (name, kind) in [(MARKER, Kind::Dock), (PANEL_MARKER, Kind::Panel)] {
        components.register(name, Rc::new(move |_| Box::new(Marker::new(kind))));
    }
}

/// The dock's window, while its marker lives under it.
pub(super) fn dock() -> Option<HWND> {
    LIFE.get().and_then(dock_parent)
}

/// The dock's window while a surface is bound to it: none once its binding retires.
pub(super) fn bound() -> Option<HWND> {
    LIFE.get()
        .filter(|life| life.bound.is_some())
        .and_then(dock_parent)
}

/// The typing panel's window: its marker's immediate parent while that is still the parent it was
/// adopted under, a top-level window of this thread and process, and not the dock's.
pub(super) fn panel() -> Option<HWND> {
    let life = PANEL.get()?;
    let (marker, adopted) = (life.window?, life.adopted?);
    (owned(marker, adopted) && dock() != Some(adopted)).then_some(adopted)
}

/// Keeps where the bound marker's end is told; the root's one call is queued before its bind.
pub(super) fn watch(notices: Sender<NativeEvent>) {
    NOTICES.with(|cell| cell.set(notices)).ok();
}

/// Applies `request` on the UI thread and answers it, once; `None` for a place or hide while a
/// dock turn is open, which the caller asks again behind the turn.
pub(super) fn run(request: Request, node: Option<NodeId>) -> Option<Receipt> {
    if matches!(request.op, Op::Place(_) | Op::Hide) && super::dock::busy() {
        return None;
    }
    if matches!(request.op, Op::Bind)
        && let Some(dock) = node.and_then(element_bounds)
        && let Some(host) = element_bounds(ROOT_ID)
    {
        adopt_dock(host.window, dock.window);
    }
    Some(apply(request))
}

/// Applies `request` and answers it, once; a dock turn already open answers `Os`.
fn apply(request: Request) -> Receipt {
    let outcome = match request.op {
        Op::Bind => bind(request.surface),
        Op::Place(position) => super::dock::place(request.surface, position),
        Op::Hide => super::dock::hide(request.surface),
        Op::Retire => {
            retire(request.surface);
            Outcome::Done
        }
    };
    request.answer(outcome)
}

/// The window `surface` is bound to, while the marker lives under it.
pub(super) fn window(surface: SurfaceId) -> Option<HWND> {
    let life = LIFE.get().filter(|life| life.bound == Some(surface))?;
    dock_parent(life)
}

fn dock_parent(life: Life) -> Option<HWND> {
    let (marker, parent) = (life.window?, life.adopted?);
    owned(marker, parent).then_some(parent)
}

/// Tells the pump `event`, once the root handed over where. A local already torn down, as the
/// thread ends, means nobody is left to tell.
pub(super) fn tell(event: NativeEvent) {
    try_tell(event);
}

pub(super) fn try_tell(event: NativeEvent) -> bool {
    NOTICES
        .try_with(|notices| {
            notices
                .get()
                .is_some_and(|route| route.try_send(event).is_ok())
        })
        .unwrap_or(false)
}

/// Forgets the binding, and the dock's proxy with it, if `surface` holds it; any other retire
/// changes nothing.
fn retire(surface: SurfaceId) {
    if let Some(life) = LIFE.get()
        && life.bound == Some(surface)
    {
        LIFE.set(Some(Life {
            bound: None,
            ..life
        }));
        super::dock::retire(dock_parent(life));
    }
}

pub(super) fn lose(surface: SurfaceId) {
    retire(surface);
    tell(NativeEvent::Destroyed(surface));
}

pub(super) fn bounds(window: HWND) -> Option<[i32; 4]> {
    let rect = window_rect(window)?;
    Some([
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    ])
}

fn window_rect(window: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: the rectangle is writable for the call.
    unsafe { GetWindowRect(window, &raw mut rect) }.ok()?;
    Some(rect)
}

/// `NativeShell` normally adopts the suggested DPI rectangle immediately. The bound dock owns
/// its placement instead: upload the mask and position the line first, then let `NativeShell`
/// refresh its scale at the actual rectangle, without ever showing the suggested one.
// shortcut: replace the subclass when the framework exposes app-owned DPI placement.
unsafe extern "system" fn dock_display(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        // SAFETY: removes this window's own subclass during its final message.
        let _removed = unsafe { RemoveWindowSubclass(hwnd, Some(dock_display), id) };
    }
    if (matches!(message, WM_DPICHANGED | WM_DISPLAYCHANGE)
        || (message == WM_SETTINGCHANGE && u32::try_from(wparam.0) == Ok(SPI_SETWORKAREA.0)))
        && let Some(surface) = LIFE.get().and_then(|life| life.bound)
        && window(surface) == Some(hwnd)
    {
        super::fullscreen::report();
        super::dock::display_changed(surface, hwnd);
        if message == WM_DPICHANGED
            && let Some(rect) = window_rect(hwnd)
        {
            // SAFETY: WM_DPICHANGED reads this rectangle during the synchronous forward.
            return unsafe {
                DefSubclassProc(
                    hwnd,
                    message,
                    wparam,
                    LPARAM((&raw const rect).expose_provenance().cast_signed()),
                )
            };
        }
    }
    // SAFETY: forwards the unchanged window message along the subclass chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Whether `adopted` is still `marker`'s immediate parent and a top-level window of this thread
/// and process.
fn owned(marker: HWND, adopted: HWND) -> bool {
    // SAFETY: a read of a window of this thread that its witness says Windows hasn't destroyed.
    let parent = unsafe { GetAncestor(marker, GA_PARENT) };
    // SAFETY: as above.
    let root = unsafe { GetAncestor(marker, GA_ROOT) };
    // Where it was adopted, and a child whose root is its parent: the parent is top-level.
    !parent.is_invalid() && parent == adopted && parent == root && same_thread(parent)
}

/// Whether `window` belongs to the running UI thread and process.
fn same_thread(window: HWND) -> bool {
    let mut process = 0;
    // SAFETY: a plain query; `process` outlives the call.
    let thread = unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
    // SAFETY: a read of the calling thread's id.
    let current = unsafe { GetCurrentThreadId() };
    thread == current && process == std::process::id()
}

fn adopt_dock(host: HWND, dock: HWND) {
    let Some(life) = LIFE
        .get()
        .filter(|life| !life.used && life.adopted.is_none())
    else {
        return;
    };
    let Some(marker) = life.window else { return };
    if dock == host || !same_thread(dock) {
        return;
    }
    // SAFETY: a query on a window of this thread. Only a top-level dock can own the marker.
    if unsafe { GetAncestor(dock, GA_ROOT) } != dock {
        return;
    }
    if !owned(marker, dock) {
        if !owned(marker, host) {
            return;
        }
        // SAFETY: the marker is our live child window, and the checked parent is on this thread.
        if unsafe { SetParent(marker, Some(dock)) }.is_err() {
            return;
        }
    }
    let Some(life) = LIFE.get().filter(|life| life.window == Some(marker)) else {
        return;
    };
    LIFE.set(Some(Life {
        adopted: Some(dock),
        ..life
    }));
}

/// Binds `surface` to the marker's immediate parent, once, if it is still the parent the marker
/// was adopted under and a top-level window of this thread and process. A missing marker is gone,
/// never searched for.
fn bind(surface: SurfaceId) -> Outcome {
    let Some(life) = LIFE.get() else {
        return Outcome::Failed(Failure::Gone);
    };
    LIFE.set(Some(Life { used: true, ..life }));
    let Some(marker) = life.window else {
        return Outcome::Failed(Failure::Gone);
    };
    if life.used {
        return Outcome::Failed(Failure::Refused);
    }
    let Some(adopted) = life.adopted else {
        return Outcome::Failed(Failure::Refused);
    };
    if !owned(marker, adopted) {
        return Outcome::Failed(Failure::Refused);
    }
    // SAFETY: the confirmed parent lives on this thread; the subclass stores no pointer.
    if !unsafe { SetWindowSubclass(adopted, Some(dock_display), 1, 0) }.as_bool() {
        return Outcome::Failed(Failure::Os);
    }
    LIFE.set(Some(Life {
        used: true,
        bound: Some(surface),
        ..life
    }));
    Outcome::Done
}

/// A marker of its kind: a disabled, untitled 0x0 window, made on the UI thread with nothing to
/// draw.
struct Marker(Option<HWND>, Kind);

impl Marker {
    /// A second marker while one's owner lives gets no window, so only one is ever bound; so does
    /// one whose class isn't this module's own.
    fn new(kind: Kind) -> Self {
        if life(kind).get().is_some() {
            return Self(None, kind);
        }
        // SAFETY: a plain call naming this executable's module.
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) };
        let Ok(module) = module else {
            return Self(None, kind);
        };
        let module = HINSTANCE::from(module);
        let Some(atom) = *REGISTERED.get_or_init(|| class(module)) else {
            return Self(None, kind);
        };
        // SAFETY: the class this process registered, named by its atom, and no parent, menu or
        // creation data.
        let made = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(std::ptr::without_provenance(usize::from(atom))),
                PCWSTR::null(),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module),
                None,
            )
        }
        .ok();
        if made.is_some() {
            witness(kind).set(Rc::default());
            life(kind).set(Some(Life {
                window: made,
                adopted: None,
                used: false,
                bound: None,
            }));
        }
        Self(made, kind)
    }
}

/// Registers the marker's class with `procedure`: its atom, or `None` when that fails, a name
/// already taken included.
fn class(module: HINSTANCE) -> Option<u16> {
    let class = WNDCLASSEXW {
        cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).expect("a class is a few dozen bytes"),
        lpfnWndProc: Some(procedure),
        hInstance: module,
        lpszClassName: CLASS,
        ..WNDCLASSEXW::default()
    };
    // SAFETY: `class` is valid for the call.
    let atom = unsafe { RegisterClassExW(&raw const class) };
    (atom != 0).then_some(atom)
}

impl NativeComponent for Marker {
    fn window(&self) -> Option<HWND> {
        self.0
    }

    /// The first `true` pins its parent then. The panel sets this once its window has a state.
    fn set_prop(&mut self, _name: &str, value: Option<&JsonValue>) {
        if self.0.is_none() || value != Some(&JsonValue::Bool(true)) {
            return;
        }
        let Some(life) = life(self.1).get() else {
            return;
        };
        let (Some(window), None) = (life.window, life.adopted) else {
            return;
        };
        // SAFETY: a read of a window of this thread that its witness says Windows hasn't destroyed.
        let parent = unsafe { GetAncestor(window, GA_PARENT) };
        self::life(self.1).set(Some(Life {
            adopted: Some(parent),
            ..life
        }));
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        // One without a window owns no life; the one with a window owns this thread's.
        if self.0.is_none() {
            return;
        }
        // Only while its witness says it lives: a handle Windows destroyed with its parent may
        // name another window by now.
        if let Some(window) = life(self.1).get().and_then(|life| life.window) {
            // SAFETY: a window this thread made that Windows hasn't destroyed.
            unsafe { DestroyWindow(window) }.ok();
        }
        life(self.1).set(None);
    }
}

/// The marker's procedure. Only its owner's drop destroys it, so a close from anywhere else does
/// nothing; if Windows destroys it anyway, with its parent, its life loses the window and its
/// binding, a binding it held is told to the pump, and nothing here uses the handle after, while
/// the life keeps the one marker's place until its owner drops.
extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_CLOSE {
        return LRESULT(0);
    }
    if message == WM_NCDESTROY
        && let Some(life) = LIFE.get()
        && life.window == Some(hwnd)
    {
        DOCK_GONE.with_borrow(|gone| gone.set(true));
        super::dock::forget();
        if let Some(surface) = life.bound {
            tell(NativeEvent::Destroyed(surface));
        }
        LIFE.set(Some(Life {
            window: None,
            bound: None,
            ..life
        }));
    }
    if message == WM_NCDESTROY
        && let Some(life) = PANEL.get()
        && life.window == Some(hwnd)
    {
        PANEL_GONE.with_borrow(|gone| gone.set(true));
        PANEL.set(Some(Life {
            window: None,
            ..life
        }));
    }
    // SAFETY: the arguments Windows passed to this procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Instant;

    use async_channel::TryRecvError;
    use kumochi_shell_core::platform::presence;
    use kumochi_shell_core::presence::exclusion::machine::Slot;
    use kumochi_shell_core::presence::geometry::Position;
    use kumochi_shell_core::presence::role::{Report, Role};
    use kumochi_shell_core::presence::surface::Binding;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, IsWindow, IsWindowVisible, SendMessageW, SetParent, SetWindowLongPtrW,
        WINDOW_STYLE, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_VISIBLE,
    };

    use super::super::dock::tests::{alive, inside, made};
    use super::*;

    /// A hidden, disabled window of the test's thread, destroyed as it drops.
    pub(in crate::platform::windows) struct Window(pub(in crate::platform::windows) HWND);

    impl Window {
        fn new(style: WINDOW_STYLE, parent: Option<HWND>) -> Self {
            // SAFETY: a system class and no menu or creation data.
            let made = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
                    style | WS_DISABLED,
                    0,
                    0,
                    0,
                    0,
                    parent,
                    None,
                    None,
                    None,
                )
            };
            Self(made.expect("a hidden window"))
        }

        pub(in crate::platform::windows) fn top_level() -> Self {
            Self::new(WS_POPUP, None)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: a window this test made; its children drop before it.
            unsafe { DestroyWindow(self.0) }.ok();
        }
    }

    /// Makes `window` a child of `parent`, as the pin's adoption does.
    fn move_under(window: HWND, parent: HWND) {
        let style = isize::try_from((WS_CHILD | WS_DISABLED).0).expect("a style fits");
        // SAFETY: a style change of this thread's live window, a child before it is reparented,
        // as `SetParent` requires.
        unsafe { SetWindowLongPtrW(window, GWL_STYLE, style) };
        // SAFETY: two live windows of this thread.
        unsafe { SetParent(window, Some(parent)) }.expect("reparented");
    }

    /// The marker, adopted under `parent`, then given its first props, as the pin mounts it.
    fn adopted(parent: HWND) -> Marker {
        adopted_as(Kind::Dock, parent)
    }

    /// The typing panel's marker, adopted under `parent` as the pin mounts it.
    pub(in crate::platform::windows) fn panel_under(parent: HWND) -> impl Drop {
        adopted_as(Kind::Panel, parent)
    }

    /// The dock's marker, adopted under `parent` as the pin mounts it.
    pub(in crate::platform::windows) fn dock_under(parent: HWND) -> impl Drop {
        adopted(parent)
    }

    /// The marker of `kind`, adopted under `parent` as the pin mounts it.
    fn adopted_as(kind: Kind, parent: HWND) -> Marker {
        let mut marker = Marker::new(kind);
        move_under(marker.window().expect("the one marker"), parent);
        marker.set_prop(ADOPTED, Some(&JsonValue::Bool(true)));
        marker
    }

    /// The dock's bind and the retire behind it, as the pump asks them.
    fn requests() -> (Request, Request) {
        let mut dock = Binding::new(Slot::Dock);
        let bind = dock
            .bind(Report::wired(&[Role::Surfaces]), Instant::now())
            .expect("wired");
        (bind, dock.retire().expect("the bind is out"))
    }

    fn outcome(request: Request) -> Outcome {
        apply(request).outcome
    }

    /// The surface the marker's record holds.
    fn bound() -> Option<SurfaceId> {
        LIFE.get().and_then(|life| life.bound)
    }

    /// `request`, addressed to another life of its slot.
    fn elsewhere(request: Request) -> Request {
        Request {
            surface: SurfaceId {
                slot: Slot::Dock,
                life: 9,
            },
            ..request
        }
    }

    #[test]
    fn a_bind_records_its_surface_until_its_retire() {
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, retire) = requests();
        assert_eq!(bound(), None);
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(bound(), Some(bind.surface));
        assert_eq!(outcome(retire), Outcome::Done);
        assert_eq!(bound(), None);
        assert_eq!(
            outcome(bind),
            Outcome::Failed(Failure::Refused),
            "one bind a marker"
        );
        assert_eq!(bound(), None);
    }

    #[test]
    fn the_dock_adopts_the_marker_from_the_host_before_binding() {
        let (host, dock) = (Window::top_level(), Window::top_level());
        let marker = Marker::new(Kind::Dock);
        move_under(marker.window().expect("the marker window"), host.0);
        adopt_dock(host.0, dock.0);
        let bind = requests().0;
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(window(bind.surface), Some(dock.0));
    }

    #[test]
    fn the_dock_refuses_to_bind_the_hidden_framework_host() {
        let host = Window::top_level();
        let marker = Marker::new(Kind::Dock);
        move_under(marker.window().expect("the marker window"), host.0);
        adopt_dock(host.0, host.0);
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Refused));
    }

    #[test]
    fn a_bound_dock_is_no_longer_returned_if_the_marker_moves_back_to_the_host() {
        let (original, host) = (Window::top_level(), Window::top_level());
        let marker = adopted(original.0);
        let (bind, retire) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        move_under(marker.window().expect("the marker window"), host.0);
        assert_eq!(dock(), None);
        assert_eq!(window(bind.surface), None);
        assert_eq!(outcome(retire), Outcome::Done);
    }

    #[test]
    fn a_retire_for_another_life_leaves_the_binding() {
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, retire) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(outcome(elsewhere(retire)), Outcome::Done);
        assert_eq!(bound(), Some(bind.surface));
    }

    #[test]
    fn a_retire_for_an_unknown_surface_leaves_a_fresh_marker_able_to_bind() {
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, retire) = requests();
        assert_eq!(outcome(elsewhere(retire)), Outcome::Done);
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(bound(), Some(bind.surface));
    }

    #[test]
    fn a_marker_moved_to_another_top_level_window_is_refused_and_records_nothing() {
        let (first, second) = (Window::top_level(), Window::top_level());
        let marker = adopted(first.0);
        move_under(marker.window().expect("the one marker"), second.0);
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Refused));
        assert_eq!(bound(), None);
    }

    #[test]
    fn only_the_bound_surface_finds_its_window_and_no_other_life_moves_it() {
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, retire) = requests();
        assert_eq!(window(bind.surface), None, "not yet bound");
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(window(bind.surface), Some(parent.0));
        let other = elsewhere(bind);
        assert_eq!(window(other.surface), None, "another life");
        for op in [Op::Place(Position::TopCenter), Op::Hide] {
            assert_eq!(
                outcome(Request { op, ..other }),
                Outcome::Failed(Failure::Gone)
            );
        }
        assert_eq!(outcome(retire), Outcome::Done);
        assert_eq!(window(bind.surface), None, "retired");
        drop(marker);
    }

    #[test]
    fn a_markers_end_takes_the_docks_proxy_and_is_told_once() {
        let _turn = super::super::dock::tests::turn();
        let (notices, told) = async_channel::unbounded();
        watch(notices);
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = super::super::dock::tests::made(bind.surface);
        // SAFETY: this thread's live window, destroyed from outside the ordered quit.
        unsafe { DestroyWindow(parent.0) }.expect("destroyed");
        // SAFETY: a read of a handle this test holds.
        let alive = unsafe { IsWindow(Some(proxy)) }.as_bool();
        assert!(!alive, "the proxy went with the marker");
        assert!(
            matches!(
                told.try_recv(),
                Ok(NativeEvent::Destroyed(surface)) if surface == bind.surface
            ),
            "the bound surface's end is told"
        );
        assert_eq!(told.try_recv().err(), Some(TryRecvError::Empty), "once");
        drop(marker);
        // Before the turn ends, whatever the outcome: the class goes with the proxy's owner.
        super::super::dock::forget();
    }

    #[test]
    fn a_bound_docks_hide_answers_on_a_hidden_window_and_its_retire_takes_the_proxy() {
        let _turn = super::super::dock::tests::turn();
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, retire) = requests();
        let hide = Request {
            op: Op::Hide,
            ..bind
        };
        assert_eq!(outcome(hide), Outcome::Failed(Failure::Gone), "not bound");
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(outcome(hide), Outcome::Done, "never placed, so hidden");
        let proxy = super::super::dock::tests::made(bind.surface);
        assert_eq!(outcome(hide), Outcome::Done);
        assert!(!presence::shown(parent.0), "still hidden");
        assert_eq!(outcome(retire), Outcome::Done);
        // SAFETY: a read of a handle this test holds.
        let alive = unsafe { IsWindow(Some(proxy)) }.as_bool();
        assert!(!alive, "the retire took the proxy");
        drop(marker);
        // Before the turn ends, whatever the outcome: the class goes with the proxy's owner.
        super::super::dock::forget();
    }

    #[test]
    fn a_retire_inside_a_turn_drops_the_dock_as_the_turn_ends() {
        let _turn = super::super::dock::tests::turn();
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, retire) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let ended = inside(bind.surface, parent.0, Outcome::Done, || {
            assert_eq!(outcome(retire), Outcome::Done);
            assert!(alive(proxy), "the turn still holds the dock");
        });
        assert_eq!(ended, Outcome::Done);
        assert!(!alive(proxy), "dropped as the turn ended");
        assert_eq!(bound(), None, "retired");
        drop(marker);
    }

    #[test]
    fn a_markers_end_inside_a_turn_drops_the_dock_as_the_turn_ends() {
        let _turn = super::super::dock::tests::turn();
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let ended = inside(bind.surface, parent.0, Outcome::Done, || {
            super::super::dock::forget();
            assert!(alive(proxy), "the turn still holds the dock");
        });
        assert_eq!(ended, Outcome::Done);
        assert!(!alive(proxy), "dropped as the turn ended");
        drop(marker);
    }

    #[test]
    fn a_hide_or_place_inside_a_turn_answers_os_and_leaves_the_dock() {
        let _turn = super::super::dock::tests::turn();
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let hide = Request {
            op: Op::Hide,
            ..bind
        };
        let place = Request {
            op: Op::Place(Position::TopCenter),
            ..bind
        };
        let ended = inside(bind.surface, parent.0, Outcome::Done, || {
            assert_eq!(outcome(hide), Outcome::Failed(Failure::Os), "busy");
            assert_eq!(outcome(place), Outcome::Failed(Failure::Os), "busy");
        });
        assert_eq!(ended, Outcome::Done);
        assert!(alive(proxy), "the dock went back");
        assert!(!presence::shown(parent.0), "nothing was shown");
        assert_eq!(outcome(hide), Outcome::Done, "the next turn has it");
        drop(marker);
    }

    #[test]
    fn a_display_change_inside_a_hidden_turn_does_not_reopen_the_dock() {
        let _turn = super::super::dock::tests::turn();
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let changed = || super::super::dock::display_changed(bind.surface, parent.0);
        assert_eq!(
            inside(bind.surface, parent.0, Outcome::Done, changed),
            Outcome::Done
        );
        changed();
        assert_eq!(window(bind.surface), Some(parent.0));
        assert!(alive(proxy));
        assert!(!presence::shown(proxy) && !presence::shown(parent.0));
    }

    #[test]
    fn peek_changes_preserve_the_display_and_hide_discards_stale_peeks() {
        super::super::dock::tests::on_private_desktop(check_peek_changes);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one placement, panel and hide transaction"
    )]
    fn check_peek_changes() {
        use std::num::NonZeroU64;

        use kumochi_shell_core::presence::geometry::peek::Visibility;

        use super::super::dock::{admit_panel, panel_geometry, present, tests};
        use crate::platform::shell::{DockGeometry, Presentation};

        let (notices, told) = async_channel::unbounded();
        watch(notices);
        // Anchors ride along with placements; only the re-top below asks after one.
        let next = || loop {
            match told.try_recv() {
                Ok(NativeEvent::Anchored(_)) => {}
                other => break other,
            }
        };
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let rest = tests::confirm_hidden(bind.surface, parent.0);
        presence::place(parent.0, rest.envelope).expect("shown test overlay");
        presence::place(proxy, rest.proxy).expect("shown test proxy");
        let Ok(NativeEvent::Display(display)) = next() else {
            panic!("expected the placement's display witness")
        };
        let placed = || {
            let Ok(NativeEvent::DockPlaced(geometry)) = next() else {
                panic!("expected confirmed placement")
            };
            geometry
        };
        let expect_peek = |visibility| {
            assert_eq!(
                placed(),
                Some(DockGeometry {
                    visibility,
                    peek_opening: (visibility == Some(Visibility::Open))
                        .then(|| NonZeroU64::new(1))
                        .flatten(),
                    ..rest
                })
            );
        };
        let peek = |peek| present(Presentation { panel: None, peek });
        expect_peek(None);
        peek(Some(Visibility::Rest));
        expect_peek(Some(Visibility::Rest));

        peek(None);
        expect_peek(None);
        assert!(!display.is_set());
        assert_eq!(
            inside(bind.surface, parent.0, Outcome::Done, || {
                peek(Some(Visibility::Rest));
                peek(Some(Visibility::Open));
                assert_eq!(next().err(), Some(TryRecvError::Empty));
            }),
            Outcome::Done
        );
        expect_peek(Some(Visibility::Open));
        assert!(!display.is_set());
        assert_eq!(next().err(), Some(TryRecvError::Empty));
        assert!(presence::shown(proxy) && presence::shown(parent.0));

        present(Presentation {
            panel: Some(7),
            peek: Some(Visibility::Open),
        });
        assert_eq!(
            panel_geometry(7),
            None,
            "a visual request is not an admitted opening"
        );
        let panel = DockGeometry {
            panel: Some(7),
            visibility: Some(Visibility::Open),
            ..rest
        };
        assert_eq!(admit_panel(7, rest.position), Some(panel));
        assert_eq!(placed(), Some(panel));
        assert_eq!(bounds(parent.0), Some(rest.envelope));
        assert_eq!(bounds(proxy), Some(rest.proxy));
        present(Presentation {
            panel: None,
            peek: Some(Visibility::Rest),
        });
        expect_peek(Some(Visibility::Rest));
        assert_eq!(
            admit_panel(7, rest.position),
            None,
            "a stale arrival cannot reclaim placement"
        );
        assert_eq!(next().err(), Some(TryRecvError::Empty));

        let hide = Request {
            op: Op::Hide,
            ..bind
        };
        assert_eq!(outcome(hide), Outcome::Done);
        assert!(display.is_set());
        assert!(matches!(next(), Ok(NativeEvent::ScreenWoke)));
        assert_eq!(placed(), None);
        assert_eq!(
            inside(bind.surface, parent.0, Outcome::Done, || {
                peek(Some(Visibility::Open));
            }),
            Outcome::Done
        );
        assert_eq!(next().err(), Some(TryRecvError::Empty));
        tests::confirm_hidden(bind.surface, parent.0);
        assert!(matches!(next(), Ok(NativeEvent::Display(_))));
        expect_peek(None);
        assert_eq!(next().err(), Some(TryRecvError::Empty));
        assert!(!presence::shown(proxy) && !presence::shown(parent.0));
    }

    #[test]
    fn a_pass_that_placed_the_dock_anchors_the_drawing_host_at_unchanged_geometry() {
        let _turn = super::super::dock::tests::turn();
        let (notices, told) = async_channel::unbounded();
        watch(notices);
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let _proxy = made(bind.surface);
        super::super::dock::tests::confirm_hidden(bind.surface, parent.0);
        let _told: Vec<_> = std::iter::from_fn(|| told.try_recv().ok()).collect();
        super::super::dock::tests::placed_again(bind.surface, parent.0);
        let again: Vec<_> = std::iter::from_fn(|| told.try_recv().ok()).collect();
        assert!(
            matches!(again[..], [NativeEvent::Anchored(_)]),
            "another topmost window may have come between: {again:?}"
        );
    }

    #[test]
    fn a_refused_turn_drops_the_dock_and_its_proxy() {
        let _turn = super::super::dock::tests::turn();
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let refused = Outcome::Failed(Failure::Refused);
        assert_eq!(inside(bind.surface, parent.0, refused, || {}), refused);
        assert!(!alive(proxy), "a proxy that may take clicks goes");
        drop(marker);
    }

    #[test]
    fn a_place_or_hide_inside_a_turn_is_asked_again_after_it() {
        let _turn = super::super::dock::tests::turn();
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let hide = Request {
            op: Op::Hide,
            ..bind
        };
        let place = Request {
            op: Op::Place(Position::TopCenter),
            ..bind
        };
        let ended = inside(bind.surface, parent.0, Outcome::Done, || {
            assert_eq!(run(place, None), None, "handed back, unanswered");
            assert_eq!(run(hide, None), None, "handed back, unanswered");
        });
        assert_eq!(ended, Outcome::Done);
        assert!(alive(proxy), "the dock went back");
        assert_eq!(
            run(hide, None),
            Some(hide.answer(Outcome::Done)),
            "asked again, the next turn answers it"
        );
        drop(marker);
    }

    #[test]
    fn a_markers_end_inside_a_turn_drops_the_dock_unhidden() {
        let _turn = super::super::dock::tests::turn();
        // Shown so a hide would show, but 0x0, a tool window and never activated: nothing draws.
        // SAFETY: a system class and no parent, menu or creation data.
        let made_window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_VISIBLE | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        };
        let parent = Window(made_window.expect("a 0x0 window"));
        let marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        let proxy = made(bind.surface);
        let ended = inside(
            bind.surface,
            parent.0,
            Outcome::Done,
            super::super::dock::forget,
        );
        assert_eq!(ended, Outcome::Done);
        assert!(!alive(proxy), "dropped as the turn ended");
        // SAFETY: a plain query of a handle this test holds.
        let visible = unsafe { IsWindowVisible(parent.0) }.as_bool();
        assert!(visible, "a window whose marker went isn't hidden");
        drop(marker);
    }

    #[test]
    fn no_marker_is_gone() {
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Gone));
    }

    #[test]
    fn a_marker_under_a_child_window_is_refused() {
        let parent = Window::top_level();
        let child = Window::new(WS_CHILD, Some(parent.0));
        let _marker = adopted(child.0);
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Refused));
    }

    #[test]
    fn the_panel_is_its_markers_top_level_parent_and_never_the_docks() {
        let dock = Window::top_level();
        let _dock = adopted(dock.0);
        let panel = Window::top_level();
        let child = Window::new(WS_CHILD, Some(panel.0));
        assert_eq!(super::panel(), None, "no marker");
        let marker = adopted_as(Kind::Panel, panel.0);
        assert_eq!(super::panel(), Some(panel.0));
        drop(marker);
        assert_eq!(super::panel(), None, "its marker went");
        let marker = adopted_as(Kind::Panel, child.0);
        assert_eq!(super::panel(), None, "a child window");
        drop(marker);
        let _marker = adopted_as(Kind::Panel, dock.0);
        assert_eq!(super::panel(), None, "the dock's own window");
    }

    #[test]
    fn the_panel_marker_keeps_the_parent_it_has_at_its_first_true() {
        let dock = Window::top_level();
        let _dock = adopted(dock.0);
        let panel = Window::top_level();
        let mut marker = Marker::new(Kind::Panel);
        let window = marker.window().expect("the one marker");
        move_under(window, dock.0);
        marker.set_prop(ADOPTED, Some(&JsonValue::Bool(false)));
        assert_eq!(super::panel(), None, "made under the dock, no state yet");
        move_under(window, panel.0);
        assert_eq!(super::panel(), None, "moved, still no state");
        marker.set_prop(ADOPTED, Some(&JsonValue::Bool(true)));
        assert_eq!(super::panel(), Some(panel.0), "pinned at the first state");
        move_under(window, dock.0);
        marker.set_prop(ADOPTED, Some(&JsonValue::Bool(true)));
        assert_eq!(super::panel(), None, "a later move isn't pinned again");
    }

    #[test]
    fn only_its_owner_ends_the_marker_and_frees_its_place() {
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let window = marker.window().expect("the one marker");
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        // SAFETY: a message to this thread's live window, handled before the call returns.
        unsafe { SendMessageW(window, WM_CLOSE, None, None) };
        // SAFETY: a read of a handle this test holds.
        let alive = unsafe { IsWindow(Some(window)) }.as_bool();
        assert!(alive, "a close from elsewhere");
        assert_eq!(bound(), Some(bind.surface));
        // SAFETY: this thread's live window, destroyed as its parent's end would.
        unsafe { DestroyWindow(window) }.expect("destroyed");
        assert_eq!(
            LIFE.get().map(|life| (life.window, life.bound)),
            Some((None, None)),
            "its end clears the binding and keeps its place"
        );
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Gone));
        assert_eq!(
            Marker::new(Kind::Dock).window(),
            None,
            "its owner still holds its place"
        );
        drop(marker);
        assert!(
            Marker::new(Kind::Dock).window().is_some(),
            "freed as its owner drops"
        );
    }

    #[test]
    fn only_a_bound_markers_end_tells_the_engine_and_once() {
        let (notices, told) = async_channel::unbounded();
        watch(notices);
        let parent = Window::top_level();
        let (bind, retire) = requests();
        let marker = adopted(parent.0);
        assert_eq!(outcome(bind), Outcome::Done);
        // SAFETY: this thread's live window, destroyed as its parent's end would.
        unsafe { DestroyWindow(marker.window().expect("the one marker")) }.expect("destroyed");
        assert!(
            matches!(
                told.try_recv(),
                Ok(NativeEvent::Destroyed(surface)) if surface == bind.surface
            ),
            "the bound surface's end is told"
        );
        assert_eq!(told.try_recv().err(), Some(TryRecvError::Empty), "once");
        drop(marker);
        let marker = adopted(parent.0);
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(outcome(retire), Outcome::Done);
        // SAFETY: as above.
        unsafe { DestroyWindow(marker.window().expect("the one marker")) }.expect("destroyed");
        drop(marker);
        assert_eq!(
            told.try_recv().err(),
            Some(TryRecvError::Empty),
            "a retired binding's end tells nothing"
        );
    }
}

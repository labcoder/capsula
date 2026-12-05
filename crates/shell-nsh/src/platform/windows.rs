//! The shell on Windows: the GPUI shell's start-up, then a `NativeShell` app whose one main
//! window, hidden until placed, is the dock: it holds an invisible marker and the dock's line, and
//! its root runs the pump, the one quit, and the binding and placements of that window on the UI
//! thread.

#[expect(
    unsafe_code,
    reason = "raises a UI Automation alert from the dock's window through a COM provider"
)]
mod announce;
#[expect(
    unsafe_code,
    reason = "reads the Windows build with ntdll's RtlGetVersion"
)]
mod backdrop;
#[expect(
    unsafe_code,
    reason = "makes the marker's window and checks its parent with Win32"
)]
mod binding;
#[cfg_attr(
    test,
    expect(
        unsafe_code,
        reason = "the tests read back the affinity of hidden windows of their own"
    )
)]
mod capture;
#[cfg_attr(
    test,
    expect(
        unsafe_code,
        reason = "the tests make and destroy hidden windows of their own"
    )
)]
mod dock;
#[path = "../dock.rs"]
mod dock_view;
#[expect(
    unsafe_code,
    reason = "observes the foreground window and its display through Win32"
)]
mod fullscreen;
mod keys;
#[cfg_attr(
    not(test),
    expect(unsafe_code, reason = "loads the tray's system icon")
)]
mod tray;
mod typing;
#[path = "../typing.rs"]
mod typing_view;
mod watch;

use std::cell::RefCell;
use std::future::Future;
use std::pin::pin;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use kumochi_protocol::constants;
use kumochi_render::limits::RETIRE_DEADLINE;
use kumochi_shell_core::instance::InstanceLock;
use kumochi_shell_core::link::LinkHandle;
use kumochi_shell_core::logging;
use kumochi_shell_core::platform::presence::CleanupFailure;
use kumochi_shell_core::presence::kumo::Mood;
use kumochi_shell_core::presence::role::{Report, Role};
use kumochi_shell_core::presence::surface::{Failure, Outcome};
use kumochi_shell_core::presence::wanted::PeekEvent;
use kumochi_shell_core::startup::{self, Refused};
use nsh_core::access::{Capabilities, WindowsGrant};
use nsh_core::desktop::{
    QuitMode, WindowAttributes, WindowFrameStyle, WindowKind, WindowLevel, WindowPointerEvents,
};
use nsh_core::element::desktop::{
    WindowRef, current_window, on_quit_request, open_window, quit, set_quit_mode, window,
};
use nsh_core::element::{
    Component, Element, ElementRef, IntoElement, NoEvent, Owner, Props, Scope, Signal, blocking,
    effect, element_ref, native, px, run_on_main_thread, signal, spawn, timer, timer_until,
};
use nsh_platform_windows::{AppOptions, AppSource, CacheOptions, Components, Root, run_app};

use super::backstop::{Backstop, Order};
use super::capture::{Answer, Ask, Held, Op, Reply};
use super::shell::{
    self, ANSWER, Act, Begun, DockGeometry, NativeEvent, Next, Pick, Post, Quit, Verdict, before,
};
use crate::launch::{Launch, LaunchError};
use crate::platform::erase::{self as erase_view, Page, Press, Screen};
use crate::ui::kumo::Preset;
use crate::ui::theme;
use kumochi_shell_core::presence::exclusion::machine::Slot;

/// The roles this shell has a backend for, fixed before the app runs: the binding of its own
/// windows, the dock's keys and the pointer's screen watch.
const REPORT: Report = Report::wired(&[Role::Surfaces, Role::Keys, Role::Pointer]);

/// The backstop's handle for the root, since props take only values the engine can decode.
static BACKSTOP: OnceLock<Backstop> = OnceLock::new();

/// When a Gate build's launch asked the typing panel to open, from the root's mount.
static OPEN_TYPING: OnceLock<Duration> = OnceLock::new();

/// The Kumo a Gate build's launch asked the peek to show.
static KUMO: OnceLock<Preset> = OnceLock::new();

/// The root's one prop: the milliseconds left of the deadline, if there is one, when the engine
/// mounts the root, since props take numbers, not an `Instant`. The view's timer starts one
/// commit later.
#[derive(Clone, PartialEq, Props)]
struct EmptyAppProps {
    quit_after_ms: Option<u64>,
}

/// The dock's app. Its tasks follow the link, bind its window, place it and quit it once.
struct EmptyApp;

impl Component for EmptyApp {
    type Props = EmptyAppProps;
    type Event = NoEvent;

    fn view(props: EmptyAppProps, _: Scope<NoEvent>) -> impl IntoElement {
        let backstop = BACKSTOP
            .get()
            .cloned()
            .expect("`run` keeps the backstop before the app starts");
        // The quit task belongs to the root, not to the handler that asked: a close press runs in
        // an effect whose next run would cancel what it spawned.
        let root = Owner::current();
        let (link, events) = shell::started();
        let (natives, heard) = async_channel::unbounded();
        let cleanups = watch_platform(link.clone(), natives.clone());
        let geometry = signal(None);
        let preset = KUMO.get().copied();
        let reveal = crate::ui::motion::Reveal::new(geometry, preset);
        let requested = signal(preset.and_then(|p| p.backdrop).unwrap_or_default());
        let drawable = signal(theme::Backdrop::Solid);
        let backdrop = theme::backdrop(requested, drawable);
        let panel = typing::Panel::new_with_reveal(natives.clone(), root, reveal);
        let owner = Rc::new(Quit::new(backstop.clone(), link.clone()));
        let asker = |owner: &Rc<Quit>| {
            let owner = Rc::clone(owner);
            let natives = natives.clone();
            let panel = Rc::clone(&panel);
            let cleanups = cleanups.clone();
            move || ask_quit(&owner, root, &natives, &panel, &cleanups)
        };
        let close = asker(&owner);
        let show = app_shower(root, natives.clone(), asker(&owner));
        on_quit_request(asker(&owner));
        set_quit_mode(QuitMode::Explicit);
        if let Some(left) = props.quit_after_ms {
            let ask = asker(&owner);
            spawn(async move {
                timer(Duration::from_millis(left)).await;
                ask();
            });
        }
        scheduled_typing(&natives);
        let poster = natives.clone();
        let marker = element_ref();
        let copy = signal(shell::PeekCopy::default());
        let (kumo, mood) = bar_status(natives.clone());
        let quit_panel = Rc::clone(&panel);
        let acts = move |act: Act| match act {
            Act::Opened => backstop.tell(Order::Connected(Instant::now())),
            Act::Reconnecting => backstop.tell(Order::Reconnecting(Instant::now())),
            Act::Quit => ask_quit(&owner, root, &natives, &quit_panel, &cleanups),
            Act::Restart => leave(owner.restart(), root, &natives, &quit_panel, &cleanups),
            // Detached: ending waits briefly on the output owner's lock, never on this thread.
            Act::End(link, session) => drop(blocking(move || {
                link.end(&session);
                tracing::warn!("ending the connection");
            })),
            Act::Waiting => backstop.tell(Order::Offered(Instant::now())),
            Act::Retry(link) => drop(blocking(move || link.retry())),
        };
        spawn(shell::serve(
            link,
            events,
            heard,
            REPORT,
            acts,
            move |next| match next {
                Next::DockPlaced(placed) => {
                    geometry.set(placed);
                    panel.placed(placed);
                    hold_peek(placed, &poster);
                }
                Next::Kumo(facts) => kumo.set(facts),
                Next::Screen(next) => show(next),
                Next::Drawable(most) => drawable.set(most),
                Next::Announce(said) => announce::post(said),
                Next::PeekCopy(lines) => copy.set(lines),
                Next::Present(want) => drop(run_on_main_thread(move || dock::present(want))),
                Next::SettleBar(id) => drop(run_on_main_thread(move || dock::preview(Some(id)))),
                Next::Post(next) => post(&next, &poster, root, marker),
                Next::Offer(id) => offer(id, &poster, root),
                Next::Typing(ask) => panel.ask(ask),
                Next::Exclusion(ask, held) => exclude(ask, held, &poster, root),
                Next::Watch(ask) => {
                    let route = poster.clone();
                    drop(run_on_main_thread(move || watch::run(ask, &route)));
                }
                Next::Wake(at) => wake(at, &poster, root),
                Next::Note(note) => drop(blocking(move || tracing::warn!("{note}"))),
                // From the blocking pool, since this crate writes no log on the engine thread.
                Next::Bound(Verdict { kind, ms }) => drop(blocking(move || {
                    tracing::info!(kind, ms, "the hidden window's bind answered");
                })),
                Next::Destroyed => drop(blocking(|| {
                    tracing::info!(
                        "the hidden window's marker or proxy was destroyed before its binding retired"
                    );
                })),
            },
        ));
        window()
            .id("main")
            .attributes(dock_window_attributes())
            .on_close_press(move |_| close())
            .content(move || {
                current_window().hide();
                let marker = native(binding::MARKER).element_ref(&marker);
                dock_view::content(marker, geometry, kumo, preset, mood, copy, reveal, backdrop)
            })
    }
}

/// The app window's frame: a normal, resizable window with a taskbar entry, whose close press the
/// pump decides.
fn app_window_attributes() -> WindowAttributes {
    let mut attrs = WindowAttributes::default();
    attrs.title = Some(constants::DISPLAY_NAME.to_owned());
    attrs.min_size = Some(Some(nsh_core::element::size(px(520.0), px(480.0))));
    attrs.close_on_press = Some(false);
    attrs.taskbar = Some(true);
    attrs.resizable = Some(true);
    attrs
}

/// How long the app window may take to appear before the pump hears it never will.
// shortcut: a budget, not a measured bound; a window normally opens within a frame or two.
const APP_SHOWN_BY: Duration = Duration::from_secs(5);

/// The open app window, under the count of windows opened so far.
type AppWindow = Rc<RefCell<Option<(u64, WindowRef)>>>;

/// What the root does with each screen the pump hands it: shows it in the one app window.
fn app_shower(
    root: Owner,
    natives: Sender<NativeEvent>,
    leave: impl Fn() + Clone + 'static,
) -> impl Fn(Screen) {
    let screen = signal(Screen::default());
    let app: AppWindow = Rc::default();
    let opened = Rc::new(std::cell::Cell::new(0_u64));
    // A window that never opened was reported; none replaces it until the pump answered with
    // Hidden, so the report can only ever be about the window the pump last asked for.
    let failed = Rc::new(std::cell::Cell::new(false));
    move |next: Screen| {
        let page = next.page;
        screen.set(next);
        if page == Page::Hidden {
            failed.set(false);
        } else if failed.get() {
            return;
        }
        show_app(
            page,
            root,
            (&app, &opened, &failed),
            screen,
            &natives,
            leave.clone(),
        );
    }
}

/// Opens the one app window for `page`, or brings it forward, or closes it for `Hidden`. A
/// window that isn't open by [`APP_SHOWN_BY`] is reported `Unshown`, unless another replaced it.
fn show_app(
    page: Page,
    root: Owner,
    (app, opened, failed): (
        &AppWindow,
        &Rc<std::cell::Cell<u64>>,
        &Rc<std::cell::Cell<bool>>,
    ),
    screen: Signal<Screen>,
    natives: &Sender<NativeEvent>,
    leave: impl Fn() + Clone + 'static,
) {
    if page == Page::Hidden {
        if let Some((_, window)) = app.borrow_mut().take() {
            window.close();
        }
        return;
    }
    if let Some((_, window)) = app.borrow().as_ref() {
        window.focus();
        return;
    }
    let tell = {
        let natives = natives.clone();
        move |press: Press| drop(natives.try_send(NativeEvent::Erase(press)))
    };
    let retry = {
        let natives = natives.clone();
        move |id: u64| drop(natives.try_send(NativeEvent::Picked(Pick::Retry(id))))
    };
    let (closed, unshown) = (tell.clone(), tell.clone());
    let declared = window()
        .id("app")
        .kind(WindowKind::Normal)
        .attributes(app_window_attributes())
        .default_size(nsh_core::element::size(px(640.0), px(600.0)))
        .on_close_press(move |_| closed(Press::Close))
        .content(move || erase_view::content(screen, tell.clone(), leave.clone(), retry.clone()));
    let Some(window) = open_window(declared) else {
        failed.set(true);
        unshown(Press::Unshown);
        return;
    };
    let count = opened.get() + 1;
    opened.set(count);
    app.replace(Some((count, window)));
    let (app, failed) = (Rc::clone(app), Rc::clone(failed));
    root.run(|| {
        spawn(async move {
            timer(APP_SHOWN_BY).await;
            let never_opened = app
                .borrow()
                .as_ref()
                .is_some_and(|(current, window)| *current == count && window.state().is_none());
            // Closed too, so the declaration can't open late as a window nothing answers.
            let late = never_opened.then(|| app.borrow_mut().take()).flatten();
            if let Some((_, window)) = late {
                window.close();
                failed.set(true);
                unshown(Press::Unshown);
            }
        })
    });
}

fn watch_platform(link: Option<LinkHandle>, route: Sender<NativeEvent>) -> Receiver<()> {
    if link.is_none() {
        drop(blocking(|| tracing::error!("can't start the link")));
    }
    let (reports, cleanups) = async_channel::unbounded();
    let (done, logged) = async_channel::bounded(1);
    // The link pump can have exited by the time its final retire drops the proxy.
    spawn(record_cleanups(cleanups, done, |failure| async move {
        let _written = blocking(move || failure.log()).await;
    }));
    // Queued before the pump's first bind or placement makes the dock and its keys.
    let started = run_on_main_thread(move || {
        binding::watch(route.clone());
        dock::watch_cleanup(reports);
        let backdrop = backdrop::start(route.clone());
        fullscreen::start();
        if let Some(link) = link {
            keys::watch(link, route);
        }
        backdrop
    });
    spawn(async move {
        if let Ok(Err(unwatched)) = started.await {
            drop(blocking(move || tracing::warn!("{unwatched}")));
        }
    });
    logged
}

async fn record_cleanups<F: Future<Output = ()>>(
    reports: Receiver<CleanupFailure>,
    done: Sender<()>,
    mut record: impl FnMut(CleanupFailure) -> F,
) {
    while let Ok(failure) = reports.recv().await {
        record(failure).await;
    }
    let _logged = done.try_send(());
}

/// Runs `task` on the UI thread after the batches before it, and again behind a dock turn it finds
/// open, then hands `then` its answer from a task `root` owns: `Some(None)` if it never comes
/// back, and `None` if `due` comes first, which ends the task there; the closure still runs, and
/// whatever the pump asks next is queued behind it.
fn ask<T: Send + 'static>(
    task: impl FnOnce() -> Option<T> + Clone + Send + 'static,
    due: Option<Instant>,
    root: Owner,
    then: impl FnOnce(Option<Option<T>>) + 'static,
) {
    let mut reply = Box::pin(run_on_main_thread(task.clone()));
    root.run(|| {
        spawn(async move {
            let answered = loop {
                let answered = match due {
                    Some(due) => before(reply.as_mut(), timer_until(due)).await,
                    None => Some(reply.as_mut().await),
                };
                match answered {
                    Some(Ok(None)) => reply = Box::pin(run_on_main_thread(task.clone())),
                    answered => break answered.map(|answer| answer.ok().flatten()),
                }
            };
            then(answered);
        })
    });
}

/// Runs `next` on the UI thread and hands its answer to the pump, as `Lost` if it never comes back,
/// or `Due` if its deadline comes first.
fn post(next: &Post, natives: &Sender<NativeEvent>, root: Owner, marker: ElementRef) {
    let request = next.request;
    let node = marker.node();
    let natives = natives.clone();
    ask(
        move || binding::run(request, node),
        next.due,
        root,
        move |answered| {
            let event = answered.map_or(NativeEvent::Due, |answered| {
                NativeEvent::Receipt(
                    answered.unwrap_or_else(|| request.answer(Outcome::Failed(Failure::Lost))),
                )
            });
            // A pump that has ended needs no answer.
            natives.try_send(event).ok();
        },
    );
}

/// Applies one of the capture exclusion's asks on the UI thread and hands the pump its reply, as
/// `Lost` if it never comes back.
fn exclude(asked: Ask, held: Option<Held>, natives: &Sender<NativeEvent>, root: Owner) {
    let natives = natives.clone();
    let route = natives.clone();
    ask(
        move || {
            if asked.slot == Slot::Dock && asked.op == Op::Snapshot {
                watch::prepare(&route);
            }
            Some(capture::answer(asked.slot, asked.op, held))
        },
        None,
        root,
        move |answered| {
            let reply = answered.flatten().unwrap_or(Reply::Lost);
            let answer = Answer {
                ask: asked,
                held,
                reply,
            };
            // A pump that has ended needs no answer.
            natives.try_send(NativeEvent::Exclusion(answer)).ok();
        },
    );
}

fn scheduled_typing(natives: &Sender<NativeEvent>) {
    if let Some(&after) = OPEN_TYPING.get() {
        let natives = natives.clone();
        spawn(async move {
            timer(after).await;
            natives.try_send(NativeEvent::OpenTyping).ok();
        });
    }
}

fn bar_status(route: Sender<NativeEvent>) -> (Signal<shell::Told>, Signal<Mood>) {
    let facts = signal(shell::Told::UNLINKED);
    let mood = dock_view::mood(facts, KUMO.get().copied(), move || {
        route.try_send(NativeEvent::Tick).ok();
    });
    let strings = kumochi_shell_core::strings::Strings::english();
    effect(move || {
        let tip = strings.dock_tooltip(mood.get().word());
        drop(run_on_main_thread(move || tray::tooltip(&tip)));
    });
    (facts, mood)
}

/// Unless it names the bar, a preset holds the peek open at each placement.
fn hold_peek(placed: Option<DockGeometry>, natives: &Sender<NativeEvent>) {
    if placed.is_some() && KUMO.get().is_some_and(|preset| !preset.bar) {
        natives
            .try_send(NativeEvent::Pointer(PeekEvent::HoverEntered))
            .ok();
    }
}

/// Tells the pump `Tick` at `at`, from a task `root` owns.
fn wake(at: Instant, natives: &Sender<NativeEvent>, root: Owner) {
    let natives = natives.clone();
    root.run(|| {
        spawn(async move {
            timer_until(at).await;
            natives.try_send(NativeEvent::Tick).ok();
        })
    });
}

/// Offers the tray's Retry under `id`, or withdraws it. An offer's answer goes to the pump as
/// `Offered`, not shown if none comes by `ANSWER`; a withdrawal's is nobody's.
fn offer(id: Option<u64>, natives: &Sender<NativeEvent>, root: Owner) {
    let natives = natives.clone();
    let due = id.map(|_| Instant::now() + ANSWER);
    ask(
        move || dock::offer(id),
        due,
        root,
        move |shown| {
            if let Some(id) = id {
                let shown = shown == Some(Some(true));
                natives.try_send(NativeEvent::Offered { id, shown }).ok();
            }
        },
    );
}

/// Asks the one quit. The first ask retires the drawing host at once, waits for the link's quit on
/// the blocking pool, since it can take 13 s and quit hooks get 200 ms, then for the host's proof
/// until `RETIRE_DEADLINE` from the ask, then for the binding's retire, then calls `quit()`, once,
/// in a task `root` owns.
fn ask_quit(
    owner: &Quit,
    root: Owner,
    natives: &Sender<NativeEvent>,
    panel: &Rc<typing::Panel>,
    cleanups: &Receiver<()>,
) {
    leave(owner.begin(), root, natives, panel, cleanups);
}

/// The one way out, quit or restart, once `begun` is the first ask's.
fn leave(
    begun: Option<Begun>,
    root: Owner,
    natives: &Sender<NativeEvent>,
    panel: &Rc<typing::Panel>,
    cleanups: &Receiver<()>,
) {
    let Some(begun) = begun else {
        return;
    };
    panel.end();
    // Here, not in the retire barrier: a binding that doesn't settle by `ANSWER` skips the barrier.
    drop(run_on_main_thread(backdrop::stop));
    let asked = Instant::now();
    let (drawn, proved) = async_channel::bounded::<()>(1);
    let told = natives.try_send(NativeEvent::QuitBegun(drawn)).is_ok();
    let natives = natives.clone();
    let cleanups = cleanups.clone();
    root.run(|| {
        spawn(async move {
            // A restart the link decides while the quit is under way still ends as one.
            let restart = match begun {
                Begun::Restart => true,
                Begun::Finish(link) => {
                    let decided = link.clone();
                    // Quit goes on however the wait ended.
                    let _ended = blocking(move || link.finish_quit()).await;
                    decided.restarting()
                }
                Begun::Now => false,
            };
            // The host's retire ran beside the link's quit; quit goes on however this ends.
            if told {
                let _proved =
                    before(pin!(proved.recv()), timer_until(asked + RETIRE_DEADLINE)).await;
            }
            retire(&natives, cleanups).await;
            if restart {
                // `run_app` ends the process with 0 or 1 on its own, so the restart's code can't
                // wait for it.
                std::process::exit(i32::from(constants::SHELL_EXIT_RESTART));
            }
            quit();
        })
    });
}

/// Retires the binding on the UI thread while it still pumps, before the framework quits: the
/// pump asks the retire and drops `told` once nothing is owed, or asked it as it ended; then a
/// barrier drops the watch sources and the root's cleanup sender on the UI thread, after the
/// retire. The logger ends after the dock's sender drops and its last write finishes. All of
/// this ends by `ANSWER`, and quit goes on either way.
async fn retire(natives: &Sender<NativeEvent>, cleanups: Receiver<()>) {
    let (told, settled) = async_channel::bounded::<()>(1);
    let asked = natives.try_send(NativeEvent::Quitting(told)).is_ok();
    shell::retired(
        asked.then_some(async move { settled.recv().await }),
        || async move {
            let stopped = run_on_main_thread(|| {
                let fullscreen = fullscreen::stop();
                watch::shutdown();
                dock::finish_cleanup();
                fullscreen
            })
            .await
            .ok()
            .flatten();
            if let Some(summary) = stopped {
                let _logged = blocking(move || summary.log()).await;
            }
            let _logged = cleanups.recv().await;
        },
        timer_until(Instant::now() + ANSWER),
    )
    .await;
}

/// The GPUI shell's own start: the same lock and log, so the two shells exclude each other.
pub(crate) fn start(
    launch: Result<Launch, LaunchError>,
) -> Result<(Launch, InstanceLock), ExitCode> {
    let (launch, lock) = startup::start(InstanceLock::admit_current_session, launch, || {
        logging::init(constants::SHELL_LOG)
    })
    .map_err(Refused::exit_code)?;
    if let Some(after) = launch.open_typing_after {
        OPEN_TYPING.set(after).ok();
    }
    if let Some(preset) = launch.kumo {
        KUMO.set(preset).ok();
    }
    Ok((launch, lock))
}

/// The main window, the dock: hidden until its first placement, frameless, never focused or
/// activated, above the dock level, click-through, transparent and off the taskbar, and fixed but
/// for where the shell puts it.
fn dock_window_attributes() -> WindowAttributes {
    let mut attributes = WindowAttributes::default();
    // A close press asks the one quit instead of closing at once.
    attributes.close_on_press = Some(false);
    attributes.frame = Some(WindowFrameStyle::None);
    for off in [
        &mut attributes.resizable,
        &mut attributes.movable,
        &mut attributes.minimizable,
        &mut attributes.maximizable,
        &mut attributes.focusable,
        &mut attributes.activate,
        &mut attributes.taskbar,
        &mut attributes.shadow,
    ] {
        *off = Some(false);
    }
    attributes.level = Some(WindowLevel::AboveDock);
    attributes.pointer_events = Some(WindowPointerEvents::None);
    attributes.transparent = Some(true);
    attributes
}

fn app_capabilities() -> Capabilities {
    let mut windows = WindowsGrant::default();
    windows.overlay = true;
    windows.kinds = vec![WindowKind::Normal, WindowKind::Panel];
    windows.max = Some(3);
    let mut capabilities = Capabilities::default();
    capabilities.application = true;
    capabilities.windows = Some(windows);
    capabilities
}

/// Runs the app until it quits, then ends the process: 0 when its message loop ended with 0, else 1.
pub(crate) fn run(deadline: Option<Instant>, backstop: Backstop) -> ExitCode {
    BACKSTOP
        .set(backstop)
        .expect("the app runs once in a process");
    // The engine makes the props as it mounts the root, which can come late: only what's left then,
    // so the quit can trail the deadline by the one commit before the view's timer starts.
    let look = KUMO
        .get()
        .and_then(|preset| preset.look)
        .unwrap_or_default();
    let root = Root::new::<EmptyApp>(move || EmptyAppProps {
        quit_after_ms: deadline.map(|deadline| {
            let left = deadline.saturating_duration_since(Instant::now());
            u64::try_from(left.as_millis()).unwrap_or(u64::MAX)
        }),
    })
    .app_id(constants::SHELL_APP_ID)
    .capabilities(app_capabilities())
    .appearance(look.appearance());
    // Read here, on the main thread, since this crate never logs on the engine thread.
    let root = if let Ok(tokens) = theme::tokens() {
        root.tokens(tokens)
    } else {
        tracing::error!("can't read the theme; drawing with NativeShell's default");
        root
    };
    let components = Components::default();
    binding::register(&components);
    // shortcut: NativeShell's own `log` lines go nowhere, since their content (paths, foreign
    // error text) isn't vetted for Kumochi's log; bridge them through an allow-list of targets
    // once the shell shows something worth diagnosing.
    run_app(
        AppSource::Rust(root),
        AppOptions {
            app_id: constants::SHELL_APP_ID.to_owned(),
            title: constants::DISPLAY_NAME.to_owned(),
            skip_taskbar: true,
            components,
            cache: CacheOptions::off(),
            ..AppOptions::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::task::{Context, Poll, Waker};

    use super::*;

    #[test]
    fn quit_waits_for_the_last_cleanup_write_even_after_it_left_the_queue() {
        let (send, reports) = async_channel::unbounded();
        let (done, logged) = async_channel::bounded(1);
        let (finish_write, writing) = async_channel::bounded::<()>(1);
        let failure = CleanupFailure::DeleteMaskBitmap;
        send.try_send(failure).expect("the cleanup report");
        drop(send);
        let mut writer = pin!(record_cleanups(reports, done, |reported| {
            assert_eq!(reported, failure);
            async { writing.recv().await.expect("the write finished") }
        }));
        let mut quit = pin!(shell::retired(
            None::<std::future::Ready<()>>,
            || logged.recv(),
            std::future::pending(),
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(writer.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(quit.as_mut().poll(&mut cx), Poll::Pending);
        finish_write
            .try_send(())
            .expect("finish the blocking write");
        assert_eq!(writer.as_mut().poll(&mut cx), Poll::Ready(()));
        assert_eq!(quit.as_mut().poll(&mut cx), Poll::Ready(()));
    }

    #[test]
    fn the_binary_has_the_name_the_staging_task_copies() {
        assert_eq!(
            concat!(env!("CARGO_BIN_NAME"), ".exe"),
            constants::NSH_SHELL_EXE
        );
    }

    #[test]
    fn the_window_grant_admits_the_click_through_dock_and_its_typing_panel() {
        let access = nsh_core::access::Access {
            declared: app_capabilities(),
            granted: None,
        };
        assert_eq!(
            access.check_window(WindowKind::Normal, &dock_window_attributes(), 0),
            Ok(())
        );
        assert_eq!(
            access.check_window(WindowKind::Panel, &WindowAttributes::default(), 1),
            Ok(())
        );
        assert_eq!(
            access.check_window(WindowKind::Normal, &app_window_attributes(), 2),
            Ok(()),
            "the app window is the third"
        );
        assert!(access.allows_application(), "the root owns explicit quit");
    }

    #[test]
    fn the_dock_window_is_a_click_through_overlay_that_never_takes_focus() {
        let a = dock_window_attributes();
        assert_eq!(
            (
                a.close_on_press,
                a.frame,
                a.level,
                a.pointer_events,
                a.transparent
            ),
            (
                Some(false),
                Some(WindowFrameStyle::None),
                Some(WindowLevel::AboveDock),
                Some(WindowPointerEvents::None),
                Some(true)
            )
        );
        assert_eq!(
            [
                a.resizable,
                a.movable,
                a.minimizable,
                a.maximizable,
                a.focusable,
                a.activate,
                a.taskbar,
                a.shadow
            ],
            [Some(false); 8]
        );
        assert_eq!(
            a.closable, None,
            "the quit's close route is the framework's own"
        );
    }

    #[test]
    fn an_argument_that_isnt_unicode_is_unknown() {
        // The flag with a valid delay, then an unpaired surrogate: a Windows argument, not Unicode.
        let mut arg: Vec<u16> = "--quit-after-ms=2000".encode_utf16().collect();
        arg.push(0xD800);
        assert_eq!(
            Launch::parse(std::iter::once(OsString::from_wide(&arg))),
            Err(LaunchError::Unknown)
        );
    }
}

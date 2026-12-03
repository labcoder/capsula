//! The UI thread owns the native sources; only a sticky change bit crosses to the pump.

use std::cell::RefCell;
use std::sync::Arc;

use async_channel::Sender;
use kumochi_shell_core::platform::screen_watch::{Changed, ScreenSources, Sources};
use windows::Win32::UI::WindowsAndMessaging::{WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCDESTROY};

use super::binding;
use crate::platform::shell::{NativeEvent, WatchAsk};

#[derive(Default)]
pub(super) struct Display(RefCell<Option<Changed>>);

impl Display {
    pub(super) fn ensure_placed(&self) {
        if self.0.borrow().is_none() {
            self.placed();
        }
    }

    pub(super) fn placed(&self) {
        let next = Changed::default();
        if let Some(old) = self.0.replace(Some(next.clone())) {
            old.set();
        }
        binding::tell(NativeEvent::Display(next));
    }

    pub(super) fn message(&self, message: u32) {
        match message {
            WM_DISPLAYCHANGE | WM_DPICHANGED if self.0.borrow().is_some() => self.placed(),
            WM_NCDESTROY => self.end(),
            _ => {}
        }
    }

    pub(super) fn end(&self) {
        if let Some(old) = self.0.take() {
            old.set();
            binding::tell(NativeEvent::ScreenWoke);
        }
    }
}

thread_local! {
    static SOURCES: RefCell<Option<ScreenSources>> = const { RefCell::new(None) };
}

pub(super) fn prepare(route: &Sender<NativeEvent>) {
    SOURCES.with_borrow_mut(|sources| {
        sources.get_or_insert_with(|| {
            let route = route.clone();
            ScreenSources::new(Arc::new(move || {
                route.try_send(NativeEvent::ScreenWoke).ok();
            }))
        });
    });
}

pub(super) fn run(ask: WatchAsk, route: &Sender<NativeEvent>) {
    SOURCES.with_borrow_mut(|sources| answer(ask, sources.as_mut(), route));
}

fn answer(ask: WatchAsk, mut sources: Option<&mut impl Sources>, route: &Sender<NativeEvent>) {
    let reply = match ask {
        WatchAsk::Start {
            lease,
            held,
            changed,
        } => {
            let started = !changed.is_set()
                && sources
                    .as_deref_mut()
                    .is_some_and(|s| s.start(changed, held));
            Some(NativeEvent::WatchStarted { lease, started })
        }
        WatchAsk::Stop => None,
    };
    if reply.is_none_or(|event| route.try_send(event).is_err())
        && let Some(sources) = sources
    {
        sources.stop();
    }
}

pub(super) fn shutdown() {
    SOURCES.with_borrow_mut(Option::take);
}

#[cfg(test)]
mod tests {
    use kumochi_protocol::message::LeaseGeneration;
    use kumochi_shell_core::input::TalkHeld;
    use windows::Win32::UI::Controls::{WM_MOUSEHOVER, WM_MOUSELEAVE};
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;

    use super::*;

    #[test]
    fn the_ui_acknowledges_the_synchronous_source_result_and_stops_if_the_pump_is_gone() {
        struct Source {
            grant: bool,
            listening: bool,
        }
        impl Sources for Source {
            fn start(&mut self, _: Changed, _: TalkHeld) -> bool {
                self.listening = self.grant;
                self.grant
            }
            fn stop(&mut self) {
                self.listening = false;
            }
        }
        let (route, events) = async_channel::unbounded();
        let lease = LeaseGeneration(7);
        for (grant, cancelled, expected) in [
            (false, false, false),
            (true, false, true),
            (true, true, false),
        ] {
            let mut source = Source {
                grant,
                listening: false,
            };
            let changed = Changed::default();
            if cancelled {
                changed.set();
            }
            let start = WatchAsk::Start {
                lease,
                changed,
                held: TalkHeld::default(),
            };
            answer(start, Some(&mut source), &route);
            let NativeEvent::WatchStarted {
                lease: ack,
                started,
            } = events.try_recv().expect("ack")
            else {
                panic!("expected the start result")
            };
            assert_eq!(
                (ack, started, source.listening),
                (lease, expected, expected)
            );
            answer(WatchAsk::Stop, Some(&mut source), &route);
            assert!(!source.listening);
        }
        drop(events);
        let mut source = Source {
            grant: true,
            listening: false,
        };
        let start = WatchAsk::Start {
            lease,
            changed: Changed::default(),
            held: TalkHeld::default(),
        };
        answer(start, Some(&mut source), &route);
        assert!(!source.listening);
    }

    #[test]
    fn hover_keeps_the_same_display_but_display_changes_invalidate_it_immediately() {
        let display = Display::default();
        display.placed();
        for message in [WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCDESTROY] {
            let current = display.0.borrow().clone().expect("current display");
            for hover in [WM_MOUSEMOVE, WM_MOUSEHOVER, WM_MOUSELEAVE] {
                display.message(hover);
                assert!(!current.is_set());
            }
            display.message(message);
            assert!(current.is_set());
        }
        assert!(display.0.borrow().is_none());
    }
}

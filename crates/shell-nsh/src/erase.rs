//! Delete everything in the app window: Settings → Privacy's "Your data" group with its
//! confirmation, and the maintenance page. What each says is a plain projection of shell-core's
//! erase status and the link's state, tested without `NativeShell`; the views only lay it out.

use std::fmt;

use kumochi_protocol::message::Category;
use kumochi_shell_core::link::LinkState;
use kumochi_shell_core::runs::{EraseStatus, Maintenance, NotSent, Refusal};
use kumochi_shell_core::strings::{Strings, Text};
use nsh_base::{ButtonElement, button, checkbox, dialog, theme};
use nsh_core::LiveRegion;
use nsh_core::element::{
    AccessibilityRole, Accessible, AnyElement, ComponentBuilder, Element, ElementTarget,
    FontWeight, IntoElement, Length, ParentElement, Signal, StyleRefinement, Styled, computed,
    dynamic, element_ref, px, scroll, signal, text, view, when, window,
};

use crate::ui::theme::Size;

/// The app window's page; `Hidden` closes the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Page {
    #[default]
    Hidden,
    Settings,
    Maintenance,
}

/// Everything the app window shows, as the pump last decided it.
#[derive(Clone, PartialEq)]
pub(crate) struct Screen {
    pub(crate) page: Page,
    pub(crate) status: EraseStatus,
    pub(crate) link: LinkState,
    /// The link's Retry the maintenance page offers, under its offer's id.
    pub(crate) retry: Option<u64>,
    /// This build may send a confirmation. While it can't, the final button stays disabled.
    pub(crate) offered: bool,
    /// The opening a confirmation made now is for: the pump issues one per Settings shown on an
    /// open ordinary profile, and a new connection or a spent press ends it.
    pub(crate) opening: Option<u64>,
    /// The app window this is for: the pump issues one each time the page leaves `Hidden`, and a
    /// close or unshown press about an earlier one changes nothing.
    pub(crate) window: u64,
    /// The assistant's name, for the consent's first line.
    pub(crate) assistant: String,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            page: Page::Hidden,
            status: EraseStatus::Offline,
            link: LinkState::Connecting,
            retry: None,
            offered: false,
            opening: None,
            window: 0,
            assistant: String::new(),
        }
    }
}

/// Kinds only: the assistant's name is the user's.
impl fmt::Debug for Screen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Screen")
            .field("page", &self.page)
            .field("status", &self.status)
            .field("link", &self.link)
            .field("retry", &self.retry)
            .field("offered", &self.offered)
            .field("opening", &self.opening)
            .field("window", &self.window)
            .field("assistant_len", &self.assistant.len())
            .finish()
    }
}

/// What the user did in the app window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    /// The final button of a confirmation opened under the pump's `opening`, with its checkbox.
    Confirm { opening: u64, remove_models: bool },
    /// Try again on the retry offer the page showed.
    TryAgain { offer: u64 },
    /// The close button of the app window shown for `window`.
    Close { window: u64 },
    /// The app window for `window` couldn't open, so nothing the pump asked for shows.
    Unshown { window: u64 },
}

/// The Delete everything row's control and the lines under it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    /// Delete…, enabled or not; `None` once a status replaces it.
    pub(crate) open: Option<bool>,
    pub(crate) lines: Vec<Text>,
}

pub(crate) fn row(status: EraseStatus, link: LinkState) -> Row {
    let (open, lines) = match status {
        _ if link == LinkState::Restarting => (None, vec![Text::EraseRestarting]),
        EraseStatus::Available => (Some(true), vec![]),
        EraseStatus::NotSent(NotSent::Busy) => (Some(true), vec![Text::EraseLocalBusy]),
        EraseStatus::NotSent(NotSent::Unsent) => (Some(true), vec![Text::EraseUnsent]),
        EraseStatus::Offline => (Some(false), vec![Text::EraseOffline]),
        EraseStatus::InUse => (Some(false), vec![Text::EraseInUse]),
        EraseStatus::Requesting => (None, vec![Text::EraseRequesting]),
        EraseStatus::Refused(Refusal::Busy) => (None, vec![Text::EraseBusy]),
        EraseStatus::Refused(Refusal::Failed) => (None, vec![Text::EraseFailed]),
        EraseStatus::Refused(Refusal::TooOld) => {
            (None, vec![Text::EraseTooOld, Text::EraseOldHelp])
        }
        EraseStatus::Maintenance(_) => (None, vec![]),
    };
    Row { open, lines }
}

/// One line of the maintenance page, in reading order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// The status, under the page's heading.
    Status(Text),
    Body(Text),
    /// One reported category.
    Item(Text),
}

/// The maintenance page under its heading.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub(crate) lines: Vec<Line>,
    /// Try again, under its offer's id.
    pub(crate) try_again: Option<u64>,
    /// The link's Retry, under its offer's id.
    pub(crate) retry: Option<u64>,
    pub(crate) quit: bool,
}

pub(crate) fn maintenance(state: Maintenance, link: LinkState, retry: Option<u64>) -> Status {
    let failed = matches!(link, LinkState::Failed | LinkState::StoreFull);
    let owed = Line::Body(Text::EraseOwed);
    let (lines, try_again) = match state {
        // The handover's reconnect is expected; only a real failure shows.
        Maintenance::Opening if !failed => {
            return Status {
                lines: vec![Line::Status(Text::EraseOpening)],
                try_again: None,
                retry: None,
                quit: false,
            };
        }
        Maintenance::Starting | Maintenance::Opening => {
            return Status {
                lines: vec![Line::Status(link_text(link))],
                try_again: None,
                retry: retry.filter(|_| failed),
                quit: true,
            };
        }
        Maintenance::Erasing => (vec![Line::Status(Text::EraseErasing), owed], None),
        Maintenance::Retrying => (vec![Line::Status(Text::EraseRetryPending), owed], None),
        Maintenance::Busy => (vec![Line::Status(Text::EraseMaintBusy), owed], None),
        Maintenance::Incomplete { remaining, retry } => {
            let mut lines = vec![Line::Status(Text::EraseIncomplete)];
            let items: Vec<Line> = Category::ALL
                .into_iter()
                .filter(|&category| remaining.contains(category))
                .map(|category| Line::Item(label(category)))
                .collect();
            if !items.is_empty() {
                lines.push(Line::Body(Text::EraseRemaining));
                lines.extend(items);
            }
            if remaining.contains(Category::Connections) {
                lines.push(Line::Body(Text::EraseConnectionsHelp));
            }
            lines.push(owed);
            (lines, retry)
        }
    };
    Status {
        lines,
        try_again,
        retry: None,
        quit: true,
    }
}

/// What the page says of the link while it has no erase state to show.
fn link_text(link: LinkState) -> Text {
    match link {
        LinkState::Failed => Text::Failed,
        LinkState::StoreFull => Text::StoreFull,
        LinkState::OutputUnavailable => Text::OutputUnavailable,
        LinkState::Connecting | LinkState::Connected => Text::Connecting,
        LinkState::Reconnecting | LinkState::Restarting => Text::Reconnecting,
    }
}

fn label(category: Category) -> Text {
    match category {
        Category::History => Text::EraseRemHistory,
        Category::Connections => Text::EraseRemConnections,
        Category::ClaudeSignIn => Text::EraseRemClaude,
        Category::Settings => Text::EraseRemSettings,
        Category::Logs => Text::EraseRemLogs,
        Category::Models => Text::EraseRemModels,
        Category::Other => Text::EraseRemOther,
    }
}

fn length(size: Size, fallback: f32) -> f32 {
    theme().number(size.token()).unwrap_or(fallback)
}

fn body(content: String) -> impl IntoElement {
    text(content)
        .text_size(|| px(length(Size::TextBody, 14.0)))
        .line_height(|| px(length(Size::LeadingBody, 20.0)))
        .text_color(|| theme().foreground)
}

fn muted(content: String) -> impl IntoElement {
    text(content)
        .text_size(|| px(length(Size::TextBody, 14.0)))
        .line_height(|| px(length(Size::LeadingBody, 20.0)))
        .text_color(|| theme().muted_foreground)
}

fn heading(content: String, size: Size, leading: Size) -> impl IntoElement {
    text(content)
        .role(AccessibilityRole::Header)
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(move || px(length(size, 20.0)))
        .line_height(move || px(length(leading, 26.0)))
        .text_color(|| theme().foreground)
}

/// How a button looks: the destructive commit is filled red, and its opener only red text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Danger,
    Destructive,
}

/// A button that never submits anything but its own press.
fn action(
    label: String,
    kind: Kind,
    disabled: impl Fn() -> bool + Clone + 'static,
    pressed: impl Fn() + 'static,
) -> ButtonElement {
    let (dim_bg, dim_text) = (disabled.clone(), disabled.clone());
    button()
        .disabled(disabled)
        .on_press(pressed)
        .px(px(14.0))
        .py(px(8.0))
        .rounded(|| px(length(Size::RadiusSm, 8.0)))
        .focus_visible(focus_ring)
        .bg(move || match kind {
            _ if dim_bg() => theme().muted,
            Kind::Destructive => theme().destructive,
            Kind::Plain | Kind::Danger => theme().secondary,
        })
        .child(text(label).text_color(move || match kind {
            _ if dim_text() => theme().muted_foreground,
            Kind::Destructive => theme().primary_foreground,
            Kind::Danger => theme().destructive,
            Kind::Plain => theme().foreground,
        }))
}

/// A checkbox with its help line under it, which screen readers read after its name.
fn choice(checked: Signal<bool>, label: String, help: String) -> impl IntoElement {
    let described = element_ref();
    view()
        .gap(|| px(length(Size::GapGroupHeader, 8.0)))
        .child(
            checkbox()
                .checked(move || checked.get())
                .on_change(move |next: &bool| checked.set(*next))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .focus_visible(focus_ring)
                .indicator_style(|s| {
                    s.size(px(18.0))
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(|| theme().border)
                        .checked(|s| s.bg(|| theme().primary).border_color(|| theme().primary))
                })
                .indicator(
                    text(move || if checked.get() { "✓" } else { "" })
                        .text_color(|| theme().primary_foreground),
                )
                .accessibility_described_by(move || Option::<ElementTarget>::from(described))
                .child(body(label)),
        )
        .child(view().element_ref(&described).child(muted(help)))
}

/// The keyboard focus ring, drawn outside the control.
fn focus_ring(style: StyleRefinement) -> StyleRefinement {
    style
        .ring(px(2.0))
        .ring_color(|| theme().ring)
        .ring_offset(px(2.0))
}

/// The app window's content: the page `screen` names, every press told to `tell`.
pub(crate) fn content(
    screen: Signal<Screen>,
    tell: impl Fn(Press) + Clone + 'static,
    quit: impl Fn() + Clone + 'static,
    retry: impl Fn(u64) + Clone + 'static,
) -> impl IntoElement {
    let page = computed(move || screen.with(|screen| screen.page));
    let pad = || px(length(Size::PadWindow, 28.0));
    // The opening the shown confirmation was made under; a new one from the pump closes it.
    let consent = signal(None::<u64>);
    let tell_page = tell.clone();
    view()
        .size_full()
        .bg(|| theme().background)
        .child(
            scroll().size_full().child(
                view()
                    .p(pad)
                    .gap(|| px(length(Size::GapGroup, 20.0)))
                    .child(dynamic(move || {
                        let tell = tell_page.clone();
                        let (quit, retry) = (quit.clone(), retry.clone());
                        match page.get() {
                            Page::Maintenance => {
                                maintenance_page(screen, tell, quit, retry).into_element()
                            }
                            Page::Settings | Page::Hidden => privacy(screen, move || {
                                consent.set(screen.with(|screen| screen.opening));
                            })
                            .into_element(),
                        }
                    })),
            ),
        )
        .child(when(
            move || {
                let opening = screen.with(|screen| screen.opening);
                consent.get().is_some() && consent.get() == opening && page.get() == Page::Settings
            },
            move || confirmation(screen, consent, tell.clone()),
        ))
}

fn privacy(screen: Signal<Screen>, open: impl Fn() + 'static) -> impl IntoElement {
    let strings = Strings::english();
    let (status, link, assistant) =
        screen.with(|screen| (screen.status, screen.link, screen.assistant.clone()));
    let row_state = row(status, link);
    let gap = || px(length(Size::GapGroupHeader, 8.0));
    let erase_row = view()
        .gap(gap)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(
                    view()
                        .flex_1()
                        .child(body(strings.get(Text::EraseTitle)))
                        .child(muted(strings.get(Text::EraseRowHelp))),
                )
                .children(row_state.open.map(|enabled| {
                    action(
                        strings.get(Text::EraseOpen),
                        Kind::Danger,
                        move || !enabled,
                        open,
                    )
                    .accessibility_label(format!(
                        "{}, {}",
                        strings.get(Text::EraseTitle),
                        strings.get(Text::EraseOpen)
                    ))
                })),
        )
        .child(
            view()
                .accessibility_live_region(|| LiveRegion::Polite)
                .gap(gap)
                .children(
                    row_state
                        .lines
                        .into_iter()
                        .map(|line| body(strings.with_app(line))),
                ),
        );
    view()
        .gap(|| px(length(Size::GapGroup, 20.0)))
        .child(heading(
            strings.get(Text::Settings),
            Size::TextHeading,
            Size::LeadingHeading,
        ))
        .child(heading(
            strings.get(Text::Privacy),
            Size::TextTitle,
            Size::LeadingTitle,
        ))
        .child(
            view()
                .gap(|| px(length(Size::GapCard, 6.0)))
                .child(muted(strings.get(Text::EraseGroup)))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            view()
                                .flex_1()
                                .child(body(strings.with_names(Text::ClearChatTitle, &assistant))),
                        )
                        // shortcut: Clear's flow isn't built here, so its row is placed inert.
                        .child(action(
                            strings.get(Text::ClearChatOpen),
                            Kind::Plain,
                            || true,
                            || {},
                        )),
                )
                .child(erase_row),
        )
}

fn confirmation(
    screen: Signal<Screen>,
    consent: Signal<Option<u64>>,
    tell: impl Fn(Press) + 'static,
) -> impl IntoElement {
    let strings = Strings::english();
    let (assistant, offered) = screen.with(|screen| (screen.assistant.clone(), screen.offered));
    // Unchecked at every opening: the dialog is made anew for each.
    let remove_models = signal(false);
    let close = move || consent.set(None);
    let scope = [
        strings.with_names(Text::EraseScopeHistory, &assistant),
        strings.with_app(Text::EraseScopeConnections),
        strings.get(Text::EraseScopeSettings),
        strings.with_app(Text::EraseScopeLogs),
    ];
    let title = strings.get(Text::EraseConfirmTitle);
    let cancel = element_ref();
    dialog()
        .role(AccessibilityRole::AlertDialog)
        .label(title.clone())
        .close_on_escape(true)
        .close_on_backdrop_press(false)
        .on_cancel(close)
        // Cancel takes the focus first, so Enter or Space alone never confirms.
        .on_open(move || cancel.focus())
        .child(
            // The backdrop takes presses and does nothing with them, so none click through.
            view()
                .size_full()
                .items_center()
                .justify_center()
                .bg(|| theme().background.opacity(0.6))
                .child(
                    // At most the window's height, less a margin: the body scrolls and the
                    // buttons stay in reach however the copy wraps.
                    view()
                        .max_w(px(460.0))
                        .max_h(|| Length::from(window().height - px(32.0)))
                        .p(|| px(length(Size::PadPanel, 20.0)))
                        .gap(|| px(length(Size::GapGroupHeader, 8.0)))
                        .rounded(|| px(length(Size::RadiusPopover, 14.0)))
                        .border_1()
                        .border_color(|| theme().border)
                        .bg(|| theme().popover)
                        .child(heading(title, Size::TextTitle, Size::LeadingTitle))
                        .child(
                            scroll().flex_shrink(1.0).min_h(px(0.0)).child(
                                view()
                                    .gap(|| px(length(Size::GapGroupHeader, 8.0)))
                                    .children(scope.into_iter().map(body))
                                    .child(muted(strings.get(Text::EraseOutside)))
                                    .child(choice(
                                        remove_models,
                                        strings.get(Text::EraseModelsChoice),
                                        strings.get(Text::EraseModelsHelp),
                                    ))
                                    .child(body(strings.with_app(Text::EraseWarning))),
                            ),
                        )
                        .child(
                            view()
                                .flex_shrink_0()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    action(
                                        strings.get(Text::EraseCancel),
                                        Kind::Plain,
                                        || false,
                                        close,
                                    )
                                    .element_ref(&cancel),
                                )
                                .child(action(
                                    strings.get(Text::EraseTitle),
                                    Kind::Destructive,
                                    move || !offered,
                                    move || {
                                        // Taken before anything re-renders, so a second press finds
                                        // nothing to confirm.
                                        if let Some(opening) = consent.get() {
                                            consent.set(None);
                                            tell(Press::Confirm {
                                                opening,
                                                remove_models: remove_models.get(),
                                            });
                                        }
                                    },
                                )),
                        ),
                ),
        )
}

fn maintenance_page(
    screen: Signal<Screen>,
    tell: impl Fn(Press) + 'static,
    quit: impl Fn() + 'static,
    retry: impl Fn(u64) + 'static,
) -> AnyElement {
    let strings = Strings::english();
    let (status, link, offer) = screen.with(|screen| (screen.status, screen.link, screen.retry));
    let EraseStatus::Maintenance(state) = status else {
        return view().into_element();
    };
    let page = maintenance(state, link, offer);
    let gap = || px(length(Size::GapGroupHeader, 8.0));
    let mut lines = view()
        .accessibility_live_region(|| LiveRegion::Polite)
        .gap(gap);
    // The reported categories read as one list, in the page's order.
    let mut items = Vec::new();
    for line in page.lines.into_iter().map(Some).chain([None]) {
        if let Some(Line::Item(text)) = line {
            items.push(body(format!("• {}", strings.with_app(text))).into_element());
            continue;
        }
        if !items.is_empty() {
            let list = view().role(AccessibilityRole::List).gap(gap);
            lines = lines.child(list.children(std::mem::take(&mut items)));
        }
        lines = match line {
            Some(Line::Status(status)) => lines.child(
                heading(
                    strings.with_app(status),
                    Size::TextTitle,
                    Size::LeadingTitle,
                )
                .into_element(),
            ),
            Some(Line::Body(text) | Line::Item(text)) => {
                lines.child(body(strings.with_app(text)).into_element())
            }
            None => lines,
        };
    }
    view()
        .gap(|| px(length(Size::GapGroup, 20.0)))
        .child(heading(
            strings.get(Text::EraseTitle),
            Size::TextHeading,
            Size::LeadingHeading,
        ))
        .child(lines)
        .child(
            view()
                .flex_row()
                .gap(px(8.0))
                .children(
                    page.quit
                        .then(|| action(strings.get(Text::Quit), Kind::Plain, || false, quit)),
                )
                .children(page.retry.map(|id| {
                    action(
                        strings.get(Text::Retry),
                        Kind::Plain,
                        || false,
                        move || retry(id),
                    )
                }))
                .children(page.try_again.map(|offer| {
                    action(
                        strings.get(Text::EraseTryAgain),
                        Kind::Plain,
                        || false,
                        move || tell(Press::TryAgain { offer }),
                    )
                })),
        )
        .into_element()
}

#[cfg(test)]
mod tests {
    use kumochi_protocol::message::Remaining;

    use super::*;

    fn left(categories: &[Category]) -> Remaining {
        let mut remaining = Remaining::default();
        for &category in categories {
            remaining.add(category);
        }
        remaining
    }

    #[test]
    fn the_row_shows_the_brain_s_answer_not_a_guess() {
        let link = LinkState::Connected;
        for (status, open, lines) in [
            (EraseStatus::Available, Some(true), vec![]),
            (EraseStatus::Offline, Some(false), vec![Text::EraseOffline]),
            (EraseStatus::InUse, Some(false), vec![Text::EraseInUse]),
            (
                EraseStatus::NotSent(NotSent::Unsent),
                Some(true),
                vec![Text::EraseUnsent],
            ),
            (
                EraseStatus::NotSent(NotSent::Busy),
                Some(true),
                vec![Text::EraseLocalBusy],
            ),
            (EraseStatus::Requesting, None, vec![Text::EraseRequesting]),
            (
                EraseStatus::Refused(Refusal::Busy),
                None,
                vec![Text::EraseBusy],
            ),
            (
                EraseStatus::Refused(Refusal::Failed),
                None,
                vec![Text::EraseFailed],
            ),
            (
                EraseStatus::Refused(Refusal::TooOld),
                None,
                vec![Text::EraseTooOld, Text::EraseOldHelp],
            ),
        ] {
            assert_eq!(row(status, link), Row { open, lines }, "{status:?}");
        }
        assert_eq!(
            row(EraseStatus::Requesting, LinkState::Restarting),
            Row {
                open: None,
                lines: vec![Text::EraseRestarting]
            }
        );
    }

    /// The reported categories in the order the user reads them, Other last, and the Connections help only while Connections is reported.
    #[test]
    fn incomplete_lists_exactly_what_was_reported() {
        let remaining = left(&[
            Category::Other,
            Category::Models,
            Category::Connections,
            Category::History,
        ]);
        let page = maintenance(
            Maintenance::Incomplete {
                remaining,
                retry: Some(4),
            },
            LinkState::Connected,
            None,
        );
        assert_eq!(
            page,
            Status {
                lines: vec![
                    Line::Status(Text::EraseIncomplete),
                    Line::Body(Text::EraseRemaining),
                    Line::Item(Text::EraseRemHistory),
                    Line::Item(Text::EraseRemConnections),
                    Line::Item(Text::EraseRemModels),
                    Line::Item(Text::EraseRemOther),
                    Line::Body(Text::EraseConnectionsHelp),
                    Line::Body(Text::EraseOwed),
                ],
                try_again: Some(4),
                retry: None,
                quit: true,
            }
        );
        let logs = maintenance(
            Maintenance::Incomplete {
                remaining: left(&[Category::Logs]),
                retry: None,
            },
            LinkState::Connected,
            None,
        );
        assert_eq!(
            logs.lines,
            [
                Line::Status(Text::EraseIncomplete),
                Line::Body(Text::EraseRemaining),
                Line::Item(Text::EraseRemLogs),
                Line::Body(Text::EraseOwed),
            ]
        );
        assert_eq!(
            logs.try_again, None,
            "no retry without this connection's offer"
        );
        let none = maintenance(
            Maintenance::Incomplete {
                remaining: Remaining::default(),
                retry: Some(4),
            },
            LinkState::Connected,
            None,
        );
        assert_eq!(
            none.lines,
            [
                Line::Status(Text::EraseIncomplete),
                Line::Body(Text::EraseOwed)
            ],
            "no empty list or its label"
        );
    }

    /// The handover keeps saying it's opening through its expected reconnect; a real failure
    /// gets the link's own recovery, never an erase retry.
    #[test]
    fn opening_survives_the_handover_but_not_a_failure() {
        let opening = maintenance(Maintenance::Opening, LinkState::Reconnecting, Some(3));
        assert_eq!(
            opening,
            Status {
                lines: vec![Line::Status(Text::EraseOpening)],
                try_again: None,
                retry: None,
                quit: false,
            }
        );
        for state in [Maintenance::Opening, Maintenance::Starting] {
            assert_eq!(
                maintenance(state, LinkState::Failed, Some(3)),
                Status {
                    lines: vec![Line::Status(Text::Failed)],
                    try_again: None,
                    retry: Some(3),
                    quit: true,
                }
            );
        }
        assert_eq!(
            maintenance(Maintenance::Starting, LinkState::Reconnecting, Some(3)),
            Status {
                lines: vec![Line::Status(Text::Reconnecting)],
                try_again: None,
                retry: None,
                quit: true,
            }
        );
        assert_eq!(
            maintenance(Maintenance::Erasing, LinkState::Connected, None).lines,
            [
                Line::Status(Text::EraseErasing),
                Line::Body(Text::EraseOwed)
            ]
        );
    }
}

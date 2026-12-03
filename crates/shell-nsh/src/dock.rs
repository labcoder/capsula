//! The pill, the bare peek and Kumo on it share the overlay and its confirmed placement.

use std::time::Instant;

use kumochi_shell_core::presence::geometry::peek::{RoundedRect, Visibility};
use kumochi_shell_core::presence::kumo::Mood;
use nsh_base::theme;
use nsh_core::element::{
    AdaptiveColor, BoxShadow, NativeView, ParentElement, Signal, Styled, View, color, effect, px,
    reduce_motion, signal, spawn, timer_until, untracked, view,
};
use nsh_core::time::now;

use crate::platform::shell::{DockGeometry, Told};
use crate::ui::kumo::{self, Preset};
use crate::ui::theme::Tone;
use crate::ui::{card, motion};

fn project(told: Told, now: Instant) -> (Mood, Option<Instant>) {
    let end = told.then.map(|(at, _)| at).filter(|at| *at > now);
    (told.at(now).mood(now), end)
}

/// One root-owned projection for the bar and tray, independent of the peek's mount.
pub(super) fn mood(facts: Signal<Told>, preset: Option<Preset>) -> Signal<Mood> {
    let read = move || preset.map_or_else(|| facts.get(), |preset| preset.told);
    let state = signal(project(untracked(read), now()).0);
    effect(move || {
        let told = read();
        let (mood, end) = project(told, now());
        let show = move |mood| {
            if state.get_untracked() != mood {
                state.set(mood);
            }
        };
        show(mood);
        if let Some(end) = end {
            // A newer report or disposal cancels this effect's sole outstanding wake.
            spawn(async move {
                timer_until(end).await;
                show(project(told, now()).0);
            });
        }
    });
    state
}

fn light(mood: Mood) -> Option<(Tone, f32)> {
    match mood {
        Mood::Ready | Mood::Offline | Mood::Quiet => None,
        Mood::Listening | Mood::Working => Some((Tone::LightListen, 0.65)),
        Mood::Speaking | Mood::Thinking => Some((Tone::LightSpeak, 0.65)),
        Mood::Done => Some((Tone::LightAttention, 0.70)),
        Mood::NeedsYou => Some((Tone::LightAttention, 0.90)),
        Mood::Failed => Some((Tone::LightError, 0.50)),
    }
}

pub(super) fn content(
    marker: NativeView,
    geometry: Signal<Option<DockGeometry>>,
    facts: Signal<Told>,
    preset: Option<Preset>,
    mood: Signal<Mood>,
) -> View {
    let placed = |surface: View, select: fn(DockGeometry) -> Option<RoundedRect>| {
        surface.absolute().style_with(move |s| {
            let bounds = geometry
                .get()
                .and_then(|g| select(g).map(|shape| g.local_shape(shape)));
            let Some([x, y, w, h, radius]) = bounds else {
                return s.hidden();
            };
            s.left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .rounded(px(radius))
        })
    };
    let pill = view()
        .bg(|| theme().background)
        .border_1()
        .style_with(move |s| {
            let mood = mood.get();
            let palette = theme();
            let ring = if mood == Mood::NeedsYou {
                palette.color(Tone::BarAttentionRing.token())
            } else {
                None
            };
            let s = s.border_color(ring.unwrap_or(AdaptiveColor::TRANSPARENT));
            let s = if reduce_motion() || preset.is_some_and(|p| p.still) {
                s.transition_none()
            } else {
                s.transition().duration(motion::LIGHT_MS).ease_out()
            };
            let Some((tone, strength)) = light(mood) else {
                return s;
            };
            let tint = palette.color(tone.token()).unwrap_or(palette.primary);
            s.shadow([BoxShadow {
                blur: px(6.0),
                spread: px(1.0),
                color: color(tint.opacity(strength)).into(),
                ..BoxShadow::default()
            }])
        });
    view()
        .child(marker.absolute().w(px(0.)).h(px(0.)))
        .children([
            placed(pill, |g| {
                (g.visibility == Some(Visibility::Rest)).then(|| g.shapes.pill())
            }),
            placed(card::solid(), |g| {
                (g.visibility == Some(Visibility::Open)).then(|| g.shapes.card())
            }),
        ])
        .children(kumo::view::on_peek(facts, geometry, preset))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kumochi_shell_core::presence::kumo::{Facts, Run};

    use super::*;

    #[test]
    fn done_arms_one_deadline_then_projects_the_standing_notice() {
        let now = Instant::now();
        let end = now + Duration::from_millis(1500);
        let done = Preset::parse("done").expect("a known preset").told;
        let Run::Done(start) = done.facts.run else {
            panic!("the Done preset starts a hop");
        };
        let expired = start + Duration::from_millis(1500);
        assert_eq!(project(done, start), (Mood::Done, Some(expired)));
        assert_eq!(project(done, expired), (Mood::Ready, None));

        let told = Told {
            facts: Facts {
                run: Run::Done(now),
                ..Facts::READY
            },
            then: Some((
                end,
                Facts {
                    run: Run::NeedsYou(now),
                    ..Facts::READY
                },
            )),
        };
        assert_eq!(
            project(told, now + Duration::from_millis(1499)),
            (Mood::Done, Some(end))
        );
        assert_eq!(project(told, end), (Mood::NeedsYou, None));
    }

    #[test]
    fn settled_lights_match_the_face_and_attention_is_the_strongest() {
        for mood in [Mood::Ready, Mood::Quiet, Mood::Offline] {
            assert_eq!(light(mood), None);
        }
        assert_eq!(
            light(Mood::Working).map(|(tone, _)| tone),
            Some(Tone::LightListen)
        );
        assert_eq!(
            light(Mood::Thinking).map(|(tone, _)| tone),
            Some(Tone::LightSpeak)
        );
        let (tone, strength) = light(Mood::NeedsYou).expect("attention lights the pill");
        assert_eq!(tone, Tone::LightAttention);
        let (tone, low) = light(Mood::Failed).expect("failure lights the pill");
        assert_eq!(tone, Tone::LightError);
        assert!(low < strength);
    }
}

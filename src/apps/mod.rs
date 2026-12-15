//! The apps this binary is built with. The kernel iterates `APPS` at the places named in
//! `crate::app`, and names no app itself.
//!
//! The journal events the apps write are here too, as `AppEvent`: one enum per app, kept beside
//! its code, that the kernel's `event::Event` carries untagged in its `App` variant as the object
//! it serializes to (`event::AppLine`).

use crate::app::App;

pub mod changes;
pub mod feedback;
pub mod inbox;
pub mod messages;
pub mod outputs;

/// The changes app comes first: its notices were said before every other app's, and still are.
/// Live tests come last: their poke pass ran after every other app's, and still does.
pub static APPS: &[&dyn App] = &[
    &changes::Changes,
    &feedback::Feedback,
    &outputs::Outputs,
    &messages::Messages,
    &crate::live_tests::LiveTests,
];

/// Registers `APPS` for a unit test that runs kernel code relying on the registry. Idempotent.
#[cfg(test)]
pub fn register_for_tests() {
    crate::app::register(APPS);
}

/// The name of every event otto writes, as the journal has it. Anything else in a journal, a wake
/// wrote with `otto state log`, and that is what a run's activity feed shows (`core::activity`).
/// By name rather than by type, because otto also writes some of these untyped (the lock events).
/// The kernel's own names (`event::KERNEL_EVENTS`), then each app's (`AppEvent::names`). A test in
/// `doc_examples` keeps this in step with the events, so a variant added without its name fails
/// rather than putting otto's bookkeeping in the feed.
pub static OTTO_EVENTS: std::sync::LazyLock<Vec<&'static str>> =
    std::sync::LazyLock::new(|| crate::event::KERNEL_EVENTS.iter().copied().chain(AppEvent::names()).collect());

/// Every event an app writes to a run's journal. Each app owns its enum, beside its code; the
/// kernel's `event::Event` carries this as its last, untagged variant, so an app's lines keep
/// their own `"event"` tag and read and write exactly as they always have.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum AppEvent {
    Feedback(feedback::FeedbackEvent),
    Outputs(outputs::OutputsEvent),
    Messages(messages::MessagesEvent),
    Changes(crate::apps::changes::ChangesEvent),
    Chat(crate::chat::ChatEvent),
}

impl AppEvent {
    /// Every event name the apps write, app by app.
    pub fn names() -> impl Iterator<Item = &'static str> {
        [
            feedback::FeedbackEvent::NAMES,
            outputs::OutputsEvent::NAMES,
            messages::MessagesEvent::NAMES,
            crate::apps::changes::ChangesEvent::NAMES,
            crate::chat::ChatEvent::NAMES,
        ]
        .into_iter()
        .flatten()
        .copied()
    }
}

macro_rules! into_event {
    ($($variant:ident($ty:ty)),* $(,)?) => {$(
        impl From<$ty> for crate::event::Event {
            fn from(event: $ty) -> Self {
                crate::event::Event::App(crate::event::AppLine::of(&AppEvent::$variant(event)))
            }
        }
    )*};
}

into_event! {
    Feedback(feedback::FeedbackEvent),
    Outputs(outputs::OutputsEvent),
    Messages(messages::MessagesEvent),
    Changes(crate::apps::changes::ChangesEvent),
    Chat(crate::chat::ChatEvent),
}

#[cfg(test)]
mod registry_tests {
    #[test]
    fn the_registry_holds_its_apps() {
        let names: Vec<&str> = super::APPS.iter().map(|a| a.name()).collect();
        assert_eq!(names, ["changes", "feedback", "outputs", "messages", "live-tests"]);
    }
}

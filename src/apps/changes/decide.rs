//! What a person's decisions about changes do: decide through `crate::apps::changes`, then wake
//! the run that acts next (`crate::core::wake_to_act`).

use crate::core::wake_to_act;
use crate::error::OttoError;
use crate::event::WakeCause;
use serde::Serialize;

/// What a person's decision about changes did, and which run was woken to act on it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeOutcome {
    pub decided: Vec<crate::apps::changes::Decided>,
    /// The run that acts next — the lander for an approval, the author for a revision — when it was
    /// woken, and why not when it wasn't.
    pub woke: Option<String>,
    pub not_woken: Option<String>,
}

/// Approve changes to land — as each one's process says, or as `how` says — and wake the lander to
/// land them.
pub fn approve_changes(refs: &[String], how: Option<crate::apps::changes::How>, note: Option<&str>, no_wake: bool) -> Result<ChangeOutcome, OttoError> {
    if refs.is_empty() {
        return Err(OttoError::usage("name the change and the version you looked at: <run>/<number>@v<k>, as `otto changes` lists it"));
    }
    let refs = refs.iter().map(|r| crate::apps::changes::Looked::parse(r)).collect::<Result<Vec<_>, _>>()?;
    let decided = crate::apps::changes::approve(&refs, how, note)?;
    let lander = crate::config::lander()?.expect("approve refuses without a lander");
    let (woke, not_woken) = if no_wake { (None, None) } else { wake_to_act(&lander, crate::state::Look::IfItsCheckAgrees, WakeCause::ChangeApproved) };
    Ok(ChangeOutcome { decided, woke, not_woken })
}

/// Ask a change's author for changes, and wake it to make them.
pub fn revise_change(reference: &str, text: &str, no_wake: bool) -> Result<ChangeOutcome, OttoError> {
    let r = crate::apps::changes::ChangeRef::parse(reference)?;
    let decided = crate::apps::changes::revise(&r, text)?;
    let (woke, not_woken) = if no_wake { (None, None) } else { wake_to_act(&r.run, crate::state::Look::Regardless, WakeCause::Note) };
    Ok(ChangeOutcome { decided: vec![decided], woke, not_woken })
}

fn lander_acts(decided: Vec<crate::apps::changes::Decided>, no_wake: bool) -> Result<ChangeOutcome, OttoError> {
    let lander = crate::config::lander()?;
    let (woke, not_woken) = match lander {
        Some(lander) if !no_wake => wake_to_act(&lander, crate::state::Look::IfItsCheckAgrees, WakeCause::Person),
        Some(_) => (None, None),
        None => (None, Some("no lander is set up".to_string())),
    };
    Ok(ChangeOutcome { decided, woke, not_woken })
}

/// Merge a change's pull request, now it is approved and passing: the lander does it.
pub fn merge_change(reference: &str, no_wake: bool) -> Result<ChangeOutcome, OttoError> {
    let r = crate::apps::changes::ChangeRef::parse(reference)?;
    lander_acts(vec![crate::apps::changes::merge(&r)?], no_wake)
}

/// Post the replies to reviewers a change's author drafted — one, or all: the lander does it.
pub fn post_replies(reference: &str, comment: Option<&str>, no_wake: bool) -> Result<ChangeOutcome, OttoError> {
    let r = crate::apps::changes::ChangeRef::parse(reference)?;
    lander_acts(vec![crate::apps::changes::post(&r, comment)?], no_wake)
}

/// Don't post replies a change's author drafted. Its author hears at its next wake.
pub fn discard_replies(reference: &str, comment: Option<&str>, text: Option<&str>) -> Result<ChangeOutcome, OttoError> {
    let r = crate::apps::changes::ChangeRef::parse(reference)?;
    Ok(ChangeOutcome { decided: vec![crate::apps::changes::discard(&r, comment, text)?], woke: None, not_woken: None })
}

/// Answer what a change's author asked, and wake it to act on the answer.
pub fn answer_change(reference: &str, text: &str, no_wake: bool) -> Result<ChangeOutcome, OttoError> {
    let r = crate::apps::changes::ChangeRef::parse(reference)?;
    let decided = crate::apps::changes::answer(&r, text)?;
    let told = decided.wake.clone().unwrap_or_else(|| r.run.clone());
    let (woke, not_woken) = if no_wake { (None, None) } else { wake_to_act(&told, crate::state::Look::Regardless, WakeCause::Note) };
    Ok(ChangeOutcome { decided: vec![decided], woke, not_woken })
}

/// Drop a change. Its author hears at its next wake; the lander is woken when there is cleaning up.
pub fn drop_change(reference: &str, text: Option<&str>, no_wake: bool) -> Result<ChangeOutcome, OttoError> {
    let r = crate::apps::changes::ChangeRef::parse(reference)?;
    let decided = crate::apps::changes::drop_change(&r, text)?;
    let cleanup = crate::apps::changes::due()?.iter().any(|d| d.run == r.run && d.n == r.n);
    let lander = crate::config::lander()?;
    let (woke, not_woken) = match lander {
        Some(lander) if cleanup && !no_wake => wake_to_act(&lander, crate::state::Look::IfItsCheckAgrees, WakeCause::Person),
        _ => (None, None),
    };
    Ok(ChangeOutcome { decided: vec![decided], woke, not_woken })
}

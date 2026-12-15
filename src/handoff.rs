//! The handoff a wake leaves for the next: the sections it must have, and reading and replacing
//! one of them.

/// The sections every handoff has, in order: what the harness asks each wake to write, and what
/// `otto state handoff` refuses a handoff without.
pub const HANDOFF_SECTIONS: &[&str] =
    &["Goal", "Where this is", "Decided", "This wake did", "Next wake must", "Needs", "Don't re-derive"];

/// The sections in [`HANDOFF_SECTIONS`] that `handoff` has no heading for, as written there. A
/// heading counts at any level and with anything after the name (`## Goal — copied verbatim`);
/// a section may be empty. A curly apostrophe reads as a straight one.
pub fn missing_handoff_sections(handoff: &str) -> Vec<&'static str> {
    let headings: Vec<String> = handoff
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let rest = line.trim_start_matches('#');
            (rest.len() < line.len() && rest.starts_with(' '))
                .then(|| rest.trim().to_lowercase().replace('\u{2019}', "'"))
        })
        .collect();
    HANDOFF_SECTIONS
        .iter()
        .copied()
        .filter(|name| !headings.iter().any(|h| h.starts_with(&name.to_lowercase())))
        .collect()
}

/// `handoff` with the body of its `name` section — the lines after its heading, up to the next
/// heading — replaced by `body`, its heading and every other section left as they were. The
/// heading is matched as [`missing_handoff_sections`] matches it. `None` when there is no such
/// heading.
pub fn replace_handoff_section(handoff: &str, name: &str, body: &str) -> Option<String> {
    fn heading(line: &str) -> Option<String> {
        let line = line.trim_start();
        let rest = line.trim_start_matches('#');
        (rest.len() < line.len() && rest.starts_with(' ')).then(|| rest.trim().to_lowercase().replace('\u{2019}', "'"))
    }
    let name = name.trim().to_lowercase().replace('\u{2019}', "'");
    let lines: Vec<&str> = handoff.lines().collect();
    let start = lines.iter().position(|line| heading(line).is_some_and(|h| h.starts_with(&name)))?;
    let end = lines[start + 1..].iter().position(|line| heading(line).is_some()).map_or(lines.len(), |i| start + 1 + i);
    let mut out: Vec<&str> = lines[..=start].to_vec();
    out.extend(body.trim_end_matches('\n').lines());
    out.extend(&lines[end..]);
    Some(format!("{}\n", out.join("\n")))
}

/// The lines of one handoff section, `## <name>` up to the next heading, trimmed and with blank
/// ones dropped. `None` when the section is missing or empty.
pub(crate) fn handoff_section<'a>(handoff: &'a str, name: &str) -> Option<Vec<&'a str>> {
    // A markdown heading is `#`s then a space; `#123 merged` at the start of a line is not one.
    fn heading(line: &str) -> Option<&str> {
        let line = line.trim_start();
        let rest = line.trim_start_matches('#');
        (rest.len() < line.len() && (rest.is_empty() || rest.starts_with(' '))).then(|| rest.trim())
    }
    let mut lines = handoff.lines().skip_while(|line| !heading(line).is_some_and(|text| text.to_lowercase().starts_with(name)));
    lines.next()?;
    let body: Vec<&str> =
        lines.take_while(|line| heading(line).is_none()).map(str::trim).filter(|line| !line.is_empty()).collect();
    (!body.is_empty()).then_some(body)
}

/// The handoff's `## Where this is` section — written for the person (the wake harness (`harness/wake/`)): one
/// sentence on where the run stands, then a few lines — joined onto one line for a list and a
/// summary that have room for a paragraph, not a layout. `None` when it is missing or empty.
pub fn where_this_is(handoff: &str) -> Option<String> {
    handoff_section(handoff, "where this is").map(|lines| lines.join(" "))
}


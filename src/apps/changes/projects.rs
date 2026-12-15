//! `otto config project` and `otto config process --delete`: which process a repository follows,
//! kept in the kernel's config. They live with the changes app because a project is a main
//! checkout as the changes app finds it (`main_repo`), and a process is the changes app's to apply.

use crate::config;

/// Remove a process. One a repository follows is refused: give the repository another first. Removing
/// a redefined built-in brings back otto's own.
pub fn delete_process(name: &str) -> Result<(), crate::error::OttoError> {
    let config = config::load()?;
    let process = config.process(name)?;
    let followers = config.projects_of(&process.name);
    if !followers.is_empty() && !config::Process::is_builtin_name(&process.name) {
        return Err(crate::error::OttoError::usage(format!(
            "{} follow{} \"{}\" — give {} another process first (`otto config project <repo> --process <name>`)",
            followers.iter().map(|r| super::home_relative(r)).collect::<Vec<_>>().join(", "),
            if followers.len() == 1 { "s" } else { "" },
            process.name,
            if followers.len() == 1 { "it" } else { "them" }
        )));
    }
    if !config.processes.iter().any(|p| p.name.eq_ignore_ascii_case(&process.name)) {
        return Err(crate::error::OttoError::usage(format!(
            "\"{}\" is built in: redefine it instead",
            process.name
        )));
    }
    config::edit(|object| {
        if let Some(list) = object.get_mut("processes").and_then(|l| l.as_array_mut()) {
            list.retain(|v| {
                !v.get("name")
                    .and_then(|n| n.as_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&process.name))
            });
            if list.is_empty() {
                object.remove("processes");
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// A repository as a person typed it — any checkout of it, or a directory inside one — as its main
/// checkout, which is what a change records and what a project is kept by.
pub fn resolve_project(repo: &str) -> Result<String, crate::error::OttoError> {
    let dir = config::resolve_workdir(repo)?;
    Ok(super::main_repo(&dir)?.display().to_string())
}

/// Have a repository follow a process, or (`None`) the standard one again. Returns the repository as
/// it is kept and the process it now follows.
pub fn save_project(repo: &str, process: Option<&str>) -> Result<(String, config::Process), crate::error::OttoError> {
    let repo = resolve_project(repo)?;
    let process = process.map(|name| config::load()?.process(name)).transpose()?;
    let config = config::edit(|object| {
        let map = object.entry("projects").or_insert_with(|| serde_json::json!({}));
        let map = map
            .as_object_mut()
            .ok_or_else(|| crate::error::OttoError::usage("\"projects\" in config.json is not an object"))?;
        match &process {
            Some(p) if !p.name.eq_ignore_ascii_case(config::STANDARD_PROCESS) => {
                map.insert(repo.clone(), serde_json::Value::String(p.name.clone()))
            }
            _ => map.remove(&repo),
        };
        if map.is_empty() {
            object.remove("projects");
        }
        Ok(())
    })?;
    let process = config.process_for(&repo);
    Ok((repo, process))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{config_path, LandMode};

    #[test]
    fn a_followed_or_built_in_process_is_not_removed() {
        let _h = crate::paths::test_support::TempHome::new();
        std::fs::write(
            config_path(),
            r#"{"processes":[{"name":"reviewed","mode":"pr"}],"projects":{"/r":"reviewed"}}"#,
        )
        .unwrap();
        assert!(
            delete_process("reviewed").unwrap_err().to_string().contains("/r follows"),
            "a followed process is kept"
        );
        assert!(delete_process("standard").unwrap_err().to_string().contains("built in"));
        std::fs::write(config_path(), r#"{"processes":[{"name":"reviewed","mode":"pr"}]}"#).unwrap();
        delete_process("reviewed").unwrap();
        assert!(config::load().unwrap().processes.is_empty());
    }

    #[test]
    fn standard_can_be_redefined_and_reset() {
        let _h = crate::paths::test_support::TempHome::new();
        config::save_process(config::Process {
            name: "standard".into(),
            mode: LandMode::Push,
            merge_when_ready: false,
            start: None,
            land: None,
            allow_changes: None,
        })
        .unwrap();
        let config = config::load().unwrap();
        assert_eq!(config.processes().len(), 2, "the redefinition replaces the built-in one");
        assert_eq!(config.process_for("/any").mode, LandMode::Push);
        delete_process("standard").unwrap();
        assert_eq!(config::load().unwrap().process_for("/any").mode, LandMode::Pr);
        assert!(delete_process("direct").unwrap_err().to_string().contains("built in"));
    }
}

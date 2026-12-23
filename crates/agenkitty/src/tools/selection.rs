#[cfg(unix)]
use super::known_process_tool_ids;
use super::{
    default_fs_read_only_tool_ids, default_session_tool_ids, known_artifact_tool_ids,
    known_memory_tool_ids, known_patch_tool_ids, known_secret_tool_ids, known_session_tool_ids,
    known_skill_tool_ids, resolve_fs_tool_ids,
};

pub fn default_read_only_tool_ids() -> Vec<String> {
    let mut ids = default_fs_read_only_tool_ids();
    ids.extend(default_session_tool_ids());
    // Skills are read-only and advertised by the system-prompt index; the
    // tools must be callable by default for that flow to work. With no
    // catalog they answer `not_found` and cost nothing.
    ids.extend(known_skill_tool_ids().map(String::from));
    ids
}

pub fn resolve_tool_ids(raw: &[String]) -> Result<Vec<String>, String> {
    resolve_tool_ids_with_extra(raw, &[])
}

pub(crate) fn resolve_tool_ids_with_extra(
    raw: &[String],
    extra: &[String],
) -> Result<Vec<String>, String> {
    if raw.is_empty() {
        let mut ids = default_read_only_tool_ids();
        ids.extend_from_slice(extra);
        return Ok(ids);
    }

    let mut ids = Vec::new();
    for value in raw {
        for id in value.split(',').map(str::trim).filter(|id| !id.is_empty()) {
            if id.eq_ignore_ascii_case("none") {
                return Ok(Vec::new());
            }
            if !is_known_tool_id(id) && !extra.iter().any(|extra_id| extra_id == id) {
                return Err(format!("unknown tool `{id}`"));
            }
            if !ids.iter().any(|existing| existing == id) {
                ids.push(id.to_string());
            }
        }
    }
    Ok(ids)
}

pub(super) fn is_known_tool_id(id: &str) -> bool {
    // Network tools (`net.fetch`) are deliberately absent: they are opt-in via
    // `register_network_tools(builder, NetPolicy)` and not part of the default
    // `register_tools` runtime. Accepting the id here would let `--tools
    // net.fetch` resolve to a tool no descriptor is exposed for. They join this
    // set once the project-config policy plumbing lands (Phase 7).
    //
    // The `mcp.*` verbs + imported `mcp.<server>.<tool>` adapters are likewise
    // opt-in via `register_mcp_tools(builder, runtime)` and intentionally absent
    // here: their descriptors do not exist until the verbs land (Phase 2+), and
    // the imported ids are dynamic per-server.
    resolve_fs_tool_ids(&[id.to_string()]).is_ok()
        || known_session_tool_ids().contains(&id)
        || known_memory_tool_ids().contains(&id)
        || known_artifact_tool_ids().contains(&id)
        || known_patch_tool_ids().contains(&id)
        || known_secret_tool_ids().contains(&id)
        || known_skill_tool_ids().contains(&id)
        || is_known_process_tool_id(id)
        || id == agenkitty_core::recipes::TEST_TOOL
        || id == agenkitty_core::ship::SHIP_TOOL
}

#[cfg(unix)]
fn is_known_process_tool_id(id: &str) -> bool {
    known_process_tool_ids().contains(&id)
}

#[cfg(not(unix))]
fn is_known_process_tool_id(_id: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::super::{
        MEMORY_SEARCH_TOOL_ID, MEMORY_WRITE_TOOL_ID, SECRET_LIST_TOOL_ID,
        SESSION_CHECKPOINT_TOOL_ID, SESSION_EVENTS_TOOL_ID, SESSION_INFO_TOOL_ID,
        SESSION_NOTE_TOOL_ID, SESSION_SUMMARY_TOOL_ID, SKILL_READ_TOOL_ID, SKILL_USE_TOOL_ID,
    };
    use super::*;

    #[test]
    fn default_tools_include_read_only_session_tools() {
        let ids = default_read_only_tool_ids();
        assert!(ids.contains(&SESSION_INFO_TOOL_ID.to_string()));
        assert!(ids.contains(&SESSION_EVENTS_TOOL_ID.to_string()));
        assert!(!ids.contains(&SESSION_NOTE_TOOL_ID.to_string()));
        assert!(!ids.contains(&SESSION_SUMMARY_TOOL_ID.to_string()));
        assert!(!ids.contains(&SESSION_CHECKPOINT_TOOL_ID.to_string()));
        assert!(!ids.contains(&SECRET_LIST_TOOL_ID.to_string()));
    }

    #[test]
    fn resolver_accepts_secret_tools_when_requested() {
        assert_eq!(
            resolve_tool_ids(&[SECRET_LIST_TOOL_ID.to_string()]).unwrap(),
            vec![SECRET_LIST_TOOL_ID.to_string()]
        );
    }

    #[test]
    fn skill_tools_are_known_and_default() {
        // In the default read-only set: the system-prompt index advertises
        // them, so they must be callable without explicit `--tools` opt-in.
        let defaults = default_read_only_tool_ids();
        for id in known_skill_tool_ids() {
            assert!(defaults.contains(&id.to_string()));
        }
        assert_eq!(
            resolve_tool_ids(&["skill.use,skill.read".to_string()]).unwrap(),
            vec![
                SKILL_USE_TOOL_ID.to_string(),
                SKILL_READ_TOOL_ID.to_string()
            ]
        );
    }

    #[test]
    fn memory_tools_are_known_but_opt_in() {
        // Resolvable by explicit opt-in via `--tools`.
        assert_eq!(
            resolve_tool_ids(&["memory.search,memory.write".to_string()]).unwrap(),
            vec![
                MEMORY_SEARCH_TOOL_ID.to_string(),
                MEMORY_WRITE_TOOL_ID.to_string()
            ]
        );
        // But never present in the default read-only set.
        let defaults = default_read_only_tool_ids();
        for id in known_memory_tool_ids() {
            assert!(!defaults.contains(&id.to_string()));
        }
    }
}

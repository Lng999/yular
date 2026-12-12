//! The names under which MCP tools are shown to the model.
//!
//! A tool `search` on the server `docs` becomes `docs__search`. The name must
//! satisfy every place it goes:
//!
//! * yular's own rule for tool names: ASCII letters, digits, `_` and `-`;
//! * the providers' limit of 64 characters, minus the `mcp__` prefix the
//!   Claude subscription route adds to every tool name, so at most
//!   [`MAX_TOOL_NAME_LEN`] (59) characters;
//! * uniqueness among all tools, compared without regard to case, because
//!   not every provider treats `A` and `a` as different;
//! * no clash with the built-in tools (`read`, `write`, `edit`, `shell`).
//!
//! The name always contains `__`, which no built-in tool name does, so MCP
//! tools can never take a built-in tool's place; the reserved names are
//! checked anyway, in case a built-in tool with `__` in its name is ever
//! added. Characters MCP allows in tool names but yular does not (such as
//! `.`) become `_`. A name that is too long or already taken is shortened and
//! given an 8-digit hexadecimal suffix computed from the server and tool
//! names, so the same configuration always produces the same names, session
//! after session, and permission rules that name a tool keep working.

use std::collections::HashSet;

/// The longest tool name produced: 64 characters, the providers' limit, less
/// the 5 of the `mcp__` prefix added by the Claude subscription route.
pub const MAX_TOOL_NAME_LEN: usize = 64 - "mcp__".len();

/// Between the server's name and the tool's.
const SEPARATOR: &str = "__";

/// The longest piece of the server name kept in a shortened tool name, so
/// a long server name still leaves room for the tool's own name.
const MAX_SERVER_PART: usize = 20;

/// Built-in tool names no MCP tool may use.
const RESERVED: [&str; 4] = ["read", "write", "edit", "shell"];

/// Names for tools given as `(server name, tool name)` pairs, in the same
/// order. Earlier tools get the plain name when two would clash, so the
/// order should be stable (servers in configuration order, tools in the
/// order the server lists them).
pub(crate) fn assign_names(tools: &[(&str, &str)]) -> Vec<String> {
    let mut taken: HashSet<String> = RESERVED.iter().map(|name| name.to_string()).collect();
    let mut names = Vec::with_capacity(tools.len());
    for &(server, tool) in tools {
        let server_part = sanitize(server, "server");
        let tool_part = sanitize(tool, "tool");
        let plain = format!("{server_part}{SEPARATOR}{tool_part}");
        let name =
            if plain.len() <= MAX_TOOL_NAME_LEN && !taken.contains(&plain.to_ascii_lowercase()) {
                plain
            } else {
                (0u32..)
                    .map(|attempt| shortened(&server_part, &tool_part, server, tool, attempt))
                    .find(|candidate| !taken.contains(&candidate.to_ascii_lowercase()))
                    // `0u32..` only ends after four billion clashing candidates.
                    .unwrap_or_default()
            };
        taken.insert(name.to_ascii_lowercase());
        names.push(name);
    }
    names
}

/// Keeps ASCII letters, digits, `_` and `-`; everything else becomes `_`.
fn sanitize(name: &str, if_empty: &str) -> String {
    if name.is_empty() {
        return if_empty.to_string();
    }
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A name within the length limit that ends with a hash of the original
/// names (and of `attempt`, which only changes after a clash of hashes).
fn shortened(server_part: &str, tool_part: &str, server: &str, tool: &str, attempt: u32) -> String {
    let hash = fnv1a(&[
        server.as_bytes(),
        b"\0",
        tool.as_bytes(),
        &attempt.to_le_bytes(),
    ]);
    let suffix = format!("_{hash:08x}");
    // Both parts are ASCII, so bytes and characters are the same.
    let server_part = &server_part[..server_part.len().min(MAX_SERVER_PART)];
    let budget = MAX_TOOL_NAME_LEN - server_part.len() - SEPARATOR.len() - suffix.len();
    let tool_part = &tool_part[..tool_part.len().min(budget)];
    format!("{server_part}{SEPARATOR}{tool_part}{suffix}")
}

/// The 32-bit FNV-1a hash. Written out rather than taken from the standard
/// library because `std`'s hashers do not promise the same output across
/// Rust versions, and these names must not change when yular is rebuilt.
fn fnv1a(parts: &[&[u8]]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for part in parts {
        for byte in *part {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_valid(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_TOOL_NAME_LEN
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }

    #[test]
    fn plain_names_join_server_and_tool() {
        assert_eq!(
            assign_names(&[("docs", "search"), ("git", "log")]),
            ["docs__search", "git__log"]
        );
    }

    #[test]
    fn characters_outside_the_tool_name_alphabet_become_underscores() {
        let names = assign_names(&[
            ("docs", "admin.tools.list"),
            ("docs", "ünï cödé"),
            ("docs", ""),
        ]);
        assert_eq!(names[0], "docs__admin_tools_list");
        assert_eq!(names[1], "docs___n__c_d_");
        assert_eq!(names[2], "docs__tool");
        assert!(names.iter().all(|name| is_valid(name)));
    }

    #[test]
    fn a_name_at_the_limit_is_kept_and_one_over_is_shortened() {
        let server = "s";
        let fits = "t".repeat(MAX_TOOL_NAME_LEN - 3);
        let too_long = "u".repeat(MAX_TOOL_NAME_LEN - 2);
        let names = assign_names(&[(server, &fits), (server, &too_long)]);
        assert_eq!(names[0].len(), MAX_TOOL_NAME_LEN);
        assert_eq!(names[0], format!("s__{fits}"));
        assert_eq!(names[1].len(), MAX_TOOL_NAME_LEN);
        assert!(names[1].starts_with("s__uuu"));
        assert!(is_valid(&names[1]));
        assert_ne!(names[0], names[1]);
    }

    #[test]
    fn long_server_and_tool_names_both_fit_and_stay_distinct() {
        let server = "a-very-long-server-name-that-goes-on-and-on";
        let tool_a = format!("{}_alpha", "x".repeat(80));
        let tool_b = format!("{}_beta", "x".repeat(80));
        let names = assign_names(&[(server, &tool_a), (server, &tool_b)]);
        for name in &names {
            assert!(is_valid(name), "{name}");
            assert!(name.starts_with(&server[..MAX_SERVER_PART]));
            assert!(name.contains("__xxx"));
        }
        assert_ne!(names[0], names[1]);
    }

    #[test]
    fn names_that_clash_after_cleaning_are_told_apart_and_the_first_keeps_its_name() {
        let names = assign_names(&[("docs", "a.b"), ("docs", "a_b"), ("docs", "A_B")]);
        assert_eq!(names[0], "docs__a_b");
        assert!(names[1].starts_with("docs__a_b_"));
        assert!(names[2].starts_with("docs__A_B_"));
        let lowered: HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
        assert_eq!(lowered.len(), 3);
    }

    #[test]
    fn a_server_and_tool_split_differently_do_not_share_a_name() {
        // `a` + `b__c` and `a__b` + `c` both read `a__b__c`.
        let names = assign_names(&[("a", "b__c"), ("a__b", "c")]);
        assert_eq!(names[0], "a__b__c");
        assert_ne!(names[0], names[1]);
        assert!(is_valid(&names[1]));
    }

    #[test]
    fn names_never_equal_a_builtin_tool() {
        let names = assign_names(&[("x", "read"), ("", "shell")]);
        for name in &names {
            assert!(!RESERVED.contains(&name.as_str()), "{name}");
            assert!(name.contains(SEPARATOR));
        }
        assert_eq!(names[1], "server__shell");
    }

    #[test]
    fn the_same_tools_always_get_the_same_names() {
        let tools = [("docs", "a.b"), ("docs", "a_b"), ("srv", &*"z".repeat(100))];
        assert_eq!(assign_names(&tools), assign_names(&tools));
        // The hash is fixed, not seeded per process.
        assert_eq!(fnv1a(&[b"a"]), 0xe40c_292c);
    }
}

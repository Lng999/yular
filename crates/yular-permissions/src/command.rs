//! Matching shell commands against command rules.
//!
//! This is deliberately not a shell parser. It only answers two questions:
//! is a command *simple* (it contains nothing that could start a second
//! command or redirect output), and does a simple command start with a given
//! prefix at a word boundary. Anything it is unsure about counts as not
//! simple, which only ever leads to the user being asked.

/// Characters that make a command compound, for bash, sh and PowerShell
/// alike, since a rule file does not know which shell will run it:
///
/// - `;`, `&`, `|`, newline and carriage return separate or chain commands
///   (`&` is also PowerShell's call operator);
/// - a backtick substitutes a command in bash (and escapes in PowerShell);
/// - `<` and `>` redirect;
/// - `(` and `)` cover `$(...)` and `<(...)` in bash, and in PowerShell an
///   argument in parentheses, `$(...)` or `@(...)` runs a command;
/// - `{` and `}` delimit PowerShell script blocks and bash groups.
///
/// Quoting is not understood, so `git commit -m "a; b"` counts as compound
/// too. That costs a question, never a wrong allow.
const COMPOUND: &[char] = &[';', '&', '|', '`', '<', '>', '\n', '\r', '(', ')', '{', '}'];

/// The characters a word in an offered prefix rule may contain. Anything
/// else (quotes, `$`, `=`, globs, escapes) can change what the word means
/// to the shell, and a prefix built from it would cover more than it seems.
fn is_plain_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | ':' | '+' | '@' | '-')
}

/// A command without surrounding whitespace. Only the characters every
/// supported shell treats as blanks are removed: a leading no-break space,
/// for instance, is part of the command name to bash.
pub(crate) fn trim(command: &str) -> &str {
    command.trim_matches([' ', '\t', '\n', '\r'])
}

/// Whether a command contains nothing that could run a second command or
/// redirect output. See [`COMPOUND`].
pub(crate) fn is_simple(command: &str) -> bool {
    !command.contains(COMPOUND)
}

/// The words of a command, split at spaces and tabs.
fn words(command: &str) -> impl Iterator<Item = &str> {
    command.split([' ', '\t']).filter(|word| !word.is_empty())
}

/// Whether a command matches an exact-command rule.
pub(crate) fn matches_exact(rule: &str, command: &str) -> bool {
    trim(rule) == trim(command)
}

/// Whether a command matches a prefix rule: it is simple, and it is the
/// prefix itself or the prefix followed by a space or tab.
pub(crate) fn matches_prefix(prefix: &str, command: &str) -> bool {
    let command = trim(command);
    let prefix = trim(prefix);
    if prefix.is_empty() || !is_simple(command) {
        return false;
    }
    match command.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => rest.starts_with([' ', '\t']),
        None => false,
    }
}

/// Whether a prefix is narrow enough to be remembered from a prompt: at
/// least two plain words separated by single spaces, none of them an
/// option (`git -c` would let any configuration through).
pub(crate) fn is_safe_prefix(prefix: &str) -> bool {
    let parts: Vec<&str> = prefix.split(' ').collect();
    parts.len() >= 2
        && parts.iter().all(|word| {
            !word.is_empty() && !word.starts_with('-') && word.chars().all(is_plain_word_char)
        })
}

/// The prefix rule to offer for a command: its first two words, if the
/// command is simple, has at least three words and those two words are
/// plain (see [`is_safe_prefix`]).
pub(crate) fn offered_prefix(command: &str) -> Option<String> {
    let command = trim(command);
    if !is_simple(command) || words(command).count() < 3 {
        return None;
    }
    let mut first_two = words(command);
    let prefix = format!("{} {}", first_two.next()?, first_two.next()?);
    // The prefix must cover the command it is offered for; with two spaces
    // between the words it would not, and offering it would be pointless.
    (is_safe_prefix(&prefix) && matches_prefix(&prefix, command)).then_some(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operator_makes_a_command_compound() {
        for command in [
            "git status; rm -rf x",
            "git status && rm -rf x",
            "git status & rm -rf x",
            "git status || rm -rf x",
            "git status | sh",
            "git status `rm -rf x`",
            "git status $(rm -rf x)",
            "git status > /etc/passwd",
            "git status >> file",
            "git status < input",
            "git status\nrm -rf x",
            "git status\rrm -rf x",
            "git status <(rm -rf x)",
            "git status { Remove-Item x }",
            "git status (Remove-Item x)",
            "git status @(Remove-Item x)",
            "git status |& tee x",
        ] {
            assert!(!is_simple(command), "{command:?}");
            assert!(!matches_prefix("git status", command), "{command:?}");
        }
        assert!(is_simple("git status --short"));
    }

    #[test]
    fn prefixes_match_whole_words_only() {
        assert!(matches_prefix("git push", "git push"));
        assert!(matches_prefix("git push", "git push origin main"));
        assert!(matches_prefix("git push", "git push\torigin"));
        assert!(matches_prefix("git push", "  git push origin  "));
        assert!(!matches_prefix("git push", "git pushx"));
        assert!(!matches_prefix("git push", "git  push"));
        assert!(!matches_prefix("git push", "xgit push"));
        assert!(!matches_prefix("git push", ""));
        assert!(!matches_prefix("", "git push"));
        assert!(!matches_prefix("git push", "git push\u{a0}--force"));
    }

    #[test]
    fn exact_commands_ignore_surrounding_whitespace_only() {
        assert!(matches_exact("cargo test", "  cargo test\n"));
        assert!(!matches_exact("cargo test", "cargo  test"));
        assert!(!matches_exact("cargo test", "cargo test --all"));
        assert!(!matches_exact("cargo test", "\u{a0}cargo test"));
    }

    #[test]
    fn offered_prefixes_are_the_first_two_plain_words() {
        assert_eq!(
            offered_prefix("cargo test --workspace").as_deref(),
            Some("cargo test")
        );
        assert_eq!(offered_prefix("cargo test"), None);
        assert_eq!(offered_prefix("cargo test --a; rm x"), None);
        assert_eq!(offered_prefix("git -c core.pager=sh log"), None);
        assert_eq!(offered_prefix("FOO=1 cargo test"), None);
        assert_eq!(offered_prefix("$X status now"), None);
        assert_eq!(offered_prefix("\"git\" status now"), None);
        assert_eq!(offered_prefix("cargo  test --workspace"), None);
        assert_eq!(offered_prefix(""), None);
    }

    #[test]
    fn safe_prefixes_need_two_plain_words() {
        assert!(is_safe_prefix("cargo test"));
        assert!(is_safe_prefix("./scripts/build.sh release"));
        assert!(!is_safe_prefix("cargo"));
        assert!(!is_safe_prefix("cargo -v"));
        assert!(!is_safe_prefix("cargo  test"));
        assert!(!is_safe_prefix("cargo test;"));
        assert!(!is_safe_prefix(" cargo test"));
        assert!(!is_safe_prefix("bash \"-c\""));
    }
}

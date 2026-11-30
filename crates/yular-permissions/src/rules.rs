//! Rules and the TOML files that hold them.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::PermissionError;
use crate::command;
use crate::pattern::PathPattern;

/// What a rule does with the tool calls it matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// Run the call without asking.
    Allow,
    /// Ask the user first.
    Ask,
    /// Refuse the call.
    Deny,
}

/// Which tools a rule applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ToolMatch {
    /// Every tool.
    Any,
    /// The tool with exactly this name.
    Named(String),
}

/// Which accesses of a tool a rule applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetMatch {
    /// Every access, including [`Access::Unknown`](crate::Access::Unknown).
    Any,
    /// Reads and writes of paths matching this glob. Relative globs are
    /// relative to the project root; see the crate documentation.
    Path(String),
    /// Commands that are exactly this string, ignoring surrounding
    /// whitespace.
    Command(String),
    /// Simple commands that start with this string at a word boundary. See
    /// the crate documentation for what "simple" means.
    CommandPrefix(String),
}

/// One permission rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Rule {
    /// What happens to matching calls.
    pub effect: Effect,
    /// The tools it applies to.
    pub tool: ToolMatch,
    /// The accesses it applies to.
    pub target: TargetMatch,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let effect = match self.effect {
            Effect::Allow => "allow",
            Effect::Ask => "ask before",
            Effect::Deny => "deny",
        };
        write!(f, "{effect} ")?;
        match &self.tool {
            ToolMatch::Any => write!(f, "every tool")?,
            ToolMatch::Named(name) => write!(f, "`{name}`")?,
        }
        match &self.target {
            TargetMatch::Any => Ok(()),
            TargetMatch::Path(glob) => write!(f, " on paths matching `{glob}`"),
            TargetMatch::Command(command) => write!(f, " running exactly `{command}`"),
            TargetMatch::CommandPrefix(prefix) => {
                write!(f, " running commands starting with `{prefix}`")
            }
        }
    }
}

/// A rule ready to be matched, with where it came from.
#[derive(Debug, Clone)]
pub(crate) struct LoadedRule {
    /// The rule as written.
    pub(crate) rule: Rule,
    /// The compiled glob, for a path rule.
    pub(crate) pattern: Option<PathPattern>,
    /// The file it was read from, if any.
    pub(crate) file: Option<PathBuf>,
}

impl LoadedRule {
    /// Checks a rule and compiles its glob.
    pub(crate) fn new(
        rule: Rule,
        file: Option<PathBuf>,
        project_root: &Path,
        home: Option<&Path>,
    ) -> Result<LoadedRule, String> {
        if let ToolMatch::Named(name) = &rule.tool {
            if name.trim().is_empty() {
                return Err("`tool` is empty; omit it to match every tool".to_owned());
            }
        }
        let pattern = match &rule.target {
            TargetMatch::Any => None,
            TargetMatch::Path(glob) => Some(PathPattern::parse(glob, project_root, home)?),
            TargetMatch::Command(text) => {
                if command::trim(text).is_empty() {
                    return Err("`command` is empty".to_owned());
                }
                None
            }
            TargetMatch::CommandPrefix(prefix) => {
                let prefix = command::trim(prefix);
                if prefix.is_empty() {
                    return Err("`command_prefix` is empty".to_owned());
                }
                // Such a prefix could never match, since prefix rules only
                // match simple commands; a deny rule like this would be a
                // silent no-op.
                if !command::is_simple(prefix) {
                    return Err(format!(
                        "`command_prefix` `{prefix}` contains a shell operator, so it could never match; \
                         use `command` for an exact compound command"
                    ));
                }
                None
            }
        };
        Ok(LoadedRule {
            rule,
            pattern,
            file,
        })
    }
}

/// A rule file as written on disk.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    #[serde(default)]
    rule: Vec<RawRule>,
}

/// One `[[rule]]` table.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    effect: Effect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

impl RawRule {
    /// The rule this table describes.
    fn into_rule(self) -> Result<Rule, String> {
        let tool = match self.tool {
            Some(name) => ToolMatch::Named(name),
            None => ToolMatch::Any,
        };
        let mut targets = Vec::new();
        if let Some(text) = self.command {
            targets.push(TargetMatch::Command(text));
        }
        if let Some(prefix) = self.command_prefix {
            targets.push(TargetMatch::CommandPrefix(prefix));
        }
        if let Some(glob) = self.path {
            targets.push(TargetMatch::Path(glob));
        }
        if targets.len() > 1 {
            return Err(
                "a rule may have at most one of `command`, `command_prefix` and `path`".to_owned(),
            );
        }
        Ok(Rule {
            effect: self.effect,
            tool,
            target: targets.pop().unwrap_or(TargetMatch::Any),
        })
    }

    /// The table that describes a rule.
    fn from_rule(rule: &Rule) -> RawRule {
        let mut raw = RawRule {
            effect: rule.effect,
            tool: match &rule.tool {
                ToolMatch::Any => None,
                ToolMatch::Named(name) => Some(name.clone()),
            },
            command: None,
            command_prefix: None,
            path: None,
        };
        match &rule.target {
            TargetMatch::Any => {}
            TargetMatch::Path(glob) => raw.path = Some(glob.clone()),
            TargetMatch::Command(text) => raw.command = Some(text.clone()),
            TargetMatch::CommandPrefix(prefix) => raw.command_prefix = Some(prefix.clone()),
        }
        raw
    }
}

/// Reads the text of a rule file; a missing file is an empty one.
pub(crate) fn read_text(path: &Path) -> Result<Option<String>, PermissionError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(PermissionError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Parses the text of a rule file. Every problem is an error naming the
/// file and, where it applies, the rule: a typo in a deny rule must never be
/// ignored.
pub(crate) fn parse(
    path: &Path,
    text: &str,
    project_root: &Path,
    home: Option<&Path>,
) -> Result<Vec<LoadedRule>, PermissionError> {
    let invalid = |message: String| PermissionError::InvalidFile {
        path: path.to_path_buf(),
        message,
    };
    // The TOML error names the line and column and, for unknown keys and
    // values, what was expected.
    let file: RuleFile = toml::from_str(text).map_err(|err| invalid(err.to_string()))?;
    file.rule
        .into_iter()
        .enumerate()
        .map(|(index, raw)| {
            let number = index + 1;
            let rule = raw
                .into_rule()
                .map_err(|message| invalid(format!("rule {number}: {message}")))?;
            LoadedRule::new(rule, Some(path.to_path_buf()), project_root, home)
                .map_err(|message| invalid(format!("rule {number}: {message}")))
        })
        .collect()
}

/// Reads and parses a rule file; a missing file has no rules.
pub(crate) fn load(
    path: &Path,
    project_root: &Path,
    home: Option<&Path>,
) -> Result<Vec<LoadedRule>, PermissionError> {
    match read_text(path)? {
        Some(text) => parse(path, &text, project_root, home),
        None => Ok(Vec::new()),
    }
}

/// The TOML text of one `[[rule]]` table, to append to a file.
pub(crate) fn to_toml(rule: &Rule) -> String {
    let file = RuleFile {
        rule: vec![RawRule::from_rule(rule)],
    };
    // A struct of strings always serialises.
    toml::to_string(&file).expect("a rule serialises to TOML")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_survive_a_round_trip_through_toml() {
        let rules = [
            Rule {
                effect: Effect::Allow,
                tool: ToolMatch::Named("shell".to_owned()),
                target: TargetMatch::Command("echo \"quoted\" 'and' \\ back".to_owned()),
            },
            Rule {
                effect: Effect::Deny,
                tool: ToolMatch::Any,
                target: TargetMatch::Path("C:\\x\\**".to_owned()),
            },
            Rule {
                effect: Effect::Ask,
                tool: ToolMatch::Any,
                target: TargetMatch::Any,
            },
        ];
        for rule in rules {
            let file: RuleFile = toml::from_str(&to_toml(&rule)).unwrap();
            let [raw] = <[RawRule; 1]>::try_from(file.rule).unwrap();
            assert_eq!(raw.into_rule().unwrap(), rule);
        }
    }
}

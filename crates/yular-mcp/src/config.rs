//! Which MCP servers to run, read from TOML.
//!
//! ```toml
//! [servers.docs]
//! command = "npx"
//! args = ["-y", "some-mcp-server"]
//! env = { API_TOKEN = "..." }   # optional, added to the server's environment
//! cwd = "tools/docs"            # optional; relative to the session's directory
//! enabled = true                # optional
//! startup_timeout_secs = 30     # optional
//! tool_timeout_secs = 120       # optional
//! ```
//!
//! A configuration mistake should cost at most the server it is in, never
//! yular itself or the other servers. So only a file that is not valid TOML
//! is an error; an unknown key is a warning, and a server with an invalid
//! name, a missing command or a value of the wrong type is skipped with a
//! warning.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use toml::{Table, Value};

/// How long a server may take, when the configuration does not say, from
/// being started to having listed its tools.
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one tool call may take when the configuration does not say.
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(120);

/// The largest timeout accepted, in seconds (one day). Larger values are
/// almost certainly mistakes, such as milliseconds written as seconds.
const MAX_TIMEOUT_SECS: i64 = 86_400;

/// The MCP servers to run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpConfig {
    /// The usable servers, sorted by name so tool names come out the same in
    /// every session.
    pub servers: Vec<ServerConfig>,
    /// What was wrong with the file but did not stop it from being used, for
    /// showing to the user.
    pub warnings: Vec<String>,
}

/// How to start one MCP server.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerConfig {
    /// The server's name: ASCII letters, digits, `_` and `-`. It becomes
    /// part of the names of the server's tools.
    pub name: String,
    /// The program to run. It is looked up on `PATH` when it is not a path;
    /// on Windows, `.cmd` and `.bat` scripts such as `npx` are found too.
    pub command: String,
    /// The program's arguments.
    pub args: Vec<String>,
    /// Variables added to the environment the server inherits from yular.
    pub env: BTreeMap<String, String>,
    /// The directory the server runs in. A relative path is taken relative
    /// to the session's working directory; without one, the server runs in
    /// the session's working directory.
    pub cwd: Option<PathBuf>,
    /// Whether to start the server at all.
    pub enabled: bool,
    /// How long the server may take from being started to having listed its
    /// tools.
    pub startup_timeout: Duration,
    /// How long one call of one of its tools may take.
    pub tool_timeout: Duration,
}

impl ServerConfig {
    /// A server with this name and command and every other setting at its
    /// default.
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            enabled: true,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            tool_timeout: DEFAULT_TOOL_TIMEOUT,
        }
    }
}

/// The configuration could not be read at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// The text is not valid TOML.
    #[error("the MCP configuration is not valid TOML: {0}")]
    Toml(String),
}

impl McpConfig {
    /// Reads a configuration from TOML text. See the module documentation
    /// for the format and for which mistakes are warnings.
    pub fn parse(text: &str) -> Result<McpConfig, ConfigError> {
        let table: Table =
            toml::from_str(text).map_err(|error| ConfigError::Toml(error.to_string()))?;
        let mut warnings = Vec::new();
        let mut servers = Vec::new();
        for (key, value) in table {
            if key != "servers" {
                warnings.push(format!("MCP configuration: unknown key `{key}` (ignored)."));
                continue;
            }
            let Value::Table(entries) = value else {
                warnings.push(
                    "MCP configuration: `servers` must be a table of servers, such as \
                     `[servers.docs]`; no server was started."
                        .to_string(),
                );
                continue;
            };
            for (name, entry) in entries {
                match parse_server(&name, entry, &mut warnings) {
                    Ok(server) => servers.push(server),
                    Err(reason) => warnings.push(format!(
                        "MCP configuration: server `{name}` was skipped: {reason}."
                    )),
                }
            }
        }
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(McpConfig { servers, warnings })
    }
}

/// Whether `name` is a valid server name: one or more ASCII letters, digits,
/// `_` or `-`. These are exactly the characters tool names may contain.
pub fn is_valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn parse_server(
    name: &str,
    entry: Value,
    warnings: &mut Vec<String>,
) -> Result<ServerConfig, String> {
    if !is_valid_server_name(name) {
        return Err("its name may contain only ASCII letters, digits, `_` and `-`".to_string());
    }
    let Value::Table(mut fields) = entry else {
        return Err("it must be a table with at least a `command`".to_string());
    };
    let command = match fields.remove("command") {
        Some(Value::String(command)) if !command.trim().is_empty() => command,
        Some(Value::String(_)) => return Err("`command` is empty".to_string()),
        Some(_) => return Err("`command` must be a string".to_string()),
        None => return Err("it has no `command`".to_string()),
    };
    let mut server = ServerConfig::new(name, command);
    for (key, value) in fields {
        match key.as_str() {
            "args" => {
                server.args = string_list(&value).ok_or("`args` must be a list of strings")?
            }
            "env" => server.env = string_table(&value).ok_or("`env` must be a table of strings")?,
            "cwd" => match value {
                Value::String(cwd) if !cwd.is_empty() => server.cwd = Some(PathBuf::from(cwd)),
                _ => return Err("`cwd` must be a non-empty string".to_string()),
            },
            "enabled" => match value {
                Value::Boolean(enabled) => server.enabled = enabled,
                _ => return Err("`enabled` must be true or false".to_string()),
            },
            "startup_timeout_secs" => server.startup_timeout = seconds(&key, &value)?,
            "tool_timeout_secs" => server.tool_timeout = seconds(&key, &value)?,
            _ => warnings.push(format!(
                "MCP configuration: server `{name}`: unknown key `{key}` (ignored)."
            )),
        }
    }
    Ok(server)
}

fn string_list(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}

fn string_table(value: &Value) -> Option<BTreeMap<String, String>> {
    value
        .as_table()?
        .iter()
        .map(|(key, item)| Some((key.clone(), item.as_str()?.to_string())))
        .collect()
}

fn seconds(key: &str, value: &Value) -> Result<Duration, String> {
    match value {
        Value::Integer(secs) if (1..=MAX_TIMEOUT_SECS).contains(secs) => {
            Ok(Duration::from_secs(secs.unsigned_abs()))
        }
        _ => Err(format!(
            "`{key}` must be a whole number of seconds from 1 to {MAX_TIMEOUT_SECS}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_server_entry_is_read() {
        let config = McpConfig::parse(
            r#"
            [servers.docs]
            command = "npx"
            args = ["-y", "some-mcp-server"]
            env = { API_TOKEN = "secret" }
            cwd = "tools"
            enabled = false
            startup_timeout_secs = 5
            tool_timeout_secs = 60
            "#,
        )
        .unwrap();
        assert!(config.warnings.is_empty(), "{:?}", config.warnings);
        let server = &config.servers[0];
        assert_eq!(server.name, "docs");
        assert_eq!(server.command, "npx");
        assert_eq!(server.args, ["-y", "some-mcp-server"]);
        assert_eq!(
            server.env.get("API_TOKEN").map(String::as_str),
            Some("secret")
        );
        assert_eq!(server.cwd, Some(PathBuf::from("tools")));
        assert!(!server.enabled);
        assert_eq!(server.startup_timeout, Duration::from_secs(5));
        assert_eq!(server.tool_timeout, Duration::from_secs(60));
    }

    #[test]
    fn omitted_settings_take_their_defaults() {
        let config = McpConfig::parse("[servers.a]\ncommand = \"srv\"\n").unwrap();
        assert_eq!(config.servers, [ServerConfig::new("a", "srv")]);
        assert!(config.servers[0].enabled);
        assert_eq!(config.servers[0].startup_timeout, DEFAULT_STARTUP_TIMEOUT);
        assert_eq!(config.servers[0].tool_timeout, DEFAULT_TOOL_TIMEOUT);
    }

    #[test]
    fn an_empty_file_has_no_servers_and_no_warnings() {
        assert_eq!(McpConfig::parse("").unwrap(), McpConfig::default());
    }

    #[test]
    fn unknown_keys_are_warnings_and_the_server_is_still_used() {
        let config =
            McpConfig::parse("colour = \"blue\"\n[servers.a]\ncommand = \"srv\"\ntimeout = 3\n")
                .unwrap();
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.warnings.len(), 2, "{:?}", config.warnings);
        assert!(config.warnings[0].contains("`colour`"));
        assert!(config.warnings[1].contains("server `a`"));
        assert!(config.warnings[1].contains("`timeout`"));
    }

    #[test]
    fn a_server_with_an_invalid_name_is_skipped_and_the_others_kept() {
        let config = McpConfig::parse(
            "[servers.\"my docs\"]\ncommand = \"a\"\n[servers.\"x.y\"]\ncommand = \"b\"\n\
             [servers.ok]\ncommand = \"c\"\n",
        )
        .unwrap();
        let names: Vec<&str> = config.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["ok"]);
        assert_eq!(config.warnings.len(), 2);
        assert!(config.warnings.iter().all(|w| w.contains("was skipped")));
        assert!(config.warnings[0].contains("ASCII letters"));
    }

    #[test]
    fn a_server_without_a_usable_command_is_skipped() {
        let config = McpConfig::parse(
            "[servers.none]\nargs = []\n[servers.empty]\ncommand = \" \"\n\
             [servers.number]\ncommand = 5\n[servers.flat]\n",
        )
        .unwrap();
        assert!(config.servers.is_empty());
        assert_eq!(config.warnings.len(), 4, "{:?}", config.warnings);
        assert!(
            config
                .warnings
                .iter()
                .all(|w| w.contains("`command`") || w.contains("table"))
        );
    }

    #[test]
    fn values_of_the_wrong_type_skip_the_server() {
        for (line, needle) in [
            ("args = \"-y\"", "`args`"),
            ("args = [1]", "`args`"),
            ("env = { A = 1 }", "`env`"),
            ("cwd = 3", "`cwd`"),
            ("enabled = \"yes\"", "`enabled`"),
            ("startup_timeout_secs = 0", "`startup_timeout_secs`"),
            ("tool_timeout_secs = -1", "`tool_timeout_secs`"),
            ("tool_timeout_secs = 1.5", "`tool_timeout_secs`"),
            ("tool_timeout_secs = 86401", "`tool_timeout_secs`"),
        ] {
            let text = format!("[servers.a]\ncommand = \"srv\"\n{line}\n");
            let config = McpConfig::parse(&text).unwrap();
            assert!(config.servers.is_empty(), "{line}");
            assert_eq!(config.warnings.len(), 1, "{line}");
            assert!(
                config.warnings[0].contains(needle),
                "{}",
                config.warnings[0]
            );
        }
    }

    #[test]
    fn a_disabled_server_is_kept_so_it_can_be_listed() {
        let config =
            McpConfig::parse("[servers.off]\ncommand = \"srv\"\nenabled = false\n").unwrap();
        assert_eq!(config.servers.len(), 1);
        assert!(!config.servers[0].enabled);
    }

    #[test]
    fn servers_are_sorted_by_name() {
        let config = McpConfig::parse(
            "[servers.zeta]\ncommand = \"z\"\n[servers.alpha]\ncommand = \"a\"\n\
             [servers.mid]\ncommand = \"m\"\n",
        )
        .unwrap();
        let names: Vec<&str> = config.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha", "mid", "zeta"]);
    }

    #[test]
    fn servers_of_the_wrong_shape_and_invalid_toml_are_reported() {
        let config = McpConfig::parse("servers = 3\n").unwrap();
        assert!(config.servers.is_empty());
        assert!(config.warnings[0].contains("`servers` must be a table"));
        assert!(matches!(
            McpConfig::parse("[servers.a\ncommand = "),
            Err(ConfigError::Toml(_))
        ));
    }

    #[test]
    fn server_names_follow_the_tool_name_alphabet() {
        for name in ["a", "A-b_9", "x-"] {
            assert!(is_valid_server_name(name), "{name}");
        }
        for name in ["", "a b", "a.b", "ünlü", "a/b", "a:b"] {
            assert!(!is_valid_server_name(name), "{name}");
        }
    }
}

//! Slash commands: the list, parsing and the menu's filtering.
//!
//! Input that starts with `/` followed by a command-like word (letters and
//! `-` only) is a command. Anything else that starts with `/`, such as a path
//! (`/usr/bin/env is missing`), is an ordinary message, so pasting a path
//! never fails as an unknown command.

use crate::host::AuthProvider;
use crate::i18n::{Language, Text};

/// One slash command as the menu and `/help` show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// The name, without the slash.
    pub name: &'static str,
    /// Other names that run the same command.
    pub aliases: &'static [&'static str],
    /// The arguments, as shown after the name (`[en|tr]`); empty if none.
    pub args: &'static str,
    /// What the command does.
    pub about: Text,
}

impl CommandSpec {
    /// The usage line: `/name args`.
    pub fn usage(&self) -> String {
        if self.args.is_empty() {
            format!("/{}", self.name)
        } else {
            format!("/{} {}", self.name, self.args)
        }
    }

    /// Whether `name` is this command's name or one of its aliases.
    pub fn is_named(&self, name: &str) -> bool {
        self.name == name || self.aliases.contains(&name)
    }
}

/// Every command, in the order the menu lists them.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "help",
        aliases: &[],
        args: "",
        about: Text::AboutHelp,
    },
    CommandSpec {
        name: "login",
        aliases: &[],
        args: "[anthropic|openai]",
        about: Text::AboutLogin,
    },
    CommandSpec {
        name: "logout",
        aliases: &[],
        args: "[anthropic|openai] [--forget]",
        about: Text::AboutLogout,
    },
    CommandSpec {
        name: "status",
        aliases: &[],
        args: "",
        about: Text::AboutStatus,
    },
    CommandSpec {
        name: "mcp",
        aliases: &[],
        args: "",
        about: Text::AboutMcp,
    },
    CommandSpec {
        name: "model",
        aliases: &[],
        args: "[id]",
        about: Text::AboutModel,
    },
    CommandSpec {
        name: "provider",
        aliases: &[],
        args: "<anthropic|openai> [model]",
        about: Text::AboutProvider,
    },
    CommandSpec {
        name: "resume",
        aliases: &["sessions"],
        args: "[id]",
        about: Text::AboutResume,
    },
    CommandSpec {
        name: "compact",
        aliases: &[],
        args: "",
        about: Text::AboutCompact,
    },
    CommandSpec {
        name: "new",
        aliases: &["clear"],
        args: "",
        about: Text::AboutNew,
    },
    CommandSpec {
        name: "language",
        aliases: &["lang"],
        args: "[en|tr]",
        about: Text::AboutLanguage,
    },
    CommandSpec {
        name: "exit",
        aliases: &["quit"],
        args: "",
        about: Text::AboutExit,
    },
];

/// A parsed slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    /// `/help`.
    Help,
    /// `/login [provider]`; without one, a picker asks.
    Login(Option<AuthProvider>),
    /// `/logout [provider] [--forget]`; without a provider, a picker asks.
    Logout {
        /// Which provider.
        provider: Option<AuthProvider>,
        /// `--forget` was given.
        forget: bool,
    },
    /// `/status`.
    Status,
    /// `/mcp`.
    Mcp,
    /// `/model [id]`; without an id, shows the current model.
    Model(Option<String>),
    /// `/provider <provider> [model]`.
    Provider {
        /// The provider to switch to.
        provider: AuthProvider,
        /// The model to use with it, if not its default.
        model: Option<String>,
    },
    /// `/resume [id]`; without an id, the session picker.
    Resume(Option<String>),
    /// `/compact`: summarise the older part of the conversation.
    Compact,
    /// `/new`.
    New,
    /// `/language [code]`; without one, a picker.
    Language(Option<Language>),
    /// `/exit`.
    Exit,
}

/// Why a slash command could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashError {
    /// No command has this name.
    Unknown(String),
    /// The command does not take this argument.
    BadArgument {
        /// The command.
        command: &'static CommandSpec,
        /// The argument.
        argument: String,
    },
    /// The command needs an argument that is missing.
    MissingArgument(&'static CommandSpec),
}

/// The command with this name or alias.
pub fn find(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.is_named(name))
}

/// The command word of `text` if it is a slash command: `/name args` gives
/// `name`. `None` for ordinary messages, including ones that start with a
/// path.
pub fn command_word(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('/')?;
    let word = rest.split(char::is_whitespace).next().unwrap_or_default();
    let command_like = word.chars().all(|c| c.is_ascii_alphabetic() || c == '-');
    command_like.then_some(word)
}

/// Parses `text` as a slash command. `None` if it is an ordinary message.
pub fn parse(text: &str) -> Option<Result<SlashCommand, SlashError>> {
    let text = text.trim();
    let word = command_word(text)?;
    let Some(spec) = find(word) else {
        return Some(Err(SlashError::Unknown(word.to_owned())));
    };
    let args: Vec<&str> = text[1 + word.len()..].split_whitespace().collect();
    Some(parse_args(spec, &args))
}

fn parse_args(spec: &'static CommandSpec, args: &[&str]) -> Result<SlashCommand, SlashError> {
    let bad = |argument: &str| SlashError::BadArgument {
        command: spec,
        argument: argument.to_owned(),
    };
    let provider = |argument: &str| AuthProvider::parse(argument).ok_or_else(|| bad(argument));
    let none = |command: SlashCommand| match args.first() {
        Some(extra) => Err(bad(extra)),
        None => Ok(command),
    };
    match spec.name {
        "help" => none(SlashCommand::Help),
        "status" => none(SlashCommand::Status),
        "mcp" => none(SlashCommand::Mcp),
        "compact" => none(SlashCommand::Compact),
        "new" => none(SlashCommand::New),
        "exit" => none(SlashCommand::Exit),
        "login" => match args {
            [] => Ok(SlashCommand::Login(None)),
            [name] => Ok(SlashCommand::Login(Some(provider(name)?))),
            [_, extra, ..] => Err(bad(extra)),
        },
        "logout" => {
            let mut chosen = None;
            let mut forget = false;
            for argument in args {
                if *argument == "--forget" && !forget {
                    forget = true;
                } else if chosen.is_none() && !argument.starts_with('-') {
                    chosen = Some(provider(argument)?);
                } else {
                    return Err(bad(argument));
                }
            }
            Ok(SlashCommand::Logout {
                provider: chosen,
                forget,
            })
        }
        "model" => match args {
            [] => Ok(SlashCommand::Model(None)),
            [model] => Ok(SlashCommand::Model(Some((*model).to_owned()))),
            [_, extra, ..] => Err(bad(extra)),
        },
        "provider" => match args {
            [] => Err(SlashError::MissingArgument(spec)),
            [name] => Ok(SlashCommand::Provider {
                provider: provider(name)?,
                model: None,
            }),
            [name, model] => Ok(SlashCommand::Provider {
                provider: provider(name)?,
                model: Some((*model).to_owned()),
            }),
            [_, _, extra, ..] => Err(bad(extra)),
        },
        "resume" => match args {
            [] => Ok(SlashCommand::Resume(None)),
            [id] => Ok(SlashCommand::Resume(Some((*id).to_owned()))),
            [_, extra, ..] => Err(bad(extra)),
        },
        "language" => match args {
            [] => Ok(SlashCommand::Language(None)),
            [code] => Language::from_code(code)
                .map(|language| SlashCommand::Language(Some(language)))
                .ok_or_else(|| bad(code)),
            [_, extra, ..] => Err(bad(extra)),
        },
        _ => Err(SlashError::Unknown(spec.name.to_owned())),
    }
}

/// The commands the menu offers for what has been typed after the slash:
/// those whose name starts with it, then those with an alias that does, each
/// once, in the order of [`COMMANDS`]. An empty prefix offers every command.
pub fn matching(prefix: &str) -> Vec<&'static CommandSpec> {
    let prefix = prefix.to_ascii_lowercase();
    let by_name = COMMANDS
        .iter()
        .filter(|spec| spec.name.starts_with(&prefix));
    let by_alias = COMMANDS.iter().filter(|spec| {
        !spec.name.starts_with(&prefix) && spec.aliases.iter().any(|a| a.starts_with(&prefix))
    });
    by_name.chain(by_alias).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> SlashCommand {
        match parse(text) {
            Some(Ok(command)) => command,
            other => panic!("{text:?} gave {other:?}"),
        }
    }

    #[test]
    fn every_command_parses_without_arguments_or_says_what_is_missing() {
        for spec in COMMANDS {
            let result = parse(&format!("/{}", spec.name));
            match spec.name {
                "provider" => assert_eq!(result, Some(Err(SlashError::MissingArgument(spec)))),
                _ => assert!(matches!(result, Some(Ok(_))), "{}", spec.name),
            }
        }
    }

    #[test]
    fn aliases_run_the_same_command() {
        assert_eq!(parsed("/sessions"), SlashCommand::Resume(None));
        assert_eq!(parsed("/clear"), SlashCommand::New);
        assert_eq!(
            parsed("/lang tr"),
            SlashCommand::Language(Some(Language::Tr))
        );
        assert_eq!(parsed("/quit"), SlashCommand::Exit);
    }

    #[test]
    fn arguments_are_parsed() {
        assert_eq!(
            parsed("/login openai"),
            SlashCommand::Login(Some(AuthProvider::OpenAi))
        );
        assert_eq!(
            parsed("/logout --forget anthropic"),
            SlashCommand::Logout {
                provider: Some(AuthProvider::Anthropic),
                forget: true
            }
        );
        assert_eq!(
            parsed("  /provider openai gpt-x  "),
            SlashCommand::Provider {
                provider: AuthProvider::OpenAi,
                model: Some("gpt-x".into())
            }
        );
        assert_eq!(
            parsed("/model m-1"),
            SlashCommand::Model(Some("m-1".into()))
        );
        assert_eq!(
            parsed("/resume ab12"),
            SlashCommand::Resume(Some("ab12".into()))
        );
        assert_eq!(parsed("/compact"), SlashCommand::Compact);
        assert!(matches!(
            parse("/compact now"),
            Some(Err(SlashError::BadArgument { .. }))
        ));
    }

    #[test]
    fn wrong_arguments_are_reported() {
        assert!(matches!(
            parse("/login gemini"),
            Some(Err(SlashError::BadArgument { argument, .. })) if argument == "gemini"
        ));
        assert!(matches!(
            parse("/help me"),
            Some(Err(SlashError::BadArgument { .. }))
        ));
        assert!(matches!(
            parse("/language de"),
            Some(Err(SlashError::BadArgument { .. }))
        ));
        assert!(matches!(
            parse("/logout --forget --forget"),
            Some(Err(SlashError::BadArgument { .. }))
        ));
    }

    #[test]
    fn unknown_commands_are_errors_but_paths_are_messages() {
        assert_eq!(
            parse("/frobnicate now"),
            Some(Err(SlashError::Unknown("frobnicate".into())))
        );
        assert_eq!(parse("/usr/bin/env is missing"), None);
        assert_eq!(parse("hello /help"), None);
        assert_eq!(parse("/"), Some(Err(SlashError::Unknown(String::new()))));
    }

    #[test]
    fn the_menu_filters_by_name_then_alias() {
        let names =
            |prefix: &str| -> Vec<&str> { matching(prefix).iter().map(|spec| spec.name).collect() };
        assert_eq!(names("").len(), COMMANDS.len());
        assert_eq!(names("lo"), ["login", "logout"]);
        assert_eq!(names("s"), ["status", "resume"]);
        assert_eq!(names("cl"), ["new"]);
        assert_eq!(names("m"), ["mcp", "model"]);
        assert_eq!(names("co"), ["compact"]);
        assert!(names("zzz").is_empty());
    }
}

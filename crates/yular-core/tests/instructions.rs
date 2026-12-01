//! Standing instructions are bounded content and frozen when a session starts.

mod common;

use common::*;
use yular_core::{OpenMode, start_session};

#[tokio::test]
async fn precedence_and_order_cover_every_agents_claude_combination() {
    for user in ["none", "agents", "claude", "both"] {
        for root in ["none", "agents", "claude", "both"] {
            for nested in ["none", "agents", "claude", "both"] {
                let f = Fixture::new(vec![text("ok")]);
                let sub = f.cwd.join("sub");
                std::fs::create_dir(&sub).unwrap();
                for (dir, which, prefix) in [
                    (&f.dirs.config_dir, user, "USER"),
                    (&f.cwd, root, "ROOT"),
                    (&sub, nested, "SUB"),
                ] {
                    if which == "agents" || which == "both" {
                        std::fs::write(dir.join("AGENTS.md"), format!("{prefix}_AGENTS")).unwrap();
                    }
                    if which == "claude" || which == "both" {
                        std::fs::write(dir.join("CLAUDE.md"), format!("{prefix}_CLAUDE")).unwrap();
                    }
                }
                let mut setup = f.setup(OpenMode::New);
                setup.cwd = sub.clone();
                let h = start_session(setup).await.unwrap();
                let mut rx = h.subscribe();
                send(&h, "go");
                finish(&mut rx).await;
                assert_eq!(h.info().project_root, f.cwd);
                let requests = f.provider.requests.lock().unwrap().clone();
                let prompt = requests[0].system.as_ref().unwrap();
                let mut previous = 0;
                let mut count = 0;
                for (which, prefix, is_user) in [
                    (user, "USER", true),
                    (root, "ROOT", false),
                    (nested, "SUB", false),
                ] {
                    let agents = which == "agents" || which == "both";
                    let claude = which == "claude" && !is_user;
                    assert_eq!(prompt.contains(&format!("{prefix}_AGENTS")), agents);
                    assert_eq!(prompt.contains(&format!("{prefix}_CLAUDE")), claude);
                    if agents || claude {
                        let marker =
                            format!("{prefix}_{}", if agents { "AGENTS" } else { "CLAUDE" });
                        let position = prompt.find(&marker).unwrap();
                        assert!(position > previous);
                        previous = position;
                        count += 1;
                    }
                }
                assert_eq!(h.info().instruction_files.len(), count);
                if count > 0 {
                    assert!(prompt.contains("not permission authority"));
                }
                drop(requests);
                close(&h, &mut rx).await;
            }
        }
    }
}

#[tokio::test]
async fn no_git_uses_cwd_and_git_files_are_project_roots() {
    for git_file in [false, true] {
        let f = Fixture::new(vec![]);
        std::fs::remove_dir(f.cwd.join(".git")).unwrap();
        if git_file {
            std::fs::write(f.cwd.join(".git"), "gitdir: elsewhere").unwrap();
        }
        std::fs::write(f.cwd.join("AGENTS.md"), "root").unwrap();
        let sub = f.cwd.join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("AGENTS.md"), "sub").unwrap();
        let mut setup = f.setup(OpenMode::New);
        setup.cwd = sub.clone();
        let h = start_session(setup).await.unwrap();
        let mut rx = h.subscribe();
        assert_eq!(
            h.info().project_root,
            if git_file { f.cwd.clone() } else { sub }
        );
        assert_eq!(
            h.info().instruction_files.len(),
            if git_file { 2 } else { 1 }
        );
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn oversized_and_invalid_utf8_files_warn_and_the_section_stays_bounded() {
    let f = Fixture::new(vec![text("ok")]);
    std::fs::write(f.dirs.config_dir.join("AGENTS.md"), vec![0xff, 0xfe]).unwrap();
    let mut cwd = f.cwd.clone();
    for _ in 0..6 {
        std::fs::write(cwd.join("AGENTS.md"), "x".repeat(70 * 1024)).unwrap();
        cwd = cwd.join("sub");
        std::fs::create_dir(&cwd).unwrap();
    }
    let mut setup = f.setup(OpenMode::New);
    setup.cwd = cwd;
    let h = start_session(setup).await.unwrap();
    let mut rx = h.subscribe();
    assert!(
        h.info()
            .warnings
            .iter()
            .any(|warning| warning.contains("UTF-8"))
    );
    assert!(
        h.info()
            .warnings
            .iter()
            .any(|warning| warning.contains("64 KiB"))
    );
    assert!(
        h.info()
            .warnings
            .iter()
            .any(|warning| warning.contains("256 KiB"))
    );
    send(&h, "go");
    finish(&mut rx).await;
    let requests = f.provider.requests.lock().unwrap().clone();
    let prompt = requests[0].system.as_ref().unwrap();
    let section = &prompt[prompt.find("--- Project instruction content").unwrap()..];
    assert!(section.len() <= 256 * 1024);
    assert!(section.contains("[File truncated at 64 KiB.]"));
    drop(requests);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn multibyte_text_cut_at_the_byte_limit_is_still_loaded() {
    let f = Fixture::new(vec![text("ok")]);
    let body = format!("{}éafter", "x".repeat(64 * 1024 - 1));
    std::fs::write(f.cwd.join("AGENTS.md"), body).unwrap();
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    assert_eq!(h.info().instruction_files.len(), 1);
    assert!(
        !h.info()
            .warnings
            .iter()
            .any(|warning| warning.contains("UTF-8"))
    );
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn invalid_utf8_after_the_file_limit_still_skips_the_whole_file() {
    let f = Fixture::new(vec![]);
    let mut bytes = vec![b'x'; 70 * 1024];
    bytes.push(0xff);
    std::fs::write(f.cwd.join("AGENTS.md"), bytes).unwrap();
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    assert!(h.info().instruction_files.is_empty());
    assert!(
        h.info()
            .warnings
            .iter()
            .any(|warning| warning.contains("UTF-8"))
    );
    close(&h, &mut rx).await;
}

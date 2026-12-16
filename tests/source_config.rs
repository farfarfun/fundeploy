#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn private_mirror_is_not_logged_or_exported_to_shell() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let profile = root.join("profile");
    fs::write(&profile, "# >>> fundeploy brew mirror >>>\nexport HOMEBREW_PIP_INDEX_URL=\"old\"\n# <<< fundeploy brew mirror <<<\n").unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_fundeploy"))
            .args(["source", "pip"])
            .args(args)
            .env_clear()
            .env("HOME", root)
            .env("FUNDEPLOY_SOURCES_FILE", root.join("sources.toml"))
            .env("FUNDEPLOY_PIP_CONFIG", root.join("pip.conf"))
            .env("FUNDEPLOY_SHELL_PROFILE", &profile)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
        assert!(!text.contains("fake-secret"));
        text
    };
    run(&[
        "add",
        "corp",
        "https://user:fake-secret@corp.example/simple/",
    ]);
    run(&["use", "corp"]);
    run(&["status"]);
    run(&["list"]);
    assert!(!fs::read_to_string(&profile)
        .unwrap()
        .contains("HOMEBREW_PIP_INDEX_URL"));
    for name in ["pip.conf", "uv.toml", "sources.toml"] {
        let path = root.join(name);
        assert!(fs::read_to_string(&path).unwrap().contains("fake-secret"));
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    fs::write(root.join("uv.toml"), "index-url = 'https://corp.example/'").unwrap();
    let output = run(&["use", "tuna"]);
    assert!(output.contains("跳过同步"));
    assert!(!output.contains("已同步写入"));
}

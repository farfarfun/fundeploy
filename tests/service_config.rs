#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const SECRET: &str = "do-not-print-this-secret";

fn service(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fundeploy"));
    cmd.env_clear()
        .env("HOME", home)
        .current_dir(home)
        .arg("service")
        .args(args);
    cmd
}

fn run(cmd: &mut Command, ok: bool) -> String {
    let out = cmd.output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
    assert!(!text.contains(SECRET));
    assert_eq!(out.status.success(), ok, "{text}");
    text
}

#[test]
fn all_services_offer_read_only_preview_with_absolute_paths() {
    let dir = tempfile::tempdir().unwrap();
    for name in fundeploy::service::registry::names() {
        let text = run(&mut service(dir.path(), &[&name, "config", "--show"]), true);
        assert!(
            text.starts_with(&format!("配置文件 {}/", dir.path().display())),
            "{name}: {text}"
        );
        assert!(text.contains("当前配置"), "{name}: {text}");
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn saved_values_are_used_by_new_processes_and_secrets_stay_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let mut cmd = service(
        home,
        &[
            "code-server",
            "config",
            "--set",
            "CODE_SERVER_PORT=17081",
            "--from-env",
            "PASSWORD",
        ],
    );
    run(cmd.env("PASSWORD", SECRET), true);
    let file = home.join(".farfarfun/fundeploy/services/code-server.ini");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let before = fs::read_to_string(&file).unwrap();
    assert!(before.contains(SECRET));
    let preview = run(
        &mut service(home, &["code-server", "config", "--show"]),
        true,
    );
    assert!(preview.contains("17081") && preview.contains("******"));
    assert!(run(&mut service(home, &[]), true)
        .lines()
        .any(|l| l.contains("code-server") && l.contains("17081")));
    run(
        &mut service(
            home,
            &["code-server", "config", "--set", "CODE_SERVER_PORT=0"],
        ),
        false,
    );
    run(
        &mut service(
            home,
            &[
                "code-server",
                "config",
                "--set",
                "PASSWORD=do-not-print-this-secret",
            ],
        ),
        false,
    );
    run(
        service(home, &["code-server", "config", "--from-env", "PASSWORD"])
            .env("PASSWORD", format!(" {SECRET} ")),
        false,
    );
    assert_eq!(fs::read_to_string(file).unwrap(), before);
}

#[test]
fn native_formats_keep_unknown_settings_and_mask_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for (name, path, raw, edit) in [
        (
            "funmill",
            ".farfarfun/funmill/api/api.env",
            format!("FUNMILL_API_KEY={SECRET}\nOTHER=keep\n"),
            "FUNMILL_BACKEND=none",
        ),
        (
            "sub2api",
            "opt/sub2api/data/sub2api.env",
            format!("DATABASE_PASSWORD={SECRET}\nOTHER=keep\n"),
            "SERVER_PORT=18702",
        ),
        (
            "new-api",
            "opt/new-api/data/.env",
            format!("SQL_DSN={SECRET}\nOTHER=keep\n"),
            "PORT=18701",
        ),
        (
            "funread",
            ".farfarfun/funread/config.toml",
            format!("[auth]\npassword='{SECRET}'\nother='keep'\n"),
            "auth.reader_public=true",
        ),
        (
            "paperclip",
            ".paperclip/instances/default/config.json",
            format!(r#"{{"database":{{"connectionString":"{SECRET}"}},"other":"keep"}}"#),
            "server.port=18804",
        ),
        (
            "courseware",
            ".farfarfun/courseware/backend/config.json",
            format!(
                r#"{{"CW_DATABASE_URL":"postgresql://user:{SECRET}@localhost/demo","other":"keep"}}"#
            ),
            "COURSEWARE_FRONTEND_PORT=18817",
        ),
    ] {
        let file = home.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, raw).unwrap();
        let text = run(&mut service(home, &[name, "config", "--set", edit]), true);
        assert!(text.contains("******") && text.contains(path), "{name}");
        let result = fs::read_to_string(&file).unwrap();
        assert!(result.contains(SECRET) && result.contains("keep"));
        let preview = run(&mut service(home, &[name, "config", "--show"]), true);
        assert!(preview.contains(edit.split_once('=').unwrap().1));
    }
}

#[test]
fn role_previews_mask_previous_credentials_and_show_existing_settings() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    run(
        service(home, &["hapi", "master", "config", "--port", "18819"])
            .env("HAPI_MASTER_TOKEN", SECRET),
        true,
    );
    run(
        service(
            home,
            &[
                "frp",
                "client",
                "config",
                "--name",
                "demo",
                "--local-port",
                "8817",
                "--remote-port",
                "18817",
            ],
        )
        .env("FRP_TOKEN", SECRET),
        true,
    );
    for (name, path, value) in [
        ("hapi", "master/state/settings.json", "18819"),
        ("frp", "frpc/data/frpc.toml", "8817 → 18817"),
    ] {
        let text = run(&mut service(home, &[name, "config", "--show"]), true);
        assert!(
            text.contains(path) && text.contains(value) && text.contains("******"),
            "{text}"
        );
    }
}

#[test]
fn legacy_addresses_and_unlisted_fields_never_echo_credentials() {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join(".farfarfun/hapi/master/profile.json");
    fs::create_dir_all(profile.parent().unwrap()).unwrap();
    fs::write(
        &profile,
        format!(
            r#"{{"port":18000,"url":"https://user:{SECRET}@example.org","custom":"{SECRET}"}}"#
        ),
    )
    .unwrap();
    let text = run(
        &mut service(home.path(), &["hapi", "master", "config", "--show"]),
        true,
    );
    assert!(text.contains("18000") && text.contains("已隐藏"));
    run(
        &mut service(
            home.path(),
            &[
                "hapi",
                "master",
                "config",
                "--url",
                "https://hub.example.org",
            ],
        ),
        true,
    );
    let doc: serde_json::Value = serde_json::from_slice(&fs::read(profile).unwrap()).unwrap();
    assert_eq!(doc["custom"], SECRET);
    let legacy = home.path().join(".config/code-server/config.yaml");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::write(
        &legacy,
        format!("bind-addr: 127.0.0.1:9001\npassword: {SECRET}\nother: {SECRET}\n"),
    )
    .unwrap();
    let text = run(
        &mut service(home.path(), &["code-server", "config", "--show"]),
        true,
    );
    assert!(
        text.contains("127.0.0.1:9001")
            && text.contains("password: ******")
            && text.contains(legacy.to_str().unwrap())
    );
}

#[test]
fn invalid_configs_do_not_leak_secrets_or_get_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for (path, raw, args) in [
        (
            ".farfarfun/hapi/master/profile.json",
            format!(r#"{{"port":"{SECRET}"}}"#),
            vec!["hapi", "master", "config", "--port", "18819"],
        ),
        (
            ".farfarfun/funread/config.toml",
            format!("password='{SECRET}' ["),
            vec!["funread", "config", "--set", "auth.reader_public=true"],
        ),
        (
            ".farfarfun/courseware/backend/config.json",
            format!("{{{SECRET}"),
            vec![
                "courseware",
                "config",
                "--set",
                "COURSEWARE_FRONTEND_PORT=18817",
            ],
        ),
    ] {
        let file = home.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, &raw).unwrap();
        let text = run(&mut service(home, &args), false);
        assert!(text.contains(file.to_str().unwrap()));
        assert_eq!(fs::read_to_string(file).unwrap(), raw);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn funclash_explicit_ports_override_saved_values() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    run(
        &mut service(
            home,
            &["funclash", "config", "--set", "FUNCLASH_PANEL_PORT=18818"],
        ),
        true,
    );
    let mut list = service(home, &[]);
    for (key, value) in [("FUNCLASH_PORT", "18819"), ("FUNCLASH_PANEL_PORT", "18820")] {
        let output = run(list.env(key, value), true);
        assert!(output
            .lines()
            .any(|l| l.contains("funclash") && l.contains(value)));
    }
}

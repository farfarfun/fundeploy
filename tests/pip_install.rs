#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use fundeploy::common::pip::{Mode, PipPkg};

fn make_executable(path: &std::path::Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn install_uses_uv_pip() {
    // 子进程独占 PATH，避免影响并行测试或调用真实包管理器。
    if let Ok(case) = std::env::var("FUNDEPLOY_TEST_PIP_CASE") {
        let pkg = PipPkg::new("demo-api", "demo-api");
        let version = (case == "pinned").then_some("v1.2.3");
        let result = pkg.install(version);
        if case == "failure" {
            assert!(result.is_err());
        } else {
            result.unwrap();
        }
        if case == "new" {
            assert_eq!(pkg.mode(), Mode::Pip);
        } else if case == "existing" {
            assert_eq!(pkg.mode(), Mode::Pip);
            assert_eq!(pkg.managed_version().as_deref(), Some("3.0.0"));
            let warning = pkg.shadow_warning().unwrap();
            assert!(warning.contains("2.0.0") && warning.contains("3.0.0"));
        }
        return;
    }

    for case in ["new", "existing", "pinned", "failure"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let uv = dir.path().join("uv");
        make_executable(
            &uv,
            r#"#!/bin/sh
if [ "$1 $2" = 'tool list' ]; then
    [ "$FUNDEPLOY_TEST_PIP_CASE" != new ] || exit 0
    printf 'demo-api v2.0.0\n- demo-api\n'
    exit 0
fi
printf '%s\n' "$@" >> "$FUNDEPLOY_TEST_PIP_LOG"
[ "$1 $2" = 'pip install' ] || exit 90
[ "$FUNDEPLOY_TEST_PIP_CASE" != failure ] || exit 1
"#,
        );
        let python = dir.path().join("old-tool/bin/python");
        if case != "new" {
            make_executable(&python, "#!/bin/sh\nprintf '3.0.0\\n'\n");
            let cli = dir.path().join("demo-api");
            make_executable(&cli, &format!("#!{}\n", python.display()));
        }

        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "install_uses_uv_pip", "--nocapture"])
            .env("PATH", dir.path())
            .env_remove("VIRTUAL_ENV")
            .env("FUNDEPLOY_TEST_PIP_CASE", case)
            .env("FUNDEPLOY_TEST_PIP_LOG", &log)
            .output()
            .unwrap();
        assert!(output.status.success(), "{case}: {output:?}");

        let mut expected = if case == "pinned" {
            "pip\ninstall\ndemo-api==1.2.3\n".to_string()
        } else {
            "pip\ninstall\ndemo-api\n".to_string()
        };
        if case != "new" {
            expected.push_str(&format!("--python\n{}\n", python.display()));
        }
        if case != "pinned" {
            expected.push_str("-U\n");
        }
        assert_eq!(std::fs::read_to_string(log).unwrap(), expected, "{case}");
    }
}

#[test]
fn install_auto_discovers_venv_python_on_path() {
    if std::env::var_os("FUNDEPLOY_TEST_PIP_AUTO_VENV").is_some() {
        let pkg = PipPkg::new("demo-api", "demo-api");
        pkg.install(None).unwrap();
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let tools_bin = dir.path().join("tools");
    let venv_root = dir.path().join("py312");
    let venv_bin = venv_root.join("bin");
    let venv_python = venv_bin.join("python3");

    make_executable(
        &tools_bin.join("uv"),
        r#"#!/bin/sh
printf '%s\n' "$@" >> "$FUNDEPLOY_TEST_PIP_LOG"
[ "$1 $2" = 'pip install' ] || exit 90
"#,
    );
    make_executable(&venv_python, "#!/bin/sh\nexit 0\n");
    std::fs::write(venv_root.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();

    let path = format!("{}:{}", tools_bin.display(), venv_bin.display());
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "install_auto_discovers_venv_python_on_path",
            "--nocapture",
        ])
        .env("PATH", path)
        .env_remove("VIRTUAL_ENV")
        .env("FUNDEPLOY_TEST_PIP_AUTO_VENV", "1")
        .env("FUNDEPLOY_TEST_PIP_LOG", &log)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let expected = format!(
        "pip\ninstall\ndemo-api\n--python\n{}\n-U\n",
        venv_python.display()
    );
    assert_eq!(std::fs::read_to_string(log).unwrap(), expected);
}

#[test]
fn uv_tool_install_and_multi_copy_shadow_warning() {
    if let Ok(case) = std::env::var("FUNDEPLOY_TEST_UV_TOOL_CASE") {
        let pkg = PipPkg::new("demo-api", "demo-api");
        assert_eq!(pkg.mode(), Mode::UvTool);
        let version = (case == "pinned").then_some("1.0.0");
        pkg.install(version).unwrap();
        let warning = pkg.shadow_warning().expect("应检出多份 PATH 副本遮挡");
        assert!(warning.contains("1.2.7"), "实际: {warning}");
        assert!(warning.contains("1.1.127"), "实际: {warning}");
        assert!(
            warning.contains("uv tool uninstall demo-api"),
            "实际: {warning}"
        );
        return;
    }

    for case in ["upgrade", "pinned"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let local_bin = dir.path().join("local/bin");
        let tool_root = dir.path().join("uv/tools/demo-api");
        let tool_py = tool_root.join("bin/python3");
        let venv_root = dir.path().join("py312");
        let venv_bin = venv_root.join("bin");
        let venv_py = venv_bin.join("python");

        make_executable(
            &local_bin.join("uv"),
            r#"#!/bin/sh
printf '%s\n' "$@" >> "$FUNDEPLOY_TEST_PIP_LOG"
[ "$1 $2" = 'tool install' ] || exit 90
"#,
        );
        make_executable(&tool_py, "#!/bin/sh\nprintf '1.2.7\\n'\n");
        std::fs::write(tool_root.join("uv-receipt.toml"), "[tool]\n").unwrap();
        make_executable(
            &local_bin.join("demo-api"),
            &format!("#!{}\n", tool_py.display()),
        );

        make_executable(&venv_py, "#!/bin/sh\nprintf '1.1.127\\n'\n");
        std::fs::write(venv_root.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        make_executable(
            &venv_bin.join("demo-api"),
            &format!("#!{}\n", venv_py.display()),
        );

        let path = format!("{}:{}", local_bin.display(), venv_bin.display());
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "uv_tool_install_and_multi_copy_shadow_warning",
                "--nocapture",
            ])
            .env("PATH", path)
            .env_remove("VIRTUAL_ENV")
            .env("FUNDEPLOY_TEST_UV_TOOL_CASE", case)
            .env("FUNDEPLOY_TEST_PIP_LOG", &log)
            .output()
            .unwrap();
        assert!(output.status.success(), "{case}: {output:?}");

        let expected = if case == "pinned" {
            "tool\ninstall\n--force\ndemo-api==1.0.0\n"
        } else {
            "tool\ninstall\n--upgrade\ndemo-api\n"
        };
        assert_eq!(std::fs::read_to_string(log).unwrap(), expected, "{case}");
    }
}

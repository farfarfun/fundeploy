#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn harmony_installs_only_after_a_successful_download_on_one_device() {
    let dir = tempfile::tempdir().unwrap();
    let tool = |name: &str, script: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    tool(
        "hdc",
        r#"
if [ "$*" = "list targets" ]; then printf '%b\n' "$DEVICES"; exit; fi
test "$1 $2 $3 $4" = "-t phone install -r"
test -f "$5"
echo "$5" > installed
echo "$RESULT"
"#,
    );
    tool(
        "funget",
        r#"
test "$1 $2 $3" = "download --auto -o"
shift 3
dest=$1
shift
echo "$*" > request
echo data > "$dest"
exit "$CODE"
"#,
    );
    let run = |source: &str, devices: &str, code: &str, result: &str| {
        Command::new(env!("CARGO_BIN_EXE_fundeploy"))
            .args(["harmony", "install", source])
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .env("DEVICES", devices)
            .env("CODE", code)
            .env("RESULT", result)
            .output()
            .unwrap()
            .status
            .success()
    };
    let ok = "install bundle successfully.";
    let installed = dir.path().join("installed");
    let request = dir.path().join("request");
    assert!(!run("funclash", "[Empty]", "0", ok));
    assert!(!run("funclash", "phone\\nother", "0", ok));
    assert!(!request.exists());
    assert!(!run("funclash", "phone", "1", ok));
    assert!(!installed.exists());
    assert!(run("funclash", "phone", "0", ok));
    assert_eq!(
        std::fs::read_to_string(&request).unwrap().trim(),
        "--github farfarfun/funclash FunClash-{version}-harmony-panel-signed.hap"
    );
    assert!(!std::path::Path::new(std::fs::read_to_string(&installed).unwrap().trim()).exists());
    let url = "https://example.org/app.hap?a=1&b=2";
    assert!(run(url, "phone", "0", ok));
    std::fs::write(dir.path().join("my app.hap"), "local").unwrap();
    assert!(run("my app.hap", "phone", "1", ok));
    assert_eq!(std::fs::read_to_string(request).unwrap().trim(), url);
    assert!(!run("my app.hap", "phone", "0", "install failed"));
}

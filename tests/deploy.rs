//! `scripts/deploy.sh` with a stub build, a stub `terraform` that records what
//! `apply` gets, and a stub `curl`.

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const API_URL_OUTPUT: &str = "echo -n https://abc.execute-api.eu-west-1.amazonaws.com/v1/";

/// What the script passed to `terraform apply`.
struct Apply {
    /// `TF_VAR_allowed_hosts`; `None` when unset.
    allowed_hosts: Option<String>,
    args: String,
}

fn write_script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Run the script where `terraform output` behaves as the shell code `output`.
fn deploy(output: &str, allowed_hosts: Option<&str>) -> Apply {
    let root = tempfile::tempdir().unwrap();
    let file = |name: &str| root.path().join(name);
    let script = file("scripts/deploy.sh");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/deploy.sh");
    write_script(&file("scripts/build.sh"), "");
    fs::copy(source, &script).unwrap();
    write_script(&file("bin/curl"), "echo stub");
    write_script(
        &file("bin/terraform"),
        &format!(
            "case $2 in\n\
             output) {output} ;;\n\
             apply) echo \"$*\" > args; printenv TF_VAR_allowed_hosts > hosts || rm hosts ;;\n\
             esac"
        ),
    );

    let path = format!(
        "{}:{}",
        file("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let mut command = Command::new(script);
    command
        .args(["--no-skills", "-input=false"])
        .env("PATH", path)
        .env_remove("TF_VAR_allowed_hosts");
    if let Some(hosts) = allowed_hosts {
        command.env("TF_VAR_allowed_hosts", hosts);
    }
    let run = command.output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    Apply {
        allowed_hosts: fs::read_to_string(file("hosts"))
            .ok()
            .map(|hosts| hosts.trim().to_owned()),
        args: fs::read_to_string(file("args")).unwrap().trim().to_owned(),
    }
}

#[test]
fn deploy_pins_the_api_host() {
    let apply = deploy(API_URL_OUTPUT, None);
    assert_eq!(
        apply.allowed_hosts.as_deref(),
        Some("abc.execute-api.eu-west-1.amazonaws.com")
    );
    assert_eq!(apply.args, "-chdir=terraform apply -input=false");
}

#[test]
fn first_deploy_without_an_api_url_keeps_the_default() {
    for output in ["true", "exit 1"] {
        let apply = deploy(output, None);
        assert_eq!(apply.allowed_hosts, None, "{output}");
        assert_eq!(apply.args, "-chdir=terraform apply -input=false");
    }
}

#[test]
fn explicit_allowed_hosts_win() {
    let apply = deploy(API_URL_OUTPUT, Some("a.example,b.example"));
    assert_eq!(apply.allowed_hosts.as_deref(), Some("a.example,b.example"));
}

#[test]
fn deploy_pins_a_custom_domain_without_a_stage() {
    let apply = deploy("echo -n https://skills.example.com/", None);
    assert_eq!(apply.allowed_hosts.as_deref(), Some("skills.example.com"));
}

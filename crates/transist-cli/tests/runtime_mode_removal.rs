// SPDX-License-Identifier: MPL-2.0
use assert_cmd::cargo::CommandCargoExt;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run(home: &Path, args: &[&str]) -> Output {
    Command::cargo_bin("transist")
        .expect("transist binary")
        .env("HOME", home.parent().expect("home parent"))
        .env("TRANSIST_HOME", home)
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .expect("run transist")
}

#[test]
fn mode_removal_rejects_init() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let output = run(&home, &["home", "init", "--mode", "development"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("development"));
    assert!(!home.join("config.yaml").exists());
}

#[test]
fn mode_removal_existing_home() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    assert!(
        run(&home, &["home", "init", "--mode", "standalone"])
            .status
            .success()
    );
    let config = home.join("config.yaml");
    let original = fs::read_to_string(&config).expect("config");
    let invalid = original.replace("mode: standalone", "mode: development");
    assert_ne!(original, invalid);
    fs::write(&config, &invalid).expect("write config");
    let output = run(&home, &["policy", "validate"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("development"));
    assert!(
        run(&home, &["home", "init", "--mode", "standalone"])
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&config).expect("config"), invalid);
    fs::write(&config, &original).expect("restore config");
    assert!(run(&home, &["policy", "validate"]).status.success());
    let output = run(&home, &["policy", "show", "--effective"]);
    assert!(output.status.success());
    let effective = String::from_utf8(output.stdout).expect("UTF-8");
    assert!(effective.contains("mode: standalone"), "{effective}");
    assert!(effective.contains("profile: permissive"), "{effective}");
}

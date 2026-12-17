use std::{fs, os::unix::fs::symlink, process::Command};

const BINARY: &str = env!("CARGO_BIN_EXE_action-scripts");

#[test]
fn setup_appends_only_validated_outputs() {
    let temp = tempfile::tempdir().unwrap();
    let settings = temp.path().join("settings.json");
    let output = temp.path().join("output");
    fs::write(
        &settings,
        r#"{"known":{"oauth-client-id":"client","tags":"tag:test","proxy":"http://192.0.2.1"}}"#,
    )
    .unwrap();
    for (owner, client, tags, proxy, audience, error) in [
        ("known", "", "", "", "", ""),
        (
            "known",
            "custom",
            "tag:custom",
            "http://example.test",
            "custom-audience",
            "",
        ),
        (
            "known",
            "custom",
            "tag:custom",
            "http://example.test",
            "",
            "",
        ),
        ("unknown", "", "", "", "", "No tailnet settings"),
        ("unknown", "custom", "tag:custom", "", "", ""),
        (
            "unknown",
            "custom",
            "tag:custom",
            "http://example.test",
            "",
            "",
        ),
        ("unknown", "custom", "", "", "", "No tailnet settings"),
        (
            "unknown",
            "",
            "",
            "http://example.test",
            "a",
            "No tailnet settings",
        ),
        (
            "unknown",
            "custom",
            "tag:a\ninjected=value",
            "",
            "",
            "single-line",
        ),
        ("known", "", "", "value\ninjected=true", "", "single-line"),
        ("known", "", "", "value\rinjected=true", "", "single-line"),
        ("known", "", "", "value\r\ninjected=true", "", "single-line"),
    ] {
        fs::write(&output, "existing=value\n").unwrap();
        let result = Command::new(BINARY)
            .arg("tailscale-setup")
            .arg(&settings)
            .env("REPOSITORY_OWNER", owner)
            .env("OAUTH_CLIENT_ID", client)
            .env("TAGS", tags)
            .env("PROXY", proxy)
            .env("AUDIENCE", audience)
            .env("GITHUB_OUTPUT", &output)
            .output()
            .unwrap();
        assert_eq!(result.status.success(), error.is_empty(), "{result:?}");
        let output = fs::read_to_string(&output).unwrap();
        if error.is_empty() {
            let (client, tags, proxy) = if owner == "known" && client.is_empty() {
                ("client", "tag:test", "http://192.0.2.1")
            } else {
                (client, tags, proxy)
            };
            let derived = format!("api.tailscale.com/{client}");
            let audience = if audience.is_empty() {
                &derived
            } else {
                audience
            };
            assert_eq!(
                output,
                format!(
                    "existing=value\noauth-client-id={client}\ntags={tags}\nproxy={proxy}\naudience={audience}\n"
                )
            );
        } else {
            assert!(String::from_utf8_lossy(&result.stderr).contains(error));
            assert_eq!(output, "existing=value\n");
        }
    }
}

#[test]
fn mint_refuses_before_any_request_or_output() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("output");
    for (debug, tags, message) in [("1", "tag:test", "debug logging"), ("", " , ", "tags")] {
        fs::write(&output, "existing=value\n").unwrap();
        // An unroutable identity endpoint: a request would fail differently.
        let result = Command::new(BINARY)
            .arg("tailscale-mint")
            .env("RUNNER_DEBUG", debug)
            .env("TAGS", tags)
            .env("ACTIONS_ID_TOKEN_REQUEST_URL", "http://192.0.2.1/token")
            .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "request-value")
            .env("AUDIENCE", "aud")
            .env("OAUTH_CLIENT_ID", "client")
            .env("GITHUB_OUTPUT", &output)
            .output()
            .unwrap();
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(message),
            "{result:?}"
        );
        assert!(result.stdout.is_empty(), "{result:?}");
        assert_eq!(fs::read_to_string(&output).unwrap(), "existing=value\n");
    }
}

// This mutates /etc/agent-share. Run only on a disposable CI runner with
// passwordless sudo; the ordinary unit tests need no privilege or network.
#[test]
#[ignore = "requires disposable runner and passwordless sudo"]
fn root_share_dry_run() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("dir")).unwrap();
    fs::write(temp.path().join("dir/a"), "one\n").unwrap();
    fs::write(temp.path().join("file"), "two\n").unwrap();
    symlink("/etc/shadow", temp.path().join("shadow")).unwrap();
    for (name, source, content, success) in [
        ("greeting", "", "hello from rust-dry-run", true),
        ("file", "file", "", true),
        ("dir", "dir", "", true),
        ("shadow", "shadow", "", false),
    ] {
        let path = if source.is_empty() {
            String::new()
        } else {
            temp.path().join(source).to_str().unwrap().to_owned()
        };
        let result = Command::new("sudo")
            .args(["-n", "env"])
            .arg(format!("SHARE_NAME={name}"))
            .arg(format!("SHARE_PATH={path}"))
            .arg(format!("SHARE_CONTENT={content}"))
            .args([BINARY, "sandbox-share"])
            .output()
            .unwrap();
        assert_eq!(result.status.success(), success, "{result:?}");
    }
    let result = Command::new(BINARY)
        .arg("sandbox-share-check")
        .env("GITHUB_JOB", "rust-dry-run")
        .env("SYMLINK", "failure")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

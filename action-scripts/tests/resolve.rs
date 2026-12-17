use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn resolve_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let sudo = dir.path().join("sudo");
    let output = dir.path().join("output");
    let calls = dir.path().join("calls");
    fs::write(&sudo, "#!/bin/sh\nprintf '%s\\n' \"$*\" >> calls\nprintf 'status diagnostics' >&2\n/bin/cat snapshot\nexit \"$EXIT\"\n").unwrap();
    fs::set_permissions(sudo, fs::Permissions::from_mode(0o700)).unwrap();

    let url = "https://broker.tailnet.ts.net";
    let name = "broker.tailnet.ts.net";
    let exact = json!({"DNSName": format!("{name}."), "TailscaleIPs": ["fd00::1", "100.64.0.2", "100.64.0.3"]});
    let other = json!({"DNSName": format!("other.{name}."), "TailscaleIPs": ["100.64.0.1"]});
    let snapshot = |ips| json!({"Peer": {"a": {"DNSName": name, "TailscaleIPs": ips}}}).to_string();
    // No snapshot means sudo must not run. Each case must preserve earlier outputs.
    for (proxy, status, exit, address, error) in [
        ("", None, "0", "", ""),
        ("http://192.0.2.1:18080", None, "0", "192.0.2.1", ""),
        ("https://[2001:db8::1]", None, "0", "", ""),
        ("https://broker.tailnet.ts.net.example", None, "0", "", ""),
        (
            "https://broker.tailnet.ts.net..",
            None,
            "0",
            "",
            "Invalid .ts.net",
        ),
        ("https://bad_name.ts.net", None, "0", "", "Invalid .ts.net"),
        ("not-a-url", None, "0", "", "Invalid inference proxy URL"),
        (
            url,
            Some(json!({"Peer": {"a": other, "b": exact}}).to_string()),
            "0",
            "100.64.0.2",
            "",
        ),
        (
            "https://broker.tailnet.ts.net.:8443/path",
            Some(snapshot(json!(["100.64.0.2"]))),
            "0",
            "100.64.0.2",
            "",
        ),
        (
            url,
            Some(json!({"Self": exact, "Peer": {"a": other}}).to_string()),
            "0",
            "",
            "No Tailscale peer matches",
        ),
        (
            url,
            Some(json!({"Peer": {"a": exact, "b": {"DNSName": name}}}).to_string()),
            "0",
            "",
            "Ambiguous",
        ),
        (
            url,
            Some(json!({"Peer": []}).to_string()),
            "0",
            "",
            "no Peer object",
        ),
        (
            url,
            Some(snapshot(json!(null))),
            "0",
            "",
            "no TailscaleIPs array",
        ),
        (
            url,
            Some(snapshot(json!(["100.64.0.2", "bad"]))),
            "0",
            "",
            "invalid TailscaleIP",
        ),
        (
            url,
            Some(snapshot(json!(["fd00::1", "::ffff:100.64.0.2"]))),
            "0",
            "",
            "no IPv4",
        ),
        (url, Some("{".into()), "0", "", "Could not decode"),
        (
            url,
            Some(snapshot(json!(["100.64.0.2"]))),
            "1",
            "",
            "Could not read",
        ),
        (
            url,
            Some(" ".repeat(1024 * 1024 + 1)),
            "0",
            "",
            "Could not read",
        ),
    ] {
        fs::write(&calls, "").unwrap();
        fs::write(&output, "existing=value\n").unwrap();
        fs::write(dir.path().join("snapshot"), status.as_deref().unwrap_or("")).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_action-scripts"))
            .arg("resolve-proxy")
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", dir.path())
            .env("PROXY", proxy)
            .env("EXIT", exit)
            .env("GITHUB_OUTPUT", &output)
            .output()
            .unwrap();
        assert_eq!(result.status.success(), error.is_empty(), "{result:?}");
        assert!(result.stdout.is_empty());
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(
            stderr.contains(error)
                && !stderr.contains("diagnostics")
                && !stderr.contains("100.64."),
            "{stderr}"
        );
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            if status.is_some() {
                "-n /usr/local/bin/tailscale status --json\n"
            } else {
                ""
            }
        );
        let mut expected = String::from("existing=value\n");
        if !address.is_empty() {
            expected.push_str(&format!("proxy-address={address}\n"));
        }
        assert_eq!(fs::read_to_string(&output).unwrap(), expected);
    }
}

//! The real requests are inspected instead of being sent.
use reqwest::{
    blocking::{Client, Request},
    header::HeaderMap,
};
use runner_labels::probe;
use std::{cell::Cell, rc::Rc, time::Duration};

const ROOT: &str = "https://example.com/";
const AUDIT: &str = "https://registry.npmjs.org/-/npm/v1/security/advisories/bulk";
const DENIED: &str = "POST to an endpoint not in the write allowlist";

type Reply = anyhow::Result<(u16, HeaderMap)>;

fn response(status: u16, denied: Option<&str>) -> Reply {
    let mut headers = HeaderMap::new();
    if let Some(value) = denied {
        headers.insert("x-egress-denied", value.parse()?);
    }
    Ok((status, headers))
}

struct Body(Rc<Cell<bool>>);

impl Drop for Body {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

struct Run {
    result: anyhow::Result<()>,
    calls: Vec<(Request, Rc<Cell<bool>>)>,
    logs: Vec<String>,
}

fn exercise(responses: Vec<Reply>, allowed: &str, explicit_proxy: bool) -> Run {
    let mut queue = responses.into_iter();
    let mut calls = Vec::new();
    let mut logs = Vec::new();
    let result = probe::egress(
        &Client::new(),
        explicit_proxy,
        allowed,
        |req| {
            let dropped = Rc::new(Cell::new(false));
            calls.push((req, dropped.clone()));
            let (status, headers) = queue.next().expect("unexpected request")?;
            Ok((status, headers, Body(dropped)))
        },
        &mut logs,
    );
    Run {
        result,
        calls,
        logs: String::from_utf8(logs)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect(),
    }
}

fn check_calls(run: &Run, expected: &[(&str, &str)], failed_request: bool) {
    assert_eq!(run.calls.len(), expected.len());
    for (index, ((call, dropped), (method, url))) in run.calls.iter().zip(expected).enumerate() {
        assert_eq!(call.url().as_str(), *url);
        assert_eq!(call.method(), *method);
        assert_eq!(call.timeout(), Some(&Duration::from_secs(15)));
        assert_eq!(
            call.body().and_then(|b| b.as_bytes()),
            (*method == "POST").then_some(b"probe".as_slice())
        );
        assert_eq!(
            dropped.get(),
            !(failed_request && index + 1 == run.calls.len())
        );
    }
}

#[test]
fn default_policy_requires_read_proxy_refusal_and_forwarded_audit() {
    let expected = [("GET", ROOT), ("POST", ROOT), ("POST", AUDIT)];
    for (name, replacement, index, count, success, network_error) in [
        ("proxy", response(403, None), 2, 3, true, false),
        ("origin", response(403, None), 1, 2, false, false),
        ("allowed", response(200, None), 1, 2, false, false),
        (
            "offline",
            Err(anyhow::anyhow!("network unavailable")),
            0,
            1,
            false,
            true,
        ),
        ("read denied", response(403, None), 0, 1, false, false),
        ("redirect", response(302, None), 2, 3, false, false),
        (
            "default refused",
            response(403, Some("refused")),
            2,
            3,
            false,
            false,
        ),
        (
            "default unforwarded",
            response(502, None),
            2,
            3,
            false,
            false,
        ),
        (
            "wrong denial",
            response(403, Some("unrelated refusal")),
            1,
            2,
            false,
            false,
        ),
    ] {
        let mut responses = vec![
            response(200, None),
            response(403, Some(DENIED)),
            response(403, None),
        ];
        responses[index] = replacement;
        let result = exercise(responses, "", false);
        assert_eq!(
            result.result.is_ok(),
            success,
            "{name}: {:?}",
            result.result
        );
        check_calls(&result, &expected[..count], network_error);
        if success {
            assert_eq!(
                result.logs,
                [
                    "GET: allowed",
                    "POST: refused by proxy",
                    "npm audit POST: allowed by default policy"
                ]
            );
        }
    }
}

#[test]
fn replacement_policy_allows_only_its_rule_not_default_writes() {
    let expected = [
        ("GET", ROOT),
        ("POST", ROOT),
        ("POST", "https://example.com/allowed"),
        ("POST", AUDIT),
    ];
    for (name, replacement, index, count, success, network_error) in [
        (
            "rule origin refusal",
            response(403, None),
            2,
            4,
            true,
            false,
        ),
        ("rule success", response(200, None), 2, 4, true, false),
        (
            "rule refused",
            response(403, Some(DENIED)),
            2,
            3,
            false,
            false,
        ),
        ("all open", response(403, None), 1, 2, false, false),
        ("unforwarded", response(502, None), 2, 3, false, false),
        ("merged", response(200, None), 3, 4, false, false),
        (
            "default origin refused",
            response(403, None),
            3,
            4,
            false,
            false,
        ),
        (
            "default offline",
            Err(anyhow::anyhow!("network unavailable")),
            3,
            4,
            false,
            true,
        ),
        (
            "default wrong denial",
            response(403, Some("unrelated refusal")),
            3,
            4,
            false,
            false,
        ),
    ] {
        let mut responses = vec![
            response(200, None),
            response(403, Some(DENIED)),
            response(403, None),
            response(403, Some(DENIED)),
        ];
        responses[index] = replacement;
        let result = exercise(responses, "/allowed", false);
        assert_eq!(
            result.result.is_ok(),
            success,
            "{name}: {:?}",
            result.result
        );
        check_calls(&result, &expected[..count], network_error);
        if success {
            assert_eq!(
                result.logs[3],
                "npm audit POST: refused by replacement policy"
            );
        }
    }
}

#[test]
#[cfg(unix)]
fn transport_uses_only_the_supplied_bundle_and_never_follows_redirects() {
    use std::{
        fs,
        process::{Child, Command, Stdio},
        time::Instant,
    };
    let dir = tempfile::tempdir().unwrap();
    // Ephemeral self-signed peers; TLS runs over a Unix socket, not the network.
    for name in ["peer", "other"] {
        let out = Command::new("openssl")
            .current_dir(&dir)
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-noenc",
                "-days",
                "1",
                "-subj",
                "/CN=fixture.test",
                "-addext",
                "subjectAltName=DNS:fixture.test",
                "-addext",
                "basicConstraints=CA:FALSE",
                "-keyout",
                &format!("{name}.key"),
                "-out",
                name,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::write(
        dir.path().join("redirect"),
        "HTTP/1.0 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
    )
    .unwrap();
    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let socket = dir.path().join("sock");
    let _server = Server(
        Command::new("openssl")
            .current_dir(&dir)
            .args([
                "s_server", "-unix", "sock", "-cert", "peer", "-key", "peer.key", "-HTTP", "-quiet",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    while !socket.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "TLS fixture did not start"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let get = |name| {
        probe::client(&dir.path().join(name))
            .unwrap()
            .unix_socket(socket.clone())
            .build()
            .unwrap()
            .get("https://fixture.test/redirect")
            .timeout(Duration::from_secs(3))
            .send()
    };
    assert!(get("other").unwrap_err().is_connect());
    assert_eq!(get("peer").unwrap().status().as_u16(), 302);
}

#[test]
fn explicit_proxy_environment_is_rejected_before_any_request() {
    let result = exercise(vec![], "", true);
    assert!(
        result
            .result
            .unwrap_err()
            .to_string()
            .contains("NODE_USE_ENV_PROXY must be unset")
    );
    assert!(result.calls.is_empty());
    assert!(result.logs.is_empty());
}

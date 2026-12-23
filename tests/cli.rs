//! Runs the real binary: stopping early and exit codes.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::{Command, Output, Stdio};

/// Answers every request with `status`, or never answers when it is `None`.
fn server(status: Option<&'static str>) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            std::thread::spawn(move || {
                let mut buf = [0; 4096];
                while matches!(s.read(&mut buf), Ok(1..)) {
                    if let Some(status) = status {
                        let r = format!("HTTP/1.1 {status}\r\ncontent-length: 2\r\n\r\nok");
                        if s.write_all(r.as_bytes()).is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    addr
}

fn loadtest(addr: SocketAddr, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_loadtest"));
    c.arg(format!("http://{addr}/")).args(args);
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

fn run(addr: SocketAddr, args: &[&str]) -> (Option<i32>, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = loadtest(addr, args).output().unwrap();
    let text = |b| String::from_utf8(b).unwrap();
    (status.code(), text(stdout), text(stderr))
}

#[test]
fn limits_decide_the_exit_code() {
    let ok = server(Some("200 OK"));
    let (code, _, err) = run(
        ok,
        &["-n", "20", "--max-p99", "30s", "--max-error-rate", "0"],
    );
    assert_eq!((code, err.as_str()), (Some(0), ""));

    let (code, out, err) = run(ok, &["-n", "20", "--json", "--max-p99", "0.001ms"]);
    assert_eq!(code, Some(3));
    assert!(err.contains("FAILED: latency p99"), "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).expect("stdout is still valid JSON");
    assert_eq!(json["requests"], 20);

    let broken = server(Some("503 Service Unavailable"));
    assert_eq!(
        run(broken, &["-n", "20"]).0,
        Some(0),
        "no limit, no failure"
    );
    let (code, _, err) = run(broken, &["-n", "20", "--max-error-rate", "5%"]);
    assert_eq!(code, Some(3));
    assert!(err.contains("error rate 100.000%"), "{err}");

    assert_eq!(run(ok, &["--max-error-rate", "101"]).0, Some(2));
}

#[test]
fn a_report_that_cannot_be_written_is_a_failure() {
    let ok = server(Some("200 OK"));
    let dir = std::env::temp_dir(); // a directory, so writing to it as a file fails
    let (code, out, err) = run(ok, &["-n", "5", "-o", dir.to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(err.contains("error: writing"), "{err}");
    assert!(out.contains("Requests:      5"), "still reported: {out}");
}

#[cfg(unix)]
#[test]
fn ctrl_c_does_not_wait_for_requests_in_flight() {
    use std::time::{Duration, Instant};

    // Closed model stuck on a silent server; open model asleep until its next request.
    for args in [["-c", "2"], ["-q", "0.05"]] {
        let mut child = loadtest(server(None), &args);
        let child = child.args(["-t", "60s"]).spawn().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let t = Instant::now();
        // SAFETY: plain syscall on a child we own and have not reaped.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
        let out = child.wait_with_output().unwrap();
        assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
        assert_eq!(out.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&out.stdout).contains("Requests:      0"));
        assert!(String::from_utf8_lossy(&out.stderr).contains("(stopped early)"));
    }
}

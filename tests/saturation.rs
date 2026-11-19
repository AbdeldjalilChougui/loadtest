//! Dispatcher-lag detection: a starved generator is flagged, a healthy one is not.
//!
//! Kept in its own test binary on purpose. Cargo runs test binaries one after another, so
//! these timing-sensitive runs do not share the CPU with the heavier tests in `load.rs`
//! (ten parallel runtimes there starve the process enough to trip the detector, which is
//! exactly what it is for, but not what the "normal run" test wants).

use bytes::Bytes;
use http_body_util::Full;
use hyper::service::service_fn;
use hyper::Response;
use hyper_util::rt::TokioIo;
use loadtest::{Config, Recorder, Report, Stop};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

/// A local server that answers every request with 200 "ok".
async fn ok_server() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(async move {
                let svc = service_fn(|_| async {
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"ok"))))
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(s), svc)
                    .await;
            });
        }
    });
    addr
}

fn cfg(addr: SocketAddr) -> Config {
    Config::new(format!("http://{addr}/ok").parse().unwrap())
}

async fn go(c: Config) -> Report {
    let c = Arc::new(c);
    let rec = Arc::new(Recorder::new());
    loadtest::run(c.clone(), rec.clone(), Arc::new(AtomicBool::new(false))).await;
    Report::new(&c, &rec.snapshot())
}

// Current-thread runtime on purpose: one task that blocks the thread for 300 ms freezes the
// dispatcher, just like a generator whose runtime is buried under request tasks. Requests
// due during the freeze start up to 300 ms late, which the report must flag as client time.
#[tokio::test(flavor = "current_thread")]
async fn a_blocked_generator_is_reported_as_saturated() {
    let addr = ok_server().await;
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::thread::sleep(Duration::from_millis(300));
    });
    let mut c = cfg(addr);
    c.rate = Some(1000.0);
    c.concurrency = 10;
    c.stop = Stop::Requests(500);
    let r = go(c).await;
    assert_eq!(r.requests, 500);
    let lag = r
        .dispatch_lag_ms
        .as_ref()
        .expect("open model reports dispatcher lag");
    assert!(lag.max >= 200.0, "max lag {}", lag.max);
    assert!(
        lag.p99 > lag.threshold,
        "p99 {} vs limit {}",
        lag.p99,
        lag.threshold
    );
    assert!(r.client_saturated);
    assert!(r
        .to_text()
        .contains("WARNING: the load generator could not keep up"));
    let v: serde_json::Value = serde_json::from_str(&r.to_json()).unwrap();
    assert_eq!(v["client_saturated"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_normal_open_run_does_not_warn() {
    let addr = ok_server().await;
    let mut c = cfg(addr);
    c.rate = Some(200.0);
    c.concurrency = 20;
    c.stop = Stop::Duration(Duration::from_secs(1));
    let r = go(c).await;
    let lag = r
        .dispatch_lag_ms
        .as_ref()
        .expect("open model reports dispatcher lag");
    assert!(
        !r.client_saturated,
        "lag p99 {} ms, limit {} ms",
        lag.p99, lag.threshold
    );
    assert!(r.saturation_warning().is_none());
    let text = r.to_text();
    assert!(
        text.contains("Dispatcher lag") && !text.contains("WARNING"),
        "{text}"
    );
}

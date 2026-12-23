//! Final report: text summary and JSON.

use crate::runner::{Config, Stop};
use crate::stats::Snapshot;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Latency {
    pub min: f64,
    pub mean: f64,
    pub stdev: f64,
    pub max: f64,
    pub p50: f64,
    pub p75: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub p999: f64,
}

/// Open model: how late request tasks started compared with their schedule, in ms.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DispatchLag {
    pub p50: f64,
    pub p99: f64,
    pub max: f64,
    /// The p99 limit used for `client_saturated`.
    pub threshold: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Bucket {
    /// Upper bound of the bucket in milliseconds.
    pub le_ms: f64,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Report {
    pub url: String,
    pub method: String,
    /// "closed" (fixed concurrency) or "open" (target rate).
    pub model: &'static str,
    pub concurrency: usize,
    pub target_rate: Option<f64>,
    pub duration_secs: f64,
    pub requests: u64,
    pub responses: u64,
    pub errors: u64,
    pub requests_per_sec: f64,
    pub bytes: u64,
    pub bytes_per_sec: f64,
    /// All latencies in milliseconds. Open model: measured from the scheduled send time.
    pub latency_ms: Latency,
    /// Open model only (`null` in the closed model).
    pub dispatch_lag_ms: Option<DispatchLag>,
    /// True when the dispatcher-lag p99 exceeded its threshold: the generator could not
    /// keep the schedule, so the latency tail includes client time. Always false (closed).
    pub client_saturated: bool,
    /// CPU time (user + system) the generator process used; `null` where not measured.
    pub client_cpu_secs: Option<f64>,
    /// `client_cpu_secs` as a percentage of one core over the run (can exceed 100).
    pub client_cpu_percent: Option<f64>,
    pub histogram: Vec<Bucket>,
    pub status_codes: BTreeMap<String, u64>,
    pub error_kinds: BTreeMap<String, u64>,
    /// Requests completed in each second of the run.
    pub timeline: Vec<u64>,
}

impl Report {
    pub fn new(cfg: &Config, s: &Snapshot) -> Report {
        let secs = s.active.as_secs_f64().max(1e-9);
        let h = &s.hist;
        let ms = |v: u64| v as f64 / 1000.0;
        let latency = if s.done == 0 {
            Latency {
                min: 0.0,
                mean: 0.0,
                stdev: 0.0,
                max: 0.0,
                p50: 0.0,
                p75: 0.0,
                p90: 0.0,
                p95: 0.0,
                p99: 0.0,
                p999: 0.0,
            }
        } else {
            Latency {
                min: ms(h.min()),
                mean: h.mean() / 1000.0,
                stdev: h.stdev() / 1000.0,
                max: ms(h.max()),
                p50: s.quantile_ms(0.50),
                p75: s.quantile_ms(0.75),
                p90: s.quantile_ms(0.90),
                p95: s.quantile_ms(0.95),
                p99: s.quantile_ms(0.99),
                p999: s.quantile_ms(0.999),
            }
        };
        let dispatch_lag = match cfg.rate {
            Some(rate) if !s.lag.is_empty() => Some(DispatchLag {
                p50: s.lag_quantile_ms(0.5),
                p99: s.lag_quantile_ms(0.99),
                max: s.lag.max() as f64 / 1000.0,
                threshold: lag_threshold(rate, cfg.max_dispatch_lag).as_secs_f64() * 1000.0,
            }),
            _ => None,
        };
        let client_saturated = dispatch_lag
            .as_ref()
            .is_some_and(|l| is_saturated(l.p99, l.threshold));
        let wall = s.elapsed.as_secs_f64().max(1e-9);
        Report {
            url: cfg.url.to_string(),
            method: cfg.method.to_string(),
            model: if cfg.rate.is_some() { "open" } else { "closed" },
            concurrency: cfg.concurrency,
            target_rate: cfg.rate,
            duration_secs: secs,
            requests: s.done,
            responses: s.statuses.values().sum(),
            errors: s.errors_total(),
            requests_per_sec: s.done as f64 / secs,
            bytes: s.bytes,
            bytes_per_sec: s.bytes as f64 / secs,
            latency_ms: latency,
            dispatch_lag_ms: dispatch_lag,
            client_saturated,
            client_cpu_secs: s.cpu.map(|c| c.as_secs_f64()),
            client_cpu_percent: s.cpu.map(|c| c.as_secs_f64() / wall * 100.0),
            histogram: histogram(s, 10),
            status_codes: s
                .statuses
                .iter()
                .map(|(k, v)| (k.to_string(), *v))
                .collect(),
            error_kinds: s.errors.clone(),
            timeline: s.per_sec.clone(),
        }
    }

    /// The warning printed when the generator could not keep up, if it could not.
    pub fn saturation_warning(&self) -> Option<String> {
        let d = self
            .dispatch_lag_ms
            .as_ref()
            .filter(|_| self.client_saturated)?;
        Some(format!(
            "WARNING: the load generator could not keep up with {} req/s: requests started \
             late (dispatcher lag p99 {:.3} ms > limit {:.3} ms, max {:.3} ms). The client is \
             saturated, so the latency tail includes client time, not only server time, and \
             the target rate was not really offered. Lower the rate (-q), or run the \
             generator on another machine (or one with more free cores).",
            self.target_rate.unwrap_or_default(),
            d.p99,
            d.threshold,
            d.max
        ))
    }

    /// Percentage of requests that got no response or a 5xx status.
    pub fn error_rate(&self) -> f64 {
        if self.requests == 0 {
            return 0.0;
        }
        let server_errors: u64 = self
            .status_codes
            .iter()
            .filter(|(code, _)| code.starts_with('5'))
            .map(|(_, n)| n)
            .sum();
        (self.errors + server_errors) as f64 / self.requests as f64 * 100.0
    }

    /// One message per limit this run did not meet; empty means it passed. A run with limits
    /// but no finished request fails, because nothing was measured.
    pub fn violations(&self, limits: &Limits) -> Vec<String> {
        let mut v = Vec::new();
        if *limits != Limits::default() && self.requests == 0 {
            v.push("no request finished, so the limits could not be checked".to_string());
            return v;
        }
        if let Some(max) = limits.max_p99.map(|d| d.as_secs_f64() * 1000.0) {
            if self.latency_ms.p99 > max {
                v.push(format!(
                    "latency p99 {:.3} ms is over the limit of {max:.3} ms",
                    self.latency_ms.p99
                ));
            }
        }
        if let Some(max) = limits.max_error_rate {
            if self.error_rate() > max {
                v.push(format!(
                    "error rate {:.3}% is over the limit of {max}%",
                    self.error_rate()
                ));
            }
        }
        v
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("serializable")
    }

    pub fn to_text(&self) -> String {
        let mut o = String::new();
        let l = &self.latency_ms;
        let mode = match self.target_rate {
            Some(r) => format!(
                "open model, target {r} req/s, max {} in flight",
                self.concurrency
            ),
            None => format!("closed model, {} connections", self.concurrency),
        };
        let _ = writeln!(o, "{} {} ({mode})", self.method, self.url);
        let _ = writeln!(o, "\nSummary:");
        let _ = writeln!(
            o,
            "  Requests:      {} ({} errors)",
            self.requests, self.errors
        );
        let _ = writeln!(o, "  Duration:      {:.3} s", self.duration_secs);
        let _ = writeln!(o, "  Requests/sec:  {:.1}", self.requests_per_sec);
        let _ = writeln!(
            o,
            "  Transfer:      {} ({}/s)",
            human_bytes(self.bytes as f64),
            human_bytes(self.bytes_per_sec)
        );
        if let (Some(secs), Some(pct)) = (self.client_cpu_secs, self.client_cpu_percent) {
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            let _ = writeln!(
                o,
                "  Client CPU:    {secs:.3} s ({pct:.0}% of one core, {cores} cores available)"
            );
        }
        let _ = writeln!(o, "\nLatency (ms):");
        let _ = writeln!(
            o,
            "  min {:.3}  mean {:.3}  stdev {:.3}  max {:.3}",
            l.min, l.mean, l.stdev, l.max
        );
        let _ = writeln!(
            o,
            "  p50 {:.3}  p75 {:.3}  p90 {:.3}  p95 {:.3}  p99 {:.3}  p99.9 {:.3}",
            l.p50, l.p75, l.p90, l.p95, l.p99, l.p999
        );
        if let Some(d) = &self.dispatch_lag_ms {
            let _ = writeln!(
                o,
                "\nDispatcher lag (ms, how late requests left vs. schedule):"
            );
            let _ = writeln!(
                o,
                "  p50 {:.3}  p99 {:.3}  max {:.3}  (limit p99 {:.3})",
                d.p50, d.p99, d.max, d.threshold
            );
        }
        if let Some(w) = self.saturation_warning() {
            let _ = writeln!(o, "\n{w}");
        }
        if self.requests > 0 {
            let _ = writeln!(o, "\nLatency histogram:");
            let peak = self
                .histogram
                .iter()
                .map(|b| b.count)
                .max()
                .unwrap_or(1)
                .max(1);
            for b in &self.histogram {
                let bar = "■".repeat(((b.count as f64 / peak as f64) * 40.0).ceil() as usize);
                let _ = writeln!(o, "  {:>10.3} ms [{:>8}] |{bar}", b.le_ms, b.count);
            }
        }
        if !self.status_codes.is_empty() {
            let _ = writeln!(o, "\nStatus codes:");
            for (k, v) in &self.status_codes {
                let _ = writeln!(o, "  [{k}] {v}");
            }
        }
        if !self.error_kinds.is_empty() {
            let _ = writeln!(o, "\nErrors:");
            for (k, v) in &self.error_kinds {
                let _ = writeln!(o, "  {k}: {v}");
            }
        }
        o
    }
}

/// Pass/fail limits for a run, for use in CI. `None` means no limit.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Limits {
    pub max_p99: Option<Duration>,
    /// Percentage (0 to 100) of requests that got no response or a 5xx status.
    pub max_error_rate: Option<f64>,
}

/// Default floor for [`lag_threshold`]. Tokio's 1 ms timer alone puts the lag p50 near
/// 1-1.5 ms, and a busy (but not saturated) host adds a few ms at p99; a saturated
/// generator falls behind by tens to hundreds of ms and keeps sliding.
///
/// Windows timers tick every ~15.6 ms by default, so there a healthy request can start that
/// late; the floor is a little over two ticks.
pub const DEFAULT_LAG_FLOOR: Duration = Duration::from_millis(if cfg!(windows) { 35 } else { 10 });

/// The dispatcher-lag p99 above which the client counts as saturated: `max` if given,
/// otherwise the larger of [`DEFAULT_LAG_FLOOR`] and 5% of the interval between requests.
pub fn lag_threshold(rate: f64, max: Option<Duration>) -> Duration {
    max.unwrap_or_else(|| DEFAULT_LAG_FLOOR.max(Duration::from_secs_f64(0.05 / rate)))
}

/// Whether a dispatcher-lag p99 (ms) over its threshold (ms) means the client saturated.
pub fn is_saturated(lag_p99_ms: f64, threshold_ms: f64) -> bool {
    lag_p99_ms > threshold_ms
}

/// `n` equal-width buckets from the minimum to the maximum latency.
fn histogram(s: &Snapshot, n: usize) -> Vec<Bucket> {
    if s.done == 0 {
        return Vec::new();
    }
    let (lo, hi) = (s.hist.min(), s.hist.max());
    let width = (hi - lo).div_ceil(n as u64).max(1);
    let mut counts = vec![0u64; n];
    for v in s.hist.iter_recorded() {
        let i = ((v.value_iterated_to().clamp(lo, hi) - lo) / width) as usize;
        counts[i.min(n - 1)] += v.count_at_value();
    }
    counts
        .into_iter()
        .enumerate()
        .map(|(i, count)| Bucket {
            le_ms: (lo + width * (i as u64 + 1)).min(hi) as f64 / 1000.0,
            count,
        })
        .collect()
}

pub fn human_bytes(b: f64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.2} {}", U[i])
    }
}

/// Describe the stop condition for headers and the TUI.
pub fn describe_stop(stop: Stop) -> String {
    match stop {
        Stop::Requests(n) => format!("{n} requests"),
        Stop::Duration(d) => format!("{:.1}s", d.as_secs_f64()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::{Outcome, Recorder};

    #[test]
    fn histogram_buckets_add_up_and_report_serializes() {
        let r = Recorder::new();
        for i in 0..1000u64 {
            r.record(
                Duration::from_micros(100 + i * 37),
                Outcome::Response {
                    status: 200 + (i % 2) as u16 * 304,
                    bytes: 5,
                },
            );
        }
        r.record(Duration::from_millis(5), Outcome::Error("timeout".into()));
        let snap = r.snapshot();
        let cfg = Config::new("http://127.0.0.1:1/".parse().unwrap());
        let rep = Report::new(&cfg, &snap);
        assert_eq!(rep.histogram.iter().map(|b| b.count).sum::<u64>(), 1001);
        assert_eq!(rep.status_codes["200"] + rep.status_codes["504"], 1000);
        assert_eq!((rep.responses, rep.errors), (1000, 1));
        let v: serde_json::Value = serde_json::from_str(&rep.to_json()).unwrap();
        assert_eq!(v["requests"], 1001);
        assert_eq!(v["model"], "closed");
        assert!(
            v["latency_ms"]["p99"].as_f64().unwrap() > v["latency_ms"]["p50"].as_f64().unwrap()
        );
        let text = rep.to_text();
        assert!(
            text.contains("Requests/sec")
                && text.contains("[504] 500")
                && text.contains("timeout: 1")
        );
    }

    #[test]
    fn lag_threshold_and_saturation() {
        // Fast rates: the floor wins. Slow rates: 5% of the interval wins.
        assert_eq!(lag_threshold(10_000.0, None), DEFAULT_LAG_FLOOR);
        assert_eq!(lag_threshold(5.0, None), DEFAULT_LAG_FLOOR);
        assert_eq!(lag_threshold(1.0, None), Duration::from_millis(50));
        assert_eq!(lag_threshold(0.5, None), Duration::from_millis(100));
        assert_eq!(
            lag_threshold(1.0, Some(Duration::from_micros(300))),
            Duration::from_micros(300)
        );
        assert!(!is_saturated(10.0, 10.0));
        assert!(is_saturated(10.001, 10.0));
    }

    #[test]
    fn warning_appears_only_when_the_lag_p99_is_over_the_limit() {
        let mut cfg = Config::new("http://127.0.0.1:1/".parse().unwrap());
        cfg.rate = Some(1000.0);
        let report = |cfg: &Config, lag_ms: u64| {
            let r = Recorder::new();
            for _ in 0..100 {
                r.record_open(
                    Duration::from_millis(1),
                    Duration::from_millis(lag_ms),
                    Outcome::Response {
                        status: 200,
                        bytes: 1,
                    },
                );
            }
            Report::new(cfg, &r.snapshot())
        };

        let ok = report(&cfg, 3);
        assert!(!ok.client_saturated);
        assert!(ok.saturation_warning().is_none());
        assert!(ok.to_text().contains("Dispatcher lag") && !ok.to_text().contains("WARNING"));
        let lag = ok.dispatch_lag_ms.as_ref().unwrap();
        assert_eq!(lag.threshold, DEFAULT_LAG_FLOOR.as_secs_f64() * 1000.0);

        let bad = report(&cfg, 60);
        assert!(bad.client_saturated);
        let text = bad.to_text();
        assert!(
            text.contains("WARNING: the load generator could not keep up"),
            "{text}"
        );
        assert!(text.contains("Lower the rate") && text.contains("another machine"));
        let v: serde_json::Value = serde_json::from_str(&bad.to_json()).unwrap();
        assert_eq!(v["client_saturated"], true);
        assert!(v["dispatch_lag_ms"]["p99"].as_f64().unwrap() >= 59.0);

        // An explicit, looser limit silences it.
        cfg.max_dispatch_lag = Some(Duration::from_millis(100));
        assert!(!report(&cfg, 60).client_saturated);

        // The closed model has no lag section and never warns.
        cfg.rate = None;
        let closed = report(&cfg, 30);
        assert!(closed.dispatch_lag_ms.is_none() && !closed.client_saturated);
    }

    #[test]
    fn limits_are_checked_against_p99_and_error_rate() {
        let cfg = Config::new("http://127.0.0.1:1/".parse().unwrap());
        let r = Recorder::new();
        let limits = |p99_ms: Option<u64>, max_error_rate| Limits {
            max_p99: p99_ms.map(Duration::from_millis),
            max_error_rate,
        };
        let empty = Report::new(&cfg, &r.snapshot());
        assert!(empty.violations(&Limits::default()).is_empty());
        assert_eq!(empty.violations(&limits(Some(1), None)).len(), 1);

        for status in [200, 200, 404, 500, 503] {
            r.record(
                Duration::from_millis(20),
                Outcome::Response { status, bytes: 1 },
            );
        }
        for _ in 0..3 {
            r.record(Duration::from_millis(20), Outcome::Error("timeout".into()));
        }
        let rep = Report::new(&cfg, &r.snapshot());
        // 3 without a response + 2 server errors out of 8; the 404 is not an error.
        assert_eq!(rep.error_rate(), 62.5);
        assert!(rep.violations(&Limits::default()).is_empty());
        assert!(rep.violations(&limits(Some(50), Some(62.5))).is_empty());
        let v = rep.violations(&limits(Some(5), Some(10.0)));
        assert_eq!(v.len(), 2, "{v:?}");
        assert!(v[0].contains("p99") && v[1].contains("62.500%"), "{v:?}");
    }

    #[test]
    fn human_bytes_units() {
        assert_eq!(human_bytes(512.0), "512 B");
        assert_eq!(human_bytes(1536.0), "1.50 KiB");
        assert_eq!(human_bytes(3.0 * 1024.0 * 1024.0), "3.00 MiB");
    }
}

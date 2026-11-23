//! The upstream busy gate (SPEC.md 9.8.1).
//!
//! When upstream answers that it is overloaded (`server_is_overloaded`,
//! `policy_capacity_unavailable`), the whole model is busy, not the account:
//! moving the request to another account only sends upstream one more request
//! it already said it cannot serve. So the pool marks the model busy and holds
//! every request for it in the pool, the client kept connected (SSE keepalive
//! comments, WebSocket pings), instead of sending them. When the wait is over,
//! exactly one request goes upstream as a probe. If it is refused again the
//! wait doubles, up to the cap, but is never shorter than the delay upstream
//! advised; once a request gets a real answer the gate opens and the requests
//! held during the spell leave one by one, spaced apart, never as a burst.
//!
//! Why (the owner's choice, 2026-11-23): a native Codex retries an overload a
//! few times and then stops the turn, so an agent left unattended sits idle
//! until a person restarts it, and nobody can tell when upstream is free
//! again. Holding here keeps the agent's turn alive while it waits, and
//! upstream sees one probe per wait per model instead of every request
//! retrying on its own or sweeping the other accounts. Do not let a busy code
//! fall back to the account sweep or to a fixed wait shorter than upstream's
//! advice: both send upstream more than it asked for.
//!
//! The gate only paces requests; it never answers one. A client that gives
//! up (Codex's stream idle timeout) is cancelled like any other, and its
//! resend waits at the gate again.

use super::time::Timestamp;
use super::tuning::Tuning;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// How far apart the requests held during a busy spell leave once upstream
/// answers again, so the backlog does not hit it all at once.
pub const RELEASE_SPACING: Duration = Duration::from_millis(500);

/// How often a request held behind a probe in flight looks again, in case a
/// wake-up was missed. The probe's verdict wakes it sooner.
const PROBE_RECHECK: Duration = Duration::from_secs(1);

/// Finished busy spells kept for the dashboard.
const EPISODE_LIMIT: usize = 20;

/// The answers that mean upstream itself is busy, as Codex reads them
/// (codex-api `sse/responses_error.rs`: `ServerOverloaded` and
/// `PolicyCapacityUnavailable`, which Codex retries alike). `slow_down` and a
/// server fault (`server_error`) keep the same-account schedule in proxy.rs.
pub fn upstream_busy_code(code: &str) -> bool {
    matches!(
        super::quota::sanitized_error_code(code).as_str(),
        "server_is_overloaded" | "policy_capacity_unavailable"
    )
}

struct Busy {
    since: Timestamp,
    started: Instant,
    code: String,
    advised: Option<Duration>,
    /// The current wait between probes, before jitter.
    wait: Duration,
    next_probe: Instant,
    probing: bool,
    overloads: u64,
    probes: u64,
    most_waiting: u64,
}

/// The backlog left when a spell ends: the next slot, and how many of the
/// held requests are still to leave. Gone once they have, so later traffic
/// is never paced.
struct Release {
    next: Instant,
    remaining: u64,
}

/// One finished busy spell.
#[derive(Clone, Debug)]
pub struct Episode {
    pub model: String,
    pub since: Timestamp,
    pub ended: Timestamp,
    pub seconds: u64,
    pub code: String,
    pub overloads: u64,
    pub probes: u64,
    pub most_waiting: u64,
}

#[derive(Default)]
struct Inner {
    busy: HashMap<String, Busy>,
    release: HashMap<String, Release>,
    waiting: HashMap<String, u64>,
    episodes: VecDeque<Episode>,
}

#[derive(Default)]
pub struct UpstreamBusy {
    inner: Mutex<Inner>,
    notify: Notify,
}

/// A request's pass through the gate. A probe that ends without a verdict
/// (client gone, transport failure, a refusal for another reason) gives the
/// probe back when dropped, so the next held request probes at once.
pub struct Ticket {
    gate: Arc<UpstreamBusy>,
    model: String,
    probe: bool,
}

impl Ticket {
    pub fn is_probe(&self) -> bool {
        self.probe
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if !self.probe {
            return;
        }
        let mut inner = self.gate.lock();
        if let Some(busy) = inner.busy.get_mut(&self.model)
            && busy.probing
        {
            busy.probing = false;
            drop(inner);
            self.gate.notify.notify_waiters();
        }
    }
}

/// The wait after a refusal: never under the configured 6 s, never under
/// upstream's advice; a probe's refusal doubles it up to the cap, but the cap
/// never cuts upstream's advice.
fn next_wait(previous: Option<Duration>, advised: Option<Duration>, tuning: &Tuning) -> Duration {
    let base = tuning.overload_retry_backoff;
    let grown = previous.map_or(base, |wait| {
        wait.saturating_mul(2).min(tuning.upstream_busy_max_wait)
    });
    grown.max(base).max(advised.unwrap_or_default())
}

fn jitter(tuning: &Tuning) -> Duration {
    tuning
        .overload_retry_jitter
        .mul_f64(super::crypto::random_unit())
}

/// A request held at the gate, counted for the dashboard until dropped.
struct Held<'a> {
    gate: &'a UpstreamBusy,
    model: String,
}

impl<'a> Held<'a> {
    fn new(gate: &'a UpstreamBusy, model: &str) -> Self {
        let mut inner = gate.lock();
        let waiting = inner.waiting.entry(model.to_string()).or_default();
        *waiting += 1;
        let waiting = *waiting;
        if let Some(busy) = inner.busy.get_mut(model) {
            busy.most_waiting = busy.most_waiting.max(waiting);
        }
        Self {
            gate,
            model: model.to_string(),
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut inner = self.gate.lock();
        if let Some(waiting) = inner.waiting.get_mut(&self.model) {
            *waiting = waiting.saturating_sub(1);
            if *waiting == 0 {
                inner.waiting.remove(&self.model);
            }
        }
    }
}

enum Step {
    Go(bool),
    Wait(Instant),
    Slot(Instant),
}

impl UpstreamBusy {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn step(&self, model: &str) -> Step {
        let mut inner = self.lock();
        let now = Instant::now();
        if let Some(busy) = inner.busy.get_mut(model) {
            if busy.probing {
                return Step::Wait(now + PROBE_RECHECK);
            }
            if busy.next_probe <= now {
                busy.probing = true;
                busy.probes += 1;
                return Step::Go(true);
            }
            return Step::Wait(busy.next_probe);
        }
        let Some(release) = inner.release.get_mut(model) else {
            return Step::Go(false);
        };
        let slot = release.next.max(now);
        release.next = slot + RELEASE_SPACING;
        release.remaining = release.remaining.saturating_sub(1);
        if release.remaining == 0 {
            inner.release.remove(model);
        }
        if slot <= now {
            Step::Go(false)
        } else {
            Step::Slot(slot)
        }
    }

    /// Waits until a request for this model may go upstream. None when the
    /// client went away first.
    pub async fn wait_ready(
        self: &Arc<Self>,
        model: &str,
        cancelled: impl Future<Output = ()>,
    ) -> Option<Ticket> {
        tokio::pin!(cancelled);
        // Counted while held, for the dashboard; the guard uncounts it however
        // the wait ends, a client that drops the request included.
        let mut held: Option<Held<'_>> = None;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (until, slot) = match self.step(model) {
                Step::Go(probe) => {
                    return Some(Ticket {
                        gate: self.clone(),
                        model: model.to_string(),
                        probe,
                    });
                }
                Step::Wait(until) => (until, false),
                Step::Slot(at) => (at, true),
            };
            if held.is_none() {
                held = Some(Held::new(self, model));
            }
            tokio::select! {
                () = tokio::time::sleep_until(until.into()) => {
                    if slot {
                        // This request's own place in the backlog.
                        return Some(Ticket {
                            gate: self.clone(),
                            model: model.to_string(),
                            probe: false,
                        });
                    }
                }
                () = &mut notified, if !slot => {}
                () = &mut cancelled => return None,
            }
        }
    }

    /// Upstream refused a request for this model as busy. Returns the log
    /// line to write, empty when there is nothing new to say.
    pub fn note_busy(
        &self,
        model: &str,
        code: &str,
        advised: Option<Duration>,
        ticket: Option<&mut Ticket>,
        tuning: &Tuning,
    ) -> String {
        let probe = ticket.as_ref().is_some_and(|ticket| ticket.probe);
        if let Some(ticket) = ticket {
            // This verdict settles the probe; dropping the ticket must not
            // hand the probe to the next request before the new wait.
            ticket.probe = false;
        }
        let code = super::quota::sanitized_error_code(code);
        let now = Instant::now();
        let mut inner = self.lock();
        inner.release.remove(model);
        let line = match inner.busy.get_mut(model) {
            Some(busy) => {
                busy.overloads += 1;
                busy.code.clone_from(&code);
                if advised.is_some() {
                    busy.advised = advised;
                }
                if probe {
                    busy.probing = false;
                    busy.wait = next_wait(Some(busy.wait), advised, tuning);
                    busy.next_probe = now + busy.wait + jitter(tuning);
                    format!(
                        "upstream still busy: model={model} code={code} probes={} next_probe_in={}s",
                        busy.probes,
                        busy.wait.as_secs()
                    )
                } else {
                    // A request already in flight when the spell began: it
                    // does not grow the wait, only keeps the next probe at
                    // least upstream's advice away.
                    let floor = now + next_wait(None, advised, tuning);
                    busy.next_probe = busy.next_probe.max(floor);
                    String::new()
                }
            }
            None => {
                let wait = next_wait(None, advised, tuning);
                inner.busy.insert(
                    model.to_string(),
                    Busy {
                        since: Timestamp::now(),
                        started: now,
                        code: code.clone(),
                        advised,
                        wait,
                        next_probe: now + wait + jitter(tuning),
                        probing: false,
                        overloads: 1,
                        probes: 0,
                        most_waiting: 0,
                    },
                );
                format!(
                    "upstream busy: model={model} code={code} advised={} wait={}s; requests for this model wait in the pool, one probe at a time",
                    advised.map_or_else(
                        || "-".to_string(),
                        |advised| format!("{}ms", advised.as_millis())
                    ),
                    wait.as_secs()
                )
            }
        };
        drop(inner);
        self.notify.notify_waiters();
        line
    }

    /// Upstream answered a request for this model with something other than
    /// busy: the spell is over. Returns the log line to write, empty when the
    /// model was not busy.
    pub fn note_answered(&self, model: &str) -> String {
        let mut inner = self.lock();
        let Some(busy) = inner.busy.remove(model) else {
            return String::new();
        };
        let now = Instant::now();
        let seconds = now.saturating_duration_since(busy.started).as_secs();
        let held = inner.waiting.get(model).copied().unwrap_or_default();
        if held > 0 {
            inner.release.insert(
                model.to_string(),
                Release {
                    next: now,
                    remaining: held,
                },
            );
        }
        inner.episodes.push_back(Episode {
            model: model.to_string(),
            since: busy.since,
            ended: Timestamp::now(),
            seconds,
            code: busy.code.clone(),
            overloads: busy.overloads,
            probes: busy.probes,
            most_waiting: busy.most_waiting,
        });
        while inner.episodes.len() > EPISODE_LIMIT {
            inner.episodes.pop_front();
        }
        drop(inner);
        self.notify.notify_waiters();
        format!(
            "upstream ready again: model={model} busy_for={seconds}s overloads={} probes={} most_waiting={}",
            busy.overloads, busy.probes, busy.most_waiting
        )
    }

    /// How long until the gate lets the next probe out for this model; zero
    /// when it is not busy or a probe may go now. A WebSocket answered busy
    /// keeps Codex's socket that long before closing it, so Codex's resend
    /// arrives when it can be sent rather than spending one of Codex's own
    /// retries on an immediate close (responses_ws.rs).
    pub fn until_probe(&self, model: &str) -> Duration {
        self.lock().busy.get(model).map_or(Duration::ZERO, |busy| {
            busy.next_probe.saturating_duration_since(Instant::now())
        })
    }

    /// Whether requests for this model are being held.
    pub fn is_busy(&self, model: &str) -> bool {
        self.lock().busy.contains_key(model)
    }

    /// The dashboard's view: the models busy now and the latest finished
    /// spells, newest first.
    pub fn view(&self) -> serde_json::Value {
        let inner = self.lock();
        let now = Instant::now();
        let mut models: Vec<serde_json::Value> = inner
            .busy
            .iter()
            .map(|(model, busy)| {
                serde_json::json!({
                    "model": model,
                    "since": busy.since,
                    "code": busy.code,
                    "advisedMs": busy.advised.map(|advised| u64::try_from(advised.as_millis()).unwrap_or(u64::MAX)),
                    "waitSeconds": busy.wait.as_secs(),
                    "nextProbeInSeconds": busy.next_probe.saturating_duration_since(now).as_secs(),
                    "probing": busy.probing,
                    "waiting": inner.waiting.get(model).copied().unwrap_or_default(),
                    "overloads": busy.overloads,
                    "probes": busy.probes,
                })
            })
            .collect();
        models.sort_by(|a, b| a["model"].as_str().cmp(&b["model"].as_str()));
        serde_json::json!({
            "models": models,
            "recent": inner.episodes.iter().rev().map(|episode| serde_json::json!({
                "model": episode.model,
                "since": episode.since,
                "ended": episode.ended,
                "seconds": episode.seconds,
                "code": episode.code,
                "overloads": episode.overloads,
                "probes": episode.probes,
                "mostWaiting": episode.most_waiting,
            })).collect::<Vec<_>>(),
        })
    }
}

impl super::app::App {
    /// Records a busy answer for the gate and logs a spell's start or a
    /// refused probe. Upstream's retry advice is read as Codex reads it
    /// (classify.rs: the verdict's server_retry_delay from the event's
    /// error headers, codex-api `sse/responses_error.rs`), so the next
    /// probe never goes sooner than upstream asked.
    pub fn note_upstream_busy(
        &self,
        model: &str,
        info: &super::response_info::ProxyResponseInfo,
        ticket: Option<&mut Ticket>,
    ) {
        let advised = super::outcome::verdict_for_terminal(info)
            .and_then(|verdict| verdict.retry_after_ms)
            .map(Duration::from_millis);
        let line = self.upstream_busy.note_busy(
            model,
            &info.terminal_error_code,
            advised,
            ticket,
            &self.tuning,
        );
        if !line.is_empty() {
            self.logger.printf(&line);
        }
    }

    /// Upstream answered a request for this model: ends a busy spell, if
    /// one is on, and logs it.
    pub fn note_upstream_answered(&self, model: &str) {
        let line = self.upstream_busy.note_answered(model);
        if !line.is_empty() {
            self.logger.printf(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tuning() -> Tuning {
        Tuning {
            overload_retry_backoff: Duration::from_millis(40),
            overload_retry_jitter: Duration::ZERO,
            upstream_busy_max_wait: Duration::from_millis(100),
            ..Tuning::default()
        }
    }

    fn never() -> impl Future<Output = ()> {
        std::future::pending()
    }

    #[test]
    fn the_wait_doubles_to_the_cap_but_never_under_upstreams_advice() {
        let tuning = Tuning::default();
        let first = next_wait(None, None, &tuning);
        assert_eq!(first, Duration::from_secs(6));
        assert_eq!(
            next_wait(None, Some(Duration::from_millis(6999)), &tuning),
            Duration::from_millis(6999)
        );
        let mut wait = first;
        for want in [12, 24, 48, 96, 120, 120] {
            wait = next_wait(Some(wait), None, &tuning);
            assert_eq!(wait, Duration::from_secs(want));
        }
        // The cap is the pool's; upstream's longer advice still wins.
        assert_eq!(
            next_wait(Some(wait), Some(Duration::from_secs(300)), &tuning),
            Duration::from_secs(300)
        );
        assert_eq!(tuning.upstream_busy_max_wait, Duration::from_secs(120));
    }

    #[test]
    fn only_the_two_overload_codes_hold_a_model() {
        assert!(upstream_busy_code("server_is_overloaded"));
        assert!(upstream_busy_code("policy_capacity_unavailable"));
        for code in ["slow_down", "server_error", "rate_limit_exceeded", ""] {
            assert!(!upstream_busy_code(code), "{code}");
        }
    }

    #[tokio::test]
    async fn a_busy_model_holds_requests_and_sends_one_probe_at_a_time() {
        let gate = Arc::new(UpstreamBusy::default());
        let tuning = tuning();
        // Nothing busy: straight through, not a probe.
        let ticket = gate.wait_ready("m", never()).await;
        assert!(ticket.as_ref().is_some_and(|ticket| !ticket.is_probe()));
        drop(ticket);
        assert!(
            !gate
                .note_busy("m", "server_is_overloaded", None, None, &tuning)
                .is_empty()
        );
        assert!(gate.is_busy("m"));
        // Another model is not held.
        let other = gate.wait_ready("other", never()).await;
        assert!(other.is_some_and(|ticket| !ticket.is_probe()));

        let started = Instant::now();
        let mut probe = gate.wait_ready("m", never()).await.expect("probe");
        assert!(probe.is_probe());
        assert!(started.elapsed() >= Duration::from_millis(40));
        // While the probe is out, nobody else goes.
        let held =
            tokio::time::timeout(Duration::from_millis(150), gate.wait_ready("m", never())).await;
        assert!(held.is_err(), "a second request went out during the probe");
        // Refused again: the wait doubles.
        let line = gate.note_busy("m", "server_is_overloaded", None, Some(&mut probe), &tuning);
        assert!(line.starts_with("upstream still busy"), "{line}");
        drop(probe);
        let started = Instant::now();
        let probe = gate.wait_ready("m", never()).await.expect("second probe");
        assert!(probe.is_probe());
        assert!(started.elapsed() >= Duration::from_millis(70));
        assert!(gate.note_answered("m").starts_with("upstream ready again"));
        drop(probe);
        assert!(!gate.is_busy("m"));
        let view = gate.view();
        assert_eq!(view["models"].as_array().map(Vec::len), Some(0));
        assert_eq!(view["recent"][0]["model"], "m");
        assert_eq!(view["recent"][0]["overloads"], 2);
        assert_eq!(view["recent"][0]["probes"], 2);
    }

    #[tokio::test]
    async fn a_probe_given_back_without_a_verdict_lets_the_next_request_probe() {
        let gate = Arc::new(UpstreamBusy::default());
        let tuning = Tuning {
            overload_retry_backoff: Duration::from_millis(10),
            ..tuning()
        };
        gate.note_busy("m", "server_is_overloaded", None, None, &tuning);
        let probe = gate.wait_ready("m", never()).await.expect("probe");
        assert!(probe.is_probe());
        drop(probe);
        let next = tokio::time::timeout(Duration::from_millis(500), gate.wait_ready("m", never()))
            .await
            .ok()
            .flatten();
        assert!(next.is_some_and(|ticket| ticket.is_probe()));
    }

    #[tokio::test]
    async fn the_held_requests_leave_spaced_apart_and_later_traffic_is_not_paced() {
        let gate = Arc::new(UpstreamBusy::default());
        let tuning = Tuning {
            overload_retry_backoff: Duration::from_secs(60),
            ..tuning()
        };
        gate.note_busy("m", "server_is_overloaded", None, None, &tuning);
        let mut held = Vec::new();
        for _ in 0..3 {
            let gate = gate.clone();
            held.push(tokio::spawn(async move {
                gate.wait_ready("m", never()).await.map(|_| Instant::now())
            }));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(gate.view()["models"][0]["waiting"], 3);
        let opened = Instant::now();
        gate.note_answered("m");
        let mut left = Vec::new();
        for task in held {
            left.push(task.await.ok().flatten().expect("released"));
        }
        left.sort();
        assert!(left[0].duration_since(opened) < Duration::from_millis(200));
        assert!(left[2].duration_since(opened) >= RELEASE_SPACING * 2 - Duration::from_millis(50));
        // The backlog is gone: the next requests go at once.
        let started = Instant::now();
        for _ in 0..3 {
            assert!(gate.wait_ready("m", never()).await.is_some());
        }
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn a_client_that_leaves_stops_waiting() {
        let gate = Arc::new(UpstreamBusy::default());
        gate.note_busy("m", "server_is_overloaded", None, None, &Tuning::default());
        let ticket = gate
            .wait_ready("m", tokio::time::sleep(Duration::from_millis(20)))
            .await;
        assert!(ticket.is_none());
        assert_eq!(gate.view()["models"][0]["waiting"], 0);
    }

    #[test]
    fn a_request_in_flight_when_the_spell_began_does_not_grow_the_wait() {
        let gate = UpstreamBusy::default();
        let tuning = Tuning::default();
        gate.note_busy("m", "server_is_overloaded", None, None, &tuning);
        let line = gate.note_busy(
            "m",
            "server_is_overloaded",
            Some(Duration::from_millis(6999)),
            None,
            &tuning,
        );
        assert!(line.is_empty());
        let view = gate.view();
        assert_eq!(view["models"][0]["waitSeconds"], 6);
        assert_eq!(view["models"][0]["overloads"], 2);
        assert_eq!(view["models"][0]["advisedMs"], 6999);
    }
}

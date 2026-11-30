//! 6.2 steps 1 to 4: snapshot, subscriptions, resubscribe on a managed-set change, backoff and
//! reconcile on Lost or Closed. Runs on the main thread; work is handed to `dispatch`.
use crate::dispatch::{dispatch, Shared, Transition};
use hd_herdr::{AgentStatus, Event, EventStream, HerdrError, StreamItem, Subscription};
use hd_manifest as hm;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

const LIFECYCLE: [&str; 5] = ["pane.created", "pane.closed", "pane.exited", "pane.agent_detected", "tab.closed"];
const POLL: Duration = Duration::from_millis(500);
const DEBOUNCE: Duration = Duration::from_millis(300);
const PERIODIC: Duration = Duration::from_secs(60);
const BACKOFF_CAP: Duration = Duration::from_secs(30);
const HEALTHY: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cached {
    agent: String,
    status: AgentStatus,
    seq: u64,
}

pub struct EventLoop {
    sh: Arc<Shared>,
    stop: &'static AtomicBool,
    backoff_min: Duration,
    backoff: Duration,
    /// pane -> last known state, kept across a lost connection (that is what reconcile diffs against).
    cache: HashMap<String, Cached>,
    /// pane -> agent, the managed set as of the last snapshot.
    managed: BTreeMap<String, String>,
    subscribed: BTreeSet<String>,
    stream: Option<EventStream>,
    connected_at: Instant,
    dirty_since: Option<Instant>,
    last_refresh: Instant,
    last_mtimes: Vec<Option<SystemTime>>,
    names: Vec<String>,
}

fn mtime(p: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl EventLoop {
    pub fn new(sh: Arc<Shared>, stop: &'static AtomicBool, backoff_min: Duration) -> Self {
        EventLoop {
            sh,
            stop,
            backoff_min,
            backoff: backoff_min,
            cache: HashMap::new(),
            managed: BTreeMap::new(),
            subscribed: BTreeSet::new(),
            stream: None,
            connected_at: Instant::now(),
            dirty_since: None,
            last_refresh: Instant::now(),
            last_mtimes: Vec::new(),
            names: Vec::new(),
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn nap(&self, d: Duration) {
        let t0 = Instant::now();
        while t0.elapsed() < d && !self.stopped() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn mtimes(&self) -> Vec<Option<SystemTime>> {
        vec![mtime(&self.sh.rc.state_json), mtime(&self.sh.rc.config_path)]
    }

    pub fn run(&mut self) {
        let mut first = true;
        while !self.stopped() {
            if self.stream.is_none() {
                self.connect(first);
                first = false;
                continue;
            }
            let item = self.stream.as_mut().and_then(|s| s.next_timeout(POLL));
            match item {
                Some(StreamItem::Event(e)) => self.on_event(e),
                Some(StreamItem::Lost) => self.lost("events_lost".into()),
                Some(StreamItem::Closed(why)) => self.lost(format!("closed: {why}")),
                None => {}
            }
            self.housekeeping();
        }
    }

    fn lost(&mut self, why: String) {
        self.sh.log.msg(&format!("lost the event stream ({why}), reconnecting"));
        self.stream = None;
        self.subscribed.clear();
        if self.connected_at.elapsed() >= HEALTHY {
            self.backoff = self.backoff_min;
        }
    }

    /// Reconnect loop. The very first attempt at startup is immediate; after a loss the delay is
    /// 0.5, 1, 2, 4 ... up to 30 s, doubling again if the last connection did not last.
    fn connect(&mut self, startup: bool) {
        let mut delay = if startup { Duration::ZERO } else { self.backoff };
        while !self.stopped() {
            self.nap(delay);
            if self.stopped() {
                return;
            }
            match self.refresh() {
                Ok(()) => {
                    self.connected_at = Instant::now();
                    return;
                }
                Err(e) => {
                    self.backoff = (self.backoff.max(self.backoff_min) * 2).min(BACKOFF_CAP);
                    delay = self.backoff;
                    self.sh.log.msg(&format!("refresh failed: {e}; retry in {:.1}s", delay.as_secs_f64()));
                }
            }
        }
    }

    fn housekeeping(&mut self) {
        let now = self.mtimes();
        if now != self.last_mtimes {
            if !self.last_mtimes.is_empty() {
                self.dirty_since.get_or_insert_with(Instant::now);
            }
            self.last_mtimes = now;
        }
        if self.last_refresh.elapsed() >= PERIODIC {
            self.dirty_since.get_or_insert_with(Instant::now);
        }
        if self.dirty_since.is_some_and(|t| t.elapsed() >= DEBOUNCE) {
            self.dirty_since = None;
            if let Err(e) = self.refresh() {
                self.sh.log.msg(&format!("refresh failed: {e}"));
                if e.is_transport() {
                    self.lost(format!("refresh: {e}"));
                }
            }
        }
    }

    fn on_event(&mut self, e: Event) {
        if e.kind == "pane.agent_status_changed" {
            let (Some(pane), Some(status)) = (e.pane_id.clone(), e.agent_status) else {
                self.sh.log.msg("ignored a status event without pane or status");
                return;
            };
            let Some(agent) = self.managed.get(&pane).cloned() else {
                self.dirty_since.get_or_insert_with(Instant::now);
                return;
            };
            // events carry no state_change_seq (F6): 0 = unknown, so the next snapshot adopts its seq
            // without reading the gap as a missed transition
            self.cache.insert(pane.clone(), Cached { agent: agent.clone(), status, seq: 0 });
            dispatch(&self.sh, Transition { agent, pane_id: pane, status, origin: "event" });
        } else if LIFECYCLE.contains(&e.kind.as_str()) {
            self.dirty_since.get_or_insert_with(Instant::now);
        }
    }

    /// Drain what is already buffered on the stream (non-blocking). Returns how many events.
    fn drain(&mut self, old: Option<&mut EventStream>) -> usize {
        let mut n = 0;
        let mut items = Vec::new();
        let s = match old {
            Some(s) => Some(s),
            None => self.stream.as_mut(),
        };
        if let Some(s) = s {
            while let Some(it) = s.next_timeout(Duration::ZERO) {
                let end = !matches!(it, StreamItem::Event(_));
                items.push(it);
                if end {
                    break;
                }
            }
        }
        for it in items {
            if let StreamItem::Event(e) = it {
                n += 1;
                self.on_event(e);
            }
        }
        n
    }

    fn declared_names(&mut self) -> Vec<String> {
        match hm::read_manifest(&self.sh.rc.config_path) {
            Ok(m) => self.names = m.agents().into_iter().map(|a| a.name).collect(),
            Err(e) => self.sh.log.msg(&format!("manifest unreadable, keeping the previous agent list: {}", e.to_string().lines().next().unwrap_or(""))),
        }
        self.names.clone()
    }

    /// session.snapshot reduced to the managed panes: state.json `pane_id`, else the agent of that name.
    fn snapshot(&mut self) -> Result<BTreeMap<String, Cached>, HerdrError> {
        let snap = self.sh.client.session_snapshot()?;
        let names = self.declared_names();
        let st = hd_plan::load_state(&self.sh.rc.state_json).ok().flatten();
        let by_pane: HashMap<&str, (AgentStatus, u64)> = snap
            .agents
            .iter()
            .map(|a| (a.pane_id.as_str(), (a.agent_status, a.state_change_seq)))
            .chain(snap.panes.iter().map(|p| (p.pane_id.as_str(), (p.agent_status, 0))))
            .fold(HashMap::new(), |mut m, (k, v)| {
                m.entry(k).or_insert(v);
                m
            });
        let by_name: HashMap<&str, &str> =
            snap.agents.iter().filter_map(|a| a.name.as_deref().map(|n| (n, a.pane_id.as_str()))).collect();
        let mut out = BTreeMap::new();
        for name in names {
            let rec_pane = st
                .as_ref()
                .and_then(|s| s.agent(&name))
                .and_then(|r| r.get("pane_id"))
                .and_then(|p| p.as_str())
                .filter(|p| by_pane.contains_key(p))
                .map(String::from);
            let pane = rec_pane.or_else(|| by_name.get(name.as_str()).map(|p| p.to_string()));
            if let Some(p) = pane {
                if let Some((status, seq)) = by_pane.get(p.as_str()) {
                    out.insert(p, Cached { agent: name, status: *status, seq: *seq });
                }
            }
        }
        Ok(out)
    }

    fn subscriptions(set: &BTreeSet<String>) -> Vec<Subscription> {
        let mut v: Vec<Subscription> = LIFECYCLE.iter().map(|k| Subscription::new(k)).collect();
        v.extend(set.iter().map(|p| Subscription::agent_status_changed(p)));
        v
    }

    /// Snapshot, (re)subscribe when the managed set differs, snapshot again to reconcile, repeat while
    /// events arrive during it. The new subscription is acked before the old stream is dropped.
    pub fn refresh(&mut self) -> Result<(), HerdrError> {
        self.last_refresh = Instant::now();
        let mut rounds = 0;
        loop {
            rounds += 1;
            self.drain(None);
            let snap = self.snapshot()?;
            let set: BTreeSet<String> = snap.keys().cloned().collect();
            if self.stream.is_none() || set != self.subscribed {
                let resub = self.stream.is_some();
                match self.sh.client.subscribe(&Self::subscriptions(&set)) {
                    Ok(new) => {
                        let mut old = self.stream.replace(new);
                        self.sh.log.msg(&format!(
                            "{} {} pane(s): {}",
                            if resub { "resubscribed" } else { "subscribed" },
                            set.len(),
                            snap.values().map(|c| c.agent.as_str()).collect::<Vec<_>>().join(",")
                        ));
                        self.subscribed = set;
                        self.managed = snap.iter().map(|(p, c)| (p.clone(), c.agent.clone())).collect();
                        if let Some(o) = old.as_mut() {
                            self.drain(Some(o));
                        }
                    }
                    Err(e) if e.is_not_found() && rounds < 5 => {
                        self.sh.log.msg(&format!("subscribe rejected ({e}), re-snapshot"));
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            let snap2 = self.snapshot()?;
            let set2: BTreeSet<String> = snap2.keys().cloned().collect();
            if set2 != self.subscribed && rounds < 5 {
                continue;
            }
            self.managed = snap2.iter().map(|(p, c)| (p.clone(), c.agent.clone())).collect();
            self.reconcile(snap2);
            if self.drain(None) == 0 || rounds >= 5 {
                return Ok(());
            }
        }
    }

    /// Compare a snapshot with the cache and synthesize the transitions that were missed.
    fn reconcile(&mut self, snap: BTreeMap<String, Cached>) {
        self.cache.retain(|p, _| snap.contains_key(p));
        for (pane, now) in snap {
            let origin = match self.cache.get(&pane) {
                None => Some("initial"),
                Some(old) if old.status != now.status => Some("synthesized"),
                Some(old) if old.seq != now.seq && old.seq != 0 && now.status != AgentStatus::Working => Some("synthesized"),
                Some(_) => None,
            };
            self.cache.insert(pane.clone(), now.clone());
            let Some(origin) = origin else { continue };
            // a pane seen for the first time only needs attention when someone is waiting on it
            if origin == "initial" && now.status != AgentStatus::Blocked {
                continue;
            }
            self.sh.log.msg(&format!("reconcile {}: now {} ({origin})", now.agent, now.status));
            dispatch(&self.sh, Transition { agent: now.agent, pane_id: pane, status: now.status, origin });
        }
    }
}

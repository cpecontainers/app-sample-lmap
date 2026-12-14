//! The measurement agent: when each schedule is due, what it runs, and
//! what it reports, all read from and written to the `Device.LMAP.` tree.
//!
//! A schedule runs when its Start event occurs, plus a delay drawn from
//! the event's RandomnessSpread, which is what spreads a fleet given one
//! policy across a window. Its actions run one after another, whatever
//! the ExecutionMode: they are the gateway's own diagnostics, and a
//! gateway runs one at a time. Each invocation writes one Report, with a
//! Result per action that ran. A task says what it measures by a
//! Registry entry, one of [`CAPACITY`], [`DOWNLOAD`] or [`UPLOAD`], and
//! how by its options, with the action's options added after them.

use crate::diag::{Outcome, Plan, Test};
use crate::time;
use crate::timing::{self, Calendar, Timing};
use std::collections::{HashMap, HashSet};
use usp::tree::Tree;

/// TR-471 maximum IP-layer capacity. Options: `server`, `direction`
/// (`downstream` or `upstream`), `duration` (seconds, 5 to 60).
pub const CAPACITY: &str = "urn:cpecontainers-io:lmap:tr471-ip-capacity";
/// TR-143 DownloadDiagnostics. Option: `url`.
pub const DOWNLOAD: &str = "urn:cpecontainers-io:lmap:tr143-download";
/// TR-143 UploadDiagnostics. Options: `url`, `bytes`.
pub const UPLOAD: &str = "urn:cpecontainers-io:lmap:tr143-upload";

/// Reports kept; the oldest is deleted first.
pub const KEEP_REPORTS: usize = 32;

const AGENTS: &str = "Device.LMAP.MeasurementAgent.";

/// A reference parameter's value as an object path with its trailing dot.
fn reference(v: &str) -> String {
    let v = v.trim();
    if v.is_empty() || v.ends_with('.') {
        v.to_string()
    } else {
        format!("{v}.")
    }
}

fn list(v: &str) -> Vec<&str> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// RFC 8193 match patterns: `*` for any run of characters, `?` for one.
fn glob(pattern: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pattern.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = si;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// How an event occurs, from its object and its timer.
pub fn timing(tree: &Tree, event: &str) -> Result<Timing, String> {
    if !tree.exists(event) {
        return Err(format!("{event} does not exist"));
    }
    if tree.value(event, "Enable") != "true" {
        return Ok(Timing::Never);
    }
    let at = |o: &str, n: &str| time::parse_us(tree.value(o, n)).map(|us| us / 1_000_000);
    Ok(match tree.value(event, "Type") {
        "PeriodicTiming" => {
            let o = format!("{event}PeriodicTimer.");
            Timing::Periodic {
                start: at(&o, "StartTime"),
                end: at(&o, "EndTime"),
                interval: tree.value(&o, "Interval").parse().unwrap_or(0),
            }
        }
        "CalendarTiming" => {
            let o = format!("{event}CalendarTimer.");
            let v = |n| tree.value(&o, n);
            let offset = (v("EnableScheduleTimezoneOffset") == "true")
                .then(|| v("ScheduleTimezoneOffset").parse().unwrap_or(0));
            Timing::Calendar(Calendar::parse(
                v("StartTime"),
                v("EndTime"),
                v("ScheduleMonths"),
                v("ScheduleDaysOfMonth"),
                v("ScheduleDaysOfWeek"),
                v("ScheduleHoursOfDay"),
                v("ScheduleMinutesOfHour"),
                v("ScheduleSecondsOfMinute"),
                offset,
            )?)
        }
        "OneOffTiming" => at(&format!("{event}OneOff."), "StartTime")
            .map(Timing::OneOff)
            .unwrap_or(Timing::Never),
        "Immediate" | "Startup" => Timing::Once,
        _ => Timing::Never,
    })
}

/// Everything about a schedule that decides when it next runs.
fn fingerprint(tree: &Tree, ma: &str, schedule: &str) -> String {
    let event = reference(tree.value(schedule, "Start"));
    let mut f = format!(
        "{}|{}|{event}",
        tree.value(ma, "Enable"),
        tree.value(schedule, "Enable")
    );
    for (k, v) in tree.values() {
        if k.starts_with(&event) && !event.is_empty() {
            f.push('|');
            f.push_str(&k);
            f.push('=');
            f.push_str(&v);
        }
    }
    f
}

#[derive(Debug, Clone, PartialEq)]
struct Due {
    fingerprint: String,
    /// When the event occurred, before the random delay.
    event_time: u64,
    fire_at: u64,
}

/// One action, as it was when its schedule started.
#[derive(Debug, Clone)]
pub struct Step {
    pub path: String,
    pub name: String,
    pub task_name: String,
    pub test: Result<(Test, Plan), String>,
    pub options: Vec<(String, String)>,
    pub tags: Vec<String>,
    pub idle_interface: String,
    pub idle_kbps: u64,
}

/// A schedule's run, from its start until its report is written.
#[derive(Debug)]
pub struct Invocation {
    pub ma: String,
    pub schedule: String,
    pub name: String,
    pub event: String,
    pub event_time: u64,
    /// When the schedule's Duration or End stops what is left.
    pub deadline: Option<u64>,
    pub steps: Vec<Step>,
}

/// What happened to one step.
pub struct Done {
    pub started: u64,
    pub ended: u64,
    pub outcome: Outcome,
}

#[derive(Default)]
pub struct Agent {
    dues: HashMap<String, Option<Due>>,
    /// Immediate and Startup events that have fired, by path.
    fired: HashSet<String>,
    seen: Option<u64>,
    /// Agents enabled, so LastStarted is written when one becomes so.
    running: HashSet<String>,
}

/// USP status codes for a result: 0 for success, as RFC 8193 has it, and
/// a code of this agent's for each way a test fails.
pub fn status_code(status: &str) -> i32 {
    match status {
        "Complete" => 0,
        "Unsupported" => 2,
        "NotConfigured" => 3,
        "Refused" => 4,
        "Timeout" => 5,
        "Busy" => 6,
        "Error" => 7,
        "Stopped" => 8,
        // The firmware's own error states, such as Error_RejectedByRemote.
        _ => 1,
    }
}

/// The test an action's task and options describe.
fn test_for(registry: &[String], options: &[(String, String)]) -> Result<(Test, Plan), String> {
    let opt = |n: &str| {
        options
            .iter()
            .rev()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let mut plan = Plan {
        capacity_server: String::new(),
        download_url: String::new(),
        upload_url: String::new(),
        upload_bytes: 10_000_000,
        duration: 10,
    };
    let number = |n: &str, lo: u64, hi: u64, default: u64| -> Result<u64, String> {
        match opt(n).as_str() {
            "" => Ok(default),
            v => v
                .parse()
                .ok()
                .filter(|x| (lo..=hi).contains(x))
                .ok_or(format!("option {n} is {lo} to {hi}")),
        }
    };
    if registry.iter().any(|r| r == CAPACITY) {
        plan.capacity_server = opt("server");
        plan.duration = number("duration", 5, 60, 10)?;
        let test = match opt("direction").as_str() {
            "" | "downstream" => Test::CapacityDown,
            "upstream" => Test::CapacityUp,
            _ => return Err("option direction is downstream or upstream".into()),
        };
        return Ok((test, plan));
    }
    if registry.iter().any(|r| r == DOWNLOAD) {
        plan.download_url = opt("url");
        return Ok((Test::Download, plan));
    }
    if registry.iter().any(|r| r == UPLOAD) {
        plan.upload_url = opt("url");
        plan.upload_bytes = number("bytes", 1, 1_000_000_000, 10_000_000)?;
        return Ok((Test::Upload, plan));
    }
    Err(format!(
        "no registry entry this agent runs ({CAPACITY}, {DOWNLOAD}, {UPLOAD})"
    ))
}

/// Enabled options of an object's Option table, in their Order.
fn options(tree: &Tree, object: &str) -> Vec<(String, String)> {
    let mut rows: Vec<(u64, String, String)> = tree
        .rows(&format!("{object}Option."))
        .iter()
        .filter(|r| tree.value(r, "Enable") == "true")
        .map(|r| {
            (
                tree.value(r, "Order").parse().unwrap_or(0),
                tree.value(r, "Name").to_string(),
                tree.value(r, "Value").to_string(),
            )
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    rows.into_iter().map(|(_, k, v)| (k, v)).collect()
}

pub enum Start {
    Run(Invocation),
    Suppressed,
    /// The schedule is gone or no longer runs.
    Nothing,
}

impl Agent {
    /// Whether the tree changed since this agent last read it.
    pub fn changed(&self, tree: &Tree) -> bool {
        self.seen != Some(tree.generation())
    }

    /// Works out when each schedule is next due. A schedule whose timing
    /// is unchanged keeps the time already drawn for it.
    pub fn refresh(&mut self, tree: &mut Tree, now: u64) {
        self.seen = Some(tree.generation());
        let mut live = HashSet::new();
        for ma in tree.rows(AGENTS) {
            let on = tree.value(&ma, "Enable") == "true";
            if on && self.running.insert(ma.clone()) {
                tree.set(&ma, "LastStarted", time::format(now));
            } else if !on {
                self.running.remove(&ma);
            }
            for schedule in tree.rows(&format!("{ma}Schedule.")) {
                live.insert(schedule.clone());
                let fp = fingerprint(tree, &ma, &schedule);
                if let Some(Some(d)) = self.dues.get(&schedule) {
                    if d.fingerprint == fp {
                        continue;
                    }
                }
                let due = self.next_due(tree, &ma, &schedule, now, fp);
                let state = match (tree.value(&schedule, "Enable") == "true" && on, &due) {
                    (false, _) => "Disabled",
                    _ => "Enabled",
                };
                tree.set(&schedule, "State", state);
                self.dues.insert(schedule, due);
            }
        }
        self.dues.retain(|k, _| live.contains(k));
    }

    fn next_due(
        &self,
        tree: &Tree,
        ma: &str,
        schedule: &str,
        from: u64,
        fingerprint: String,
    ) -> Option<Due> {
        if tree.value(ma, "Enable") != "true" || tree.value(schedule, "Enable") != "true" {
            return None;
        }
        let event = reference(tree.value(schedule, "Start"));
        let t = timing(tree, &event).ok()?;
        if t == Timing::Once && self.fired.contains(&event) {
            return None;
        }
        let event_time = t.next(from)?;
        let spread = tree
            .value(&event, "RandomnessSpread")
            .parse::<u64>()
            .unwrap_or(0);
        Some(Due {
            fingerprint,
            event_time,
            fire_at: event_time + timing::spread(spread),
        })
    }

    /// The schedule due soonest at `now`, if any is.
    pub fn due(&self, now: u64) -> Option<String> {
        self.dues
            .iter()
            .filter_map(|(k, d)| d.as_ref().map(|d| (d.fire_at, k)))
            .filter(|(t, _)| *t <= now)
            .min()
            .map(|(_, k)| k.clone())
    }

    /// When a schedule next runs.
    pub fn next_run(&self, schedule: &str) -> Option<u64> {
        self.dues.get(schedule)?.as_ref().map(|d| d.fire_at)
    }

    /// Starts a due schedule: it runs, or is counted as suppressed.
    pub fn start(&mut self, tree: &mut Tree, schedule: &str, now: u64) -> Start {
        let Some(Some(due)) = self.dues.get(schedule).cloned() else {
            return Start::Nothing;
        };
        let Some(ma) = tree
            .rows(AGENTS)
            .into_iter()
            .find(|ma| schedule.starts_with(ma.as_str()))
        else {
            return Start::Nothing;
        };
        let event = reference(tree.value(schedule, "Start"));
        if timing(tree, &event) == Ok(Timing::Once) {
            self.fired.insert(event.clone());
        }
        let tags = list(tree.value(schedule, "SuppressionTags"))
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        if suppression(tree, &ma, &tags, now).is_some() {
            bump(tree, &format!("{schedule}Stats."), "Suppressions");
            tree.set(schedule, "State", "Suppressed");
            self.reschedule(tree, &ma, schedule, due.event_time + 1, now);
            return Start::Suppressed;
        }
        let mut actions: Vec<(u64, String)> = tree
            .rows(&format!("{schedule}Action."))
            .into_iter()
            .filter(|a| tree.value(a, "Enable") == "true")
            .map(|a| (tree.value(&a, "Order").parse().unwrap_or(0), a))
            .collect();
        actions.sort();
        let mut steps = Vec::new();
        for (_, action) in actions {
            let action_tags: Vec<String> = list(tree.value(&action, "SuppressionTags"))
                .into_iter()
                .map(String::from)
                .collect();
            if !action_tags.is_empty() && suppression(tree, &ma, &action_tags, now).is_some() {
                bump(tree, &format!("{action}Stats."), "Suppressions");
                continue;
            }
            let task = reference(tree.value(&action, "Task"));
            let task_ok =
                !task.is_empty() && tree.exists(&task) && tree.value(&task, "Enable") == "true";
            let registry: Vec<String> = tree
                .rows(&format!("{task}Registry."))
                .iter()
                .filter(|r| tree.value(r, "Enable") == "true")
                .map(|r| tree.value(r, "RegistryEntry").to_string())
                .collect();
            let mut opts = options(tree, &task);
            opts.extend(options(tree, &action));
            let test = if task_ok {
                test_for(&registry, &opts)
            } else {
                Err(format!("Task {task} is missing or disabled"))
            };
            let opt = |n: &str| {
                opts.iter()
                    .rev()
                    .find(|(k, _)| k == n)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default()
            };
            let mut tags: Vec<String> = Vec::new();
            for o in [task.as_str(), schedule, action.as_str()] {
                tags.extend(list(tree.value(o, "Tags")).into_iter().map(String::from));
            }
            steps.push(Step {
                name: tree.value(&action, "Alias").to_string(),
                task_name: tree.value(&task, "Name").to_string(),
                idle_interface: opt("idle-interface"),
                idle_kbps: opt("idle-kbps").parse().unwrap_or(2000),
                path: action,
                test,
                options: opts,
                tags,
            });
        }
        let duration: u64 = tree.value(schedule, "Duration").parse().unwrap_or(0);
        let end = reference(tree.value(schedule, "End"));
        let end_at = timing(tree, &end).ok().and_then(|t| t.next(now + 1));
        let deadline = [(duration > 0).then_some(now + duration), end_at]
            .into_iter()
            .flatten()
            .min();
        tree.set(schedule, "State", "Running");
        tree.set(schedule, "LastInvocation", time::format(now));
        for s in &steps {
            tree.set(&s.path, "State", "Running");
        }
        Start::Run(Invocation {
            name: tree.value(schedule, "Name").to_string(),
            ma,
            schedule: schedule.to_string(),
            event,
            event_time: due.event_time,
            deadline,
            steps,
        })
    }

    fn reschedule(&mut self, tree: &Tree, ma: &str, schedule: &str, from: u64, now: u64) -> bool {
        let fp = fingerprint(tree, ma, schedule);
        let next = self.next_due(tree, ma, schedule, from, fp.clone());
        // An occurrence that passed while the schedule ran was missed.
        let overlapped = next.as_ref().is_some_and(|d| d.event_time < now);
        let next = if overlapped {
            self.next_due(tree, ma, schedule, now, fp)
        } else {
            next
        };
        self.dues.insert(schedule.to_string(), next);
        overlapped
    }

    /// Records a run: each action's state and statistics, the schedule's,
    /// and a Report. Returns the Report's path and any old reports deleted
    /// to make room.
    pub fn finish(
        &mut self,
        tree: &mut Tree,
        inv: &Invocation,
        done: &[Done],
        now: u64,
    ) -> (Option<String>, Vec<String>) {
        let mut failed = false;
        for (step, d) in inv.steps.iter().zip(done) {
            let code = status_code(&d.outcome.status);
            failed |= code != 0;
            bump(tree, &format!("{}Stats.", step.path), "Invocations");
            tree.set(&step.path, "LastInvocation", time::format(d.started));
            let message = match &d.outcome.detail {
                Some(why) => format!("{}: {why}", d.outcome.status),
                None => d.outcome.status.clone(),
            };
            if code == 0 {
                tree.set(
                    &step.path,
                    "LastSuccessfulCompletion",
                    time::format(d.ended),
                );
                tree.set(&step.path, "LastSuccessfulStatusCode", "0");
                tree.set(&step.path, "LastSuccessfulMessage", message);
            } else {
                bump(tree, &format!("{}Stats.", step.path), "Failures");
                tree.set(&step.path, "LastFailedCompletion", time::format(d.ended));
                tree.set(&step.path, "LastFailedStatusCode", code.to_string());
                tree.set(&step.path, "LastFailedMessage", message);
            }
        }
        for step in &inv.steps {
            if tree.exists(&step.path) {
                tree.set(&step.path, "State", "Enabled");
            }
        }
        let stats = format!("{}Stats.", inv.schedule);
        if tree.exists(&inv.schedule) {
            bump(tree, &stats, "Invocations");
            if failed {
                bump(tree, &stats, "Failures");
            }
            tree.set(&inv.schedule, "State", "Enabled");
            if self.reschedule(tree, &inv.ma, &inv.schedule, inv.event_time + 1, now) {
                bump(tree, &stats, "Overlaps");
            }
        }
        let report = self.report(tree, inv, done, now);
        let mut deleted = Vec::new();
        let reports = tree.rows("Device.LMAP.Report.");
        for old in reports
            .iter()
            .take(reports.len().saturating_sub(KEEP_REPORTS))
        {
            tree.delete(old);
            deleted.push(old.clone());
        }
        (report, deleted)
    }

    fn report(&self, tree: &mut Tree, inv: &Invocation, done: &[Done], now: u64) -> Option<String> {
        let ma = inv.ma.as_str();
        let pick = |use_it: &str, value: &str| {
            if tree.value(ma, use_it) == "true" {
                tree.value(ma, value).to_string()
            } else {
                String::new()
            }
        };
        let agent = pick("UseAgentIdentifierInReports", "Identifier");
        let group = pick("UseGroupIdentifierInReports", "GroupIdentifier");
        let point = pick("UseMeasurementPointInReports", "MeasurementPoint");
        let cycle: u64 = tree.value(&inv.event, "CycleInterval").parse().unwrap_or(0);
        let report = tree.add(
            "Device.LMAP.Report.",
            &[
                ("ReportDate", &time::format(now)),
                ("AgentIdentifier", &agent),
                ("GroupIdentifier", &group),
                ("MeasurementPoint", &point),
            ],
        )?;
        for (step, d) in inv.steps.iter().zip(done) {
            let o = &d.outcome;
            let result = tree.add(
                &format!("{report}Result."),
                &[
                    ("TaskName", &step.task_name),
                    ("ScheduleName", &inv.name),
                    ("ActionName", &step.name),
                    ("EventTime", &time::format(inv.event_time)),
                    ("StartTime", &time::format(d.started)),
                    ("EndTime", &time::format(d.ended)),
                    ("CycleNumber", &timing::cycle_number(inv.event_time, cycle)),
                    ("Status", &status_code(&o.status).to_string()),
                    ("Tags", &step.tags.join(",")),
                ],
            )?;
            for (i, (k, v)) in step.options.iter().enumerate() {
                tree.add(
                    &format!("{result}Option."),
                    &[("Order", &(i + 1).to_string()), ("Name", k), ("Value", v)],
                );
            }
            let (labels, values) = columns(o);
            let table = tree.add(
                &format!("{result}ReportTable."),
                &[("ColumnLabels", &labels)],
            )?;
            tree.add(&format!("{table}ResultRow."), &[("Values", &values)]);
        }
        Some(report)
    }
}

/// A result's columns and its one row. A value cannot hold a comma, so a
/// comma in a reason is written as a semicolon.
pub fn columns(o: &Outcome) -> (String, String) {
    let clean = |s: &str| s.replace(',', ";");
    let mbps = o.mbps.map(|m| format!("{m:.2}")).unwrap_or_default();
    let ms = o.ms.map(|m| m.to_string()).unwrap_or_default();
    let detail = clean(o.detail.as_deref().unwrap_or(""));
    let status = clean(&o.status);
    match o.test {
        Test::CapacityDown | Test::CapacityUp => (
            "status,mbps,loss-ratio,milliseconds,detail".into(),
            format!(
                "{status},{mbps},{},{ms},{detail}",
                o.loss.as_deref().unwrap_or("")
            ),
        ),
        Test::Download | Test::Upload => (
            "status,mbps,bytes,milliseconds,detail".into(),
            format!(
                "{status},{mbps},{},{ms},{detail}",
                o.bytes.map(|b| b.to_string()).unwrap_or_default()
            ),
        ),
    }
}

fn bump(tree: &mut Tree, object: &str, name: &'static str) {
    let n: u64 = tree.value(object, name).parse().unwrap_or(0);
    tree.set(object, name, (n + 1).to_string());
}

/// The first active suppression that matches any of `tags`, and whether
/// it stops a running schedule. Its Start and End are honoured when they
/// name one-off or immediate events; one naming a periodic or calendar
/// event never starts, or never ends, the suppression.
pub fn suppression(tree: &Tree, ma: &str, tags: &[String], now: u64) -> Option<bool> {
    for instruction in tree.rows(&format!("{ma}Instruction.")) {
        if tree.value(&instruction, "Enable") != "true" {
            continue;
        }
        for s in tree.rows(&format!("{instruction}MeasurementSuppression.")) {
            if !suppression_active(tree, &s, now) {
                continue;
            }
            let patterns = list(tree.value(&s, "SuppressionMatch"));
            // A suppression with no patterns suppresses every schedule.
            let hit =
                patterns.is_empty() || patterns.iter().any(|p| tags.iter().any(|t| glob(p, t)));
            if hit {
                return Some(tree.value(&s, "StopRunning") == "true");
            }
        }
    }
    None
}

fn suppression_active(tree: &Tree, s: &str, now: u64) -> bool {
    if tree.value(s, "Enable") != "true" {
        return false;
    }
    let when = |name| {
        let event = reference(tree.value(s, name));
        if event.is_empty() {
            return None;
        }
        Some(match timing(tree, &event) {
            Ok(Timing::OneOff(t)) => Some(t),
            Ok(Timing::Once) => Some(0),
            _ => None,
        })
    };
    let started = match when("Start") {
        None => true,
        Some(Some(t)) => t <= now,
        Some(None) => false,
    };
    let ended = match when("End") {
        None => false,
        Some(Some(t)) => t <= now,
        Some(None) => false,
    };
    started && !ended
}

/// Writes each suppression's State and returns whether any changed.
pub fn suppression_states(tree: &mut Tree, now: u64) {
    for ma in tree.rows(AGENTS) {
        for instruction in tree.rows(&format!("{ma}Instruction.")) {
            let on = tree.value(&instruction, "Enable") == "true";
            for s in tree.rows(&format!("{instruction}MeasurementSuppression.")) {
                let state = if !on || tree.value(&s, "Enable") != "true" {
                    "Disabled"
                } else if suppression_active(tree, &s, now) {
                    "Active"
                } else {
                    "Enabled"
                };
                if tree.value(&s, "State") != state {
                    tree.set(&s, "State", state);
                }
            }
        }
    }
}

/// Adds the agent's capabilities to every measurement agent that lacks
/// them, and its version.
pub fn describe(tree: &mut Tree, tests: &[(&str, &str)]) {
    for ma in tree.rows(AGENTS) {
        tree.set(&ma, "Version", env!("CARGO_PKG_VERSION"));
        let caps = format!("{ma}TaskCapability.");
        if !tree.rows(&caps).is_empty() {
            continue;
        }
        for (name, entry) in tests {
            if let Some(row) = tree.add(
                &caps,
                &[("Name", name), ("Version", env!("CARGO_PKG_VERSION"))],
            ) {
                tree.add(&format!("{row}Registry."), &[("RegistryEntry", entry)]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::SCHEMA;

    const D: u64 = 20_801 * timing::DAY;

    fn s(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// A policy as a Controller writes it: an agent, an hourly event, a
    /// capacity task and a schedule running it.
    fn policy() -> Tree {
        let mut t = Tree::new(SCHEMA);
        let add = |t: &mut Tree, table: &str, kv: &[(&str, &str)]| {
            t.controller_add(table, &s(kv)).unwrap().0
        };
        let ma = add(
            &mut t,
            "Device.LMAP.MeasurementAgent.",
            &[("Enable", "true"), ("Identifier", "agent-1")],
        );
        let ev = add(
            &mut t,
            "Device.LMAP.Event.",
            &[
                ("Enable", "true"),
                ("Name", "hourly"),
                ("Type", "PeriodicTiming"),
            ],
        );
        t.controller_set(&[(format!("{ev}PeriodicTimer."), s(&[("Interval", "3600")]))])
            .unwrap();
        let task = add(
            &mut t,
            &format!("{ma}Task."),
            &[("Enable", "true"), ("Name", "capacity"), ("Tags", "tr471")],
        );
        add(
            &mut t,
            &format!("{task}Registry."),
            &[("Enable", "true"), ("RegistryEntry", CAPACITY)],
        );
        add(
            &mut t,
            &format!("{task}Option."),
            &[
                ("Enable", "true"),
                ("Order", "1"),
                ("Name", "server"),
                ("Value", "diag.example.net"),
            ],
        );
        let sched = add(
            &mut t,
            &format!("{ma}Schedule."),
            &[
                ("Enable", "true"),
                ("Name", "nightly"),
                ("Start", ev.trim_end_matches('.')),
            ],
        );
        let action = add(
            &mut t,
            &format!("{sched}Action."),
            &[("Enable", "true"), ("Task", task.trim_end_matches('.'))],
        );
        add(
            &mut t,
            &format!("{action}Option."),
            &[
                ("Enable", "true"),
                ("Name", "direction"),
                ("Value", "upstream"),
            ],
        );
        t
    }

    #[test]
    fn globs() {
        assert!(glob("night*", "nightly"));
        assert!(glob("*", ""));
        assert!(glob("a?c", "abc"));
        assert!(!glob("a?c", "ac"));
        assert!(glob("*ly", "nightly"));
        assert!(!glob("day*", "nightly"));
    }

    #[test]
    fn a_policy_is_scheduled_on_its_event() {
        let mut t = policy();
        let mut a = Agent::default();
        a.refresh(&mut t, D + 10);
        let sched = "Device.LMAP.MeasurementAgent.1.Schedule.1.";
        assert_eq!(a.next_run(sched), Some(D + 3600));
        assert_eq!(a.due(D + 3599), None);
        assert_eq!(a.due(D + 3600).as_deref(), Some(sched));
        assert_eq!(
            t.value("Device.LMAP.MeasurementAgent.1.", "LastStarted"),
            "2026-12-14T00:00:10Z"
        );
        // A change elsewhere keeps the time already drawn.
        t.controller_set(&[(
            "Device.LMAP.MeasurementAgent.1.".into(),
            s(&[("GroupIdentifier", "g")]),
        )])
        .unwrap();
        a.refresh(&mut t, D + 20);
        assert_eq!(a.next_run(sched), Some(D + 3600));
        // Disabling the agent stops it.
        t.controller_set(&[(
            "Device.LMAP.MeasurementAgent.1.".into(),
            s(&[("Enable", "false")]),
        )])
        .unwrap();
        a.refresh(&mut t, D + 30);
        assert_eq!(a.next_run(sched), None);
        assert_eq!(t.value(sched, "State"), "Disabled");
    }

    #[test]
    fn a_run_carries_its_task_and_options_and_writes_a_report() {
        let mut t = policy();
        let mut a = Agent::default();
        a.refresh(&mut t, D + 10);
        let sched = "Device.LMAP.MeasurementAgent.1.Schedule.1.";
        let Start::Run(inv) = a.start(&mut t, sched, D + 3600) else {
            panic!("not started")
        };
        assert_eq!(t.value(sched, "State"), "Running");
        assert_eq!(inv.steps.len(), 1);
        let (test, plan) = inv.steps[0].test.clone().unwrap();
        assert_eq!(test, Test::CapacityUp);
        assert_eq!(plan.capacity_server, "diag.example.net");
        assert_eq!(inv.steps[0].tags, ["tr471"]);
        let mut o = Outcome::new(Test::CapacityUp, "Complete", "diag.example.net");
        o.mbps = Some(884.4);
        o.loss = Some("0.000000".into());
        o.ms = Some(5500);
        let done = [Done {
            started: D + 3600,
            ended: D + 3606,
            outcome: o,
        }];
        let (report, deleted) = a.finish(&mut t, &inv, &done, D + 3606);
        let report = report.unwrap();
        assert!(deleted.is_empty());
        let r = format!("{report}Result.1.");
        assert_eq!(t.value(&report, "AgentIdentifier"), "agent-1");
        assert_eq!(t.value(&r, "Status"), "0");
        assert_eq!(t.value(&r, "TaskName"), "capacity");
        assert_eq!(t.value(&r, "ScheduleName"), "nightly");
        assert_eq!(t.value(&format!("{r}Option.2."), "Name"), "direction");
        assert_eq!(
            t.value(&format!("{r}ReportTable.1.ResultRow.1."), "Values"),
            "Complete,884.40,0.000000,5500,"
        );
        assert_eq!(t.value(&format!("{sched}Stats."), "Invocations"), "1");
        assert_eq!(t.value(sched, "State"), "Enabled");
        assert_eq!(a.next_run(sched), Some(D + 7200));
    }

    #[test]
    fn a_suppression_holds_matching_schedules() {
        let mut t = policy();
        let ma = "Device.LMAP.MeasurementAgent.1.";
        t.controller_set(&[(
            format!("{ma}Schedule.1."),
            s(&[("SuppressionTags", "heavy")]),
        )])
        .unwrap();
        let ins = t
            .controller_add(&format!("{ma}Instruction."), &s(&[("Enable", "true")]))
            .unwrap()
            .0;
        t.controller_add(
            &format!("{ins}MeasurementSuppression."),
            &s(&[("Enable", "true"), ("SuppressionMatch", "hea*")]),
        )
        .unwrap();
        let mut a = Agent::default();
        a.refresh(&mut t, D + 10);
        suppression_states(&mut t, D + 10);
        assert_eq!(
            t.value(&format!("{ins}MeasurementSuppression.1."), "State"),
            "Active"
        );
        let sched = format!("{ma}Schedule.1.");
        assert!(matches!(
            a.start(&mut t, &sched, D + 3600),
            Start::Suppressed
        ));
        assert_eq!(t.value(&format!("{sched}Stats."), "Suppressions"), "1");
        assert_eq!(a.next_run(&sched), Some(D + 7200));
    }

    #[test]
    fn an_immediate_event_runs_once() {
        let mut t = policy();
        t.controller_set(&[("Device.LMAP.Event.1.".into(), s(&[("Type", "Immediate")]))])
            .unwrap();
        let mut a = Agent::default();
        a.refresh(&mut t, D);
        let sched = "Device.LMAP.MeasurementAgent.1.Schedule.1.";
        assert_eq!(a.due(D).as_deref(), Some(sched));
        let Start::Run(inv) = a.start(&mut t, sched, D) else {
            panic!()
        };
        a.finish(&mut t, &inv, &[], D + 1);
        assert_eq!(a.next_run(sched), None);
    }

    #[test]
    fn unknown_tasks_and_bad_options_are_reported_not_run() {
        assert!(test_for(&["urn:other".into()], &[]).is_err());
        let r = vec![CAPACITY.to_string()];
        assert!(test_for(&r, &[("direction".into(), "sideways".into())]).is_err());
        assert!(test_for(&r, &[("duration".into(), "3".into())]).is_err());
        let (t, p) = test_for(
            &[UPLOAD.into()],
            &[
                ("url".into(), "http://u".into()),
                ("bytes".into(), "5".into()),
            ],
        )
        .unwrap();
        assert_eq!((t, p.upload_bytes), (Test::Upload, 5));
        // An action's option comes after the task's and wins.
        let (_, p) = test_for(
            &r,
            &[("server".into(), "a".into()), ("server".into(), "b".into())],
        )
        .unwrap();
        assert_eq!(p.capacity_server, "b");
    }

    #[test]
    fn old_reports_make_room() {
        let mut t = policy();
        let mut a = Agent::default();
        a.refresh(&mut t, D);
        let sched = "Device.LMAP.MeasurementAgent.1.Schedule.1.";
        let mut deleted = Vec::new();
        for i in 0..KEEP_REPORTS as u64 + 2 {
            let now = D + 3600 * (i + 1);
            let Start::Run(inv) = a.start(&mut t, sched, now) else {
                panic!()
            };
            deleted.extend(a.finish(&mut t, &inv, &[], now).1);
        }
        assert_eq!(t.rows("Device.LMAP.Report.").len(), KEEP_REPORTS);
        assert_eq!(deleted, ["Device.LMAP.Report.1.", "Device.LMAP.Report.2."]);
    }
}

//! An LMAP measurement agent for a broadband gateway: TR-181's
//! `Device.LMAP.`, served as a USP Service, running the gateway's own
//! TR-471 and TR-143 diagnostics on the schedules a Controller writes.
//!
//! The Controller (the ACS) writes one policy for a fleet: tasks, events
//! and the schedules that join them. Each gateway then runs it on its own
//! clock, spread across a window by each event's RandomnessSpread, and
//! keeps the results as Reports a Controller reads or is notified of.
//! The tests are the firmware's own, started through its data model, so
//! they run in the firmware's own path and, where the chipset has one,
//! its hardware offload. Nothing is kept across a restart: the Controller
//! writes the policy again, as it would after a factory reset.

mod agent;
mod diag;
mod schema;
mod time;
mod timing;

use agent::{Agent, Done, Invocation, Start};
use diag::{Outcome, Test};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use usp::client::Client;
use usp::tree::Tree;

/// How long a test waits for the line to go quiet before giving up.
const BUSY_CHECKS: u32 = 10;
const BUSY_WAIT: Duration = Duration::from_secs(60);
const IDLE_SAMPLE: Duration = Duration::from_secs(5);

/// What the agent can run, by capability name and registry entry.
const TESTS: [(&str, &str, Test); 3] = [
    ("tr471-ip-capacity", agent::CAPACITY, Test::CapacityDown),
    ("tr143-download", agent::DOWNLOAD, Test::Download),
    ("tr143-upload", agent::UPLOAD, Test::Upload),
];

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn connect(socket: Option<&str>) -> Result<Client, usp::client::Error> {
    Client::connect(socket, "os::lmap-client", Duration::from_secs(10))
}

/// Whether the line stays busy past every check, as its last reading.
fn busy(c: &mut Client, interface: &str, limit: u64) -> Option<u64> {
    if interface.is_empty() || limit == 0 {
        return None;
    }
    for check in 1..=BUSY_CHECKS {
        match diag::line_kbps(c, interface, IDLE_SAMPLE) {
            Ok(kbps) if kbps > limit => {
                if check == BUSY_CHECKS {
                    return Some(kbps);
                }
                eprintln!("lmap: {kbps} kbit/s on the line, waiting");
                sleep(BUSY_WAIT);
            }
            Ok(_) => return None,
            // A gateway whose counters cannot be read is not held back.
            Err(e) => {
                eprintln!("lmap: idle check: {e}");
                return None;
            }
        }
    }
    None
}

fn run(socket: Option<&str>, tree: &Mutex<Tree>, inv: &Invocation) -> Vec<Done> {
    let mut c = connect(socket);
    let mut done = Vec::new();
    for step in &inv.steps {
        let started = now();
        let stop = |why: &str| {
            let mut o = Outcome::new(Test::Download, "Stopped", "");
            o.detail = Some(why.into());
            o
        };
        let stopping = {
            let t = tree.lock().unwrap();
            let tags: Vec<String> = t
                .value(&inv.schedule, "SuppressionTags")
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            agent::suppression(&t, &inv.ma, &tags, started) == Some(true)
        };
        let outcome = if inv.deadline.is_some_and(|d| started >= d) {
            stop("the schedule's Duration or End was reached")
        } else if stopping {
            stop("a suppression with StopRunning began")
        } else {
            match (&step.test, c.as_mut()) {
                (Err(why), _) => {
                    let mut o = Outcome::new(Test::Download, "NotConfigured", "");
                    o.detail = Some(why.clone());
                    o
                }
                (Ok((test, _)), Err(e)) => {
                    let mut o = Outcome::new(*test, "Error", "");
                    o.detail = Some(format!("Broker: {e}"));
                    o
                }
                (Ok((test, plan)), Ok(c)) => match busy(c, &step.idle_interface, step.idle_kbps) {
                    Some(kbps) => {
                        let mut o = Outcome::new(*test, "Busy", "");
                        o.detail = Some(format!("{kbps} kbit/s on the line"));
                        o
                    }
                    None => diag::run(c, *test, plan),
                },
            }
        };
        println!(
            r#"{{"app":"lmap","version":"{}","event":"result","schedule":"{}","action":"{}","task":"{}","test":"{}","status":"{}","mbps":"{}","milliseconds":"{}"}}"#,
            env!("CARGO_PKG_VERSION"),
            inv.name,
            step.name,
            step.task_name,
            outcome.test.name(),
            outcome.status,
            outcome.mbps.map(|m| format!("{m:.2}")).unwrap_or_default(),
            outcome.ms.map(|m| m.to_string()).unwrap_or_default(),
        );
        done.push(Done {
            started,
            ended: now(),
            outcome,
        });
    }
    done
}

fn main() {
    // The app is its container's first process, which gets no stop
    // signal unless it asks: without this a stop waits for the kill.
    usp::stop::exit_on_signal();
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let client_socket = env("LMAP_CLIENT_SOCKET");
    let socket = client_socket.as_deref();
    let tree = Arc::new(Mutex::new(Tree::new(schema::SCHEMA)));
    let service = usp::service::start_tree(
        "os::lmap",
        schema::ROOT,
        "urn:broadband-forum-org:tr-181-2-21-0-usp",
        tree.clone(),
        env("LMAP_SERVICE_SOCKET"),
    );

    // What the firmware can run decides the agent's capabilities. Until
    // the Broker answers there is nothing to run them through anyway.
    let capabilities: Vec<(&str, &str)> = loop {
        if let Ok(mut c) = connect(socket) {
            break TESTS
                .iter()
                .filter(|(_, _, test)| diag::supported(&mut c, *test))
                .map(|(name, entry, _)| (*name, *entry))
                .collect();
        }
        sleep(Duration::from_secs(10));
    };
    let names: Vec<&str> = capabilities.iter().map(|(n, _)| *n).collect();
    eprintln!("lmap: this gateway runs {}", names.join(", "));

    let mut agent = Agent::default();
    loop {
        let t0 = now();
        let due = {
            let mut t = tree.lock().unwrap();
            if agent.changed(&t) {
                agent::describe(&mut t, &capabilities);
                agent.refresh(&mut t, t0);
            }
            agent::suppression_states(&mut t, t0);
            agent.due(t0)
        };
        let Some(schedule) = due else {
            sleep(Duration::from_secs(1));
            continue;
        };
        let start = agent.start(&mut tree.lock().unwrap(), &schedule, t0);
        let Start::Run(inv) = start else {
            continue;
        };
        let done = run(socket, &tree, &inv);
        let (report, deleted) = agent.finish(&mut tree.lock().unwrap(), &inv, &done, now());
        match agent.next_run(&inv.schedule) {
            Some(t) => eprintln!("lmap: {} next runs at {}", inv.name, time::format(t)),
            None => eprintln!("lmap: {} has no further runs", inv.name),
        }
        if let Some(r) = report {
            service.created(&r);
        }
        for d in deleted {
            service.deleted(&d);
        }
    }
}

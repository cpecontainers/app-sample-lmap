//! Runs one of the gateway's own tests through the Broker and reads its
//! result.
//!
//! Each test is started the way TR-069 starts it, by setting its
//! parameters and then `DiagnosticsState` to `Requested`, and the result
//! is read by polling until the state moves on. The USP commands for the
//! same tests (`IPLayerCapacity()` and the others) are asynchronous, and
//! obuspa as a Broker refuses one unless the caller has first subscribed
//! to its OperationComplete. The parameters work on every firmware that
//! has the tests, including those with no commands at all, such as
//! RDK-B 2026Q1.

use crate::time;
use std::thread::sleep;
use std::time::{Duration, Instant};
use usp::client::{Client, Error, Found};

const CAPACITY: &str = "Device.IP.Diagnostics.IPLayerCapacityMetrics.";
const DOWNLOAD: &str = "Device.IP.Diagnostics.DownloadDiagnostics.";
const UPLOAD: &str = "Device.IP.Diagnostics.UploadDiagnostics.";

/// How long past its own duration a test may take before it is given up.
const GRACE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Test {
    /// TR-471, the server sending.
    CapacityDown,
    /// TR-471, the gateway sending.
    CapacityUp,
    /// TR-143 DownloadDiagnostics.
    Download,
    /// TR-143 UploadDiagnostics.
    Upload,
}

impl Test {
    pub fn name(self) -> &'static str {
        match self {
            Test::CapacityDown => "capacity-down",
            Test::CapacityUp => "capacity-up",
            Test::Download => "download",
            Test::Upload => "upload",
        }
    }
}

/// Where and how long the tests run.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub capacity_server: String,
    pub download_url: String,
    pub upload_url: String,
    pub upload_bytes: u64,
    /// Seconds, for a capacity test. A download runs for as long as its URL
    /// says.
    pub duration: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub test: Test,
    /// `Complete`, the firmware's own error state (such as
    /// `Error_RejectedByRemote`), or one of the app's: `Unsupported`,
    /// `NotConfigured`, `Refused`, `Timeout`, `Busy`.
    pub status: String,
    pub server: String,
    pub mbps: Option<f64>,
    pub bytes: Option<u64>,
    pub ms: Option<u64>,
    /// TR-471's loss ratio at the maximum rate, as the firmware gives it.
    pub loss: Option<String>,
    /// Why the app gave this status, when the firmware did not.
    pub detail: Option<String>,
}

impl Outcome {
    pub fn new(test: Test, status: &str, server: &str) -> Outcome {
        Outcome {
            test,
            status: status.to_string(),
            server: server.to_string(),
            mbps: None,
            bytes: None,
            ms: None,
            loss: None,
            detail: None,
        }
    }

    fn because(mut self, detail: impl ToString) -> Outcome {
        self.detail = Some(detail.to_string());
        self
    }
}

/// The value of one parameter from a Get, if the gateway has it.
fn value(found: &[Found], name: &str) -> Option<String> {
    found
        .iter()
        .flat_map(|f| &f.params)
        .find(|(p, _)| p.rsplit('.').next() == Some(name))
        .map(|(_, v)| v.clone())
}

fn get(c: &mut Client, object: &str, names: &[&str]) -> Result<Vec<Found>, Error> {
    let paths: Vec<String> = names.iter().map(|n| format!("{object}{n}")).collect();
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    c.get(&refs)
}

/// Whether the gateway's data model has the diagnostics a test needs.
pub fn supported(c: &mut Client, test: Test) -> bool {
    let object = match test {
        Test::CapacityDown | Test::CapacityUp => CAPACITY,
        Test::Download => DOWNLOAD,
        Test::Upload => UPLOAD,
    };
    get(c, object, &["DiagnosticsState"]).is_ok_and(|f| value(&f, "DiagnosticsState").is_some())
}

/// The traffic on an interface in kbit/s, from its byte counters read
/// `sample` apart.
pub fn line_kbps(c: &mut Client, interface: &str, sample: Duration) -> Result<u64, String> {
    let object = format!("{}.Stats.", interface.trim_end_matches('.'));
    let mut read = || -> Result<u64, String> {
        let found = get(c, &object, &["BytesReceived", "BytesSent"]).map_err(|e| e.to_string())?;
        let values: Vec<u64> = ["BytesReceived", "BytesSent"]
            .iter()
            .filter_map(|n| value(&found, n)?.parse().ok())
            .collect();
        if values.len() != 2 {
            return Err(format!("{object} has no byte counters"));
        }
        Ok(values.iter().sum())
    };
    let a = read()?;
    sleep(sample);
    let b = read()?;
    // A counter that went backwards wrapped or was reset: no reading.
    let bytes = b.checked_sub(a).ok_or("the counters went backwards")?;
    Ok(bytes * 8 / sample.as_secs().max(1) / 1000)
}

pub fn run(c: &mut Client, test: Test, plan: &Plan) -> Outcome {
    match test {
        Test::CapacityDown | Test::CapacityUp => capacity(c, test, plan),
        Test::Download => transfer(c, test, DOWNLOAD, &plan.download_url, &[]),
        Test::Upload => {
            let length = plan.upload_bytes.to_string();
            transfer(
                c,
                test,
                UPLOAD,
                &plan.upload_url,
                &[("TestFileLength", &length)],
            )
        }
    }
}

fn capacity(c: &mut Client, test: Test, plan: &Plan) -> Outcome {
    let server = plan.capacity_server.as_str();
    if server.is_empty() {
        return Outcome::new(test, "NotConfigured", server).because("no server option");
    }
    let role = if test == Test::CapacityUp {
        "Sender"
    } else {
        "Receiver"
    };
    let subintervals = plan.duration.to_string();
    // Jumbo sizes stay off: with them on and the 1500 byte MTU option that
    // prplOS sends by default, its client cannot send upstream at all.
    let settings = [
        ("ServerList", server),
        ("Role", role),
        ("TestType", "Search"),
        ("JumboFramesPermitted", "false"),
        ("NumberTestSubIntervals", subintervals.as_str()),
    ];
    let names = [
        "DiagnosticsState",
        "BOMTime",
        "EOMTime",
        "MaxIPLayerCapacity",
        "LossRatioAtMax",
    ];
    let found = match start_and_wait(c, CAPACITY, &settings, &names, plan.duration) {
        Ok(f) => f,
        Err((status, why)) => return Outcome::new(test, status, server).because(why),
    };
    let mut o = finished(test, server, &found);
    if o.status == "Complete" {
        o.mbps = value(&found, "MaxIPLayerCapacity").and_then(|v| v.parse().ok());
        o.loss = value(&found, "LossRatioAtMax").filter(|v| !v.is_empty());
    }
    o
}

fn transfer(
    c: &mut Client,
    test: Test,
    object: &str,
    url: &str,
    extra: &[(&str, &str)],
) -> Outcome {
    let url_name = if test == Test::Download {
        "DownloadURL"
    } else {
        "UploadURL"
    };
    if url.is_empty() {
        return Outcome::new(test, "NotConfigured", url).because("no url option");
    }
    let mut settings = vec![(url_name, url)];
    settings.extend_from_slice(extra);
    // TR-181 counts bytes two ways: those of the test itself and every
    // byte on the interface over the test. Firmware fills in one or the
    // other: RDK-B has only the interface totals for an upload, prplOS
    // only the test's own bytes.
    let names = [
        "DiagnosticsState",
        "BOMTime",
        "EOMTime",
        "TestBytesReceived",
        "TestBytesSent",
        "TotalBytesSent",
    ];
    // A time-based download names its duration in the URL; allow for the
    // longest that diagd and TR-143 accept.
    let found = match start_and_wait(c, object, &settings, &names, 999) {
        Ok(f) => f,
        Err((status, why)) => return Outcome::new(test, status, url).because(why),
    };
    let mut o = finished(test, url, &found);
    if o.status == "Complete" {
        let count = |n| value(&found, n).and_then(|v| v.parse::<u64>().ok());
        o.bytes = if test == Test::Download {
            count("TestBytesReceived")
        } else {
            count("TestBytesSent")
                .filter(|b| *b > 0)
                .or(count("TotalBytesSent"))
        };
        if let (Some(b), Some(ms)) = (o.bytes, o.ms) {
            // RDK-B gives times to the second, so a short transfer can
            // start and end in the same one and has no rate.
            if ms > 0 {
                o.mbps = Some(b as f64 * 8.0 / ms as f64 / 1000.0);
            } else {
                o.detail = Some("began and ended in the same second; no rate".into());
            }
        }
    }
    o
}

/// The status and duration of a test that is no longer running.
fn finished(test: Test, server: &str, found: &[Found]) -> Outcome {
    let state = value(found, "DiagnosticsState").unwrap_or_default();
    let status = match state.as_str() {
        // RDK-B writes the TR-069 spelling.
        "Complete" | "Completed" => "Complete",
        s => s,
    };
    let mut o = Outcome::new(test, status, server);
    let at = |n| value(found, n).as_deref().and_then(time::parse_us);
    if let (Some(b), Some(e)) = (at("BOMTime"), at("EOMTime")) {
        o.ms = Some(e.saturating_sub(b) / 1000);
    }
    o
}

/// Sets a test's parameters, requests it, and polls until it is over.
/// Returns the final values of `names`, or the status and reason of a
/// test that could not be run or did not end.
fn start_and_wait(
    c: &mut Client,
    object: &str,
    settings: &[(&str, &str)],
    names: &[&str],
    duration: u64,
) -> Result<Vec<Found>, (&'static str, String)> {
    let fail = |status: &'static str, detail: String| Err((status, detail));
    match get(c, object, &["DiagnosticsState"]) {
        Ok(f) if value(&f, "DiagnosticsState").is_some() => {}
        Ok(_) => return fail("Unsupported", format!("{object} is not in the data model")),
        Err(e) => return fail("Unsupported", format!("{object}: {e}")),
    }
    if let Err(e) = c.set(object, settings) {
        return fail("Refused", e.to_string());
    }
    if let Err(e) = c.set(object, &[("DiagnosticsState", "Requested")]) {
        return fail("Refused", e.to_string());
    }
    let deadline = Instant::now() + Duration::from_secs(duration) + GRACE;
    while Instant::now() < deadline {
        sleep(Duration::from_secs(2));
        let found = match get(c, object, names) {
            Ok(f) => f,
            Err(e) => return fail("Error", e.to_string()),
        };
        // Only the state says a test is over: RDK-B moves the end time and
        // the byte count along while a transfer runs.
        let state = value(&found, "DiagnosticsState").unwrap_or_default();
        if !matches!(state.as_str(), "Requested" | "None" | "") {
            return Ok(found);
        }
    }
    let waited = duration + GRACE.as_secs();
    fail("Timeout", format!("{object} still running after {waited}s"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(pairs: &[(&str, &str)]) -> Vec<Found> {
        vec![Found {
            requested: "x".into(),
            error: None,
            params: pairs
                .iter()
                .map(|(k, v)| (format!("Device.IP.Diagnostics.X.{k}"), v.to_string()))
                .collect(),
        }]
    }

    #[test]
    fn a_finished_test_reads_its_duration() {
        let f = found(&[
            ("DiagnosticsState", "Complete"),
            ("BOMTime", "2026-12-14T00:00:48.267609604Z"),
            ("EOMTime", "2026-12-14T00:00:53.280617205Z"),
        ]);
        let o = finished(Test::Download, "u", &f);
        assert_eq!(o.status, "Complete");
        assert_eq!(o.ms, Some(5013));
    }

    #[test]
    fn firmware_states_carry_through() {
        let o = finished(
            Test::CapacityUp,
            "s",
            &found(&[("DiagnosticsState", "Error_RejectedByRemote")]),
        );
        assert_eq!(o.status, "Error_RejectedByRemote");
        assert_eq!(o.ms, None);
        let o = finished(
            Test::Download,
            "u",
            &found(&[("DiagnosticsState", "Completed")]),
        );
        assert_eq!(o.status, "Complete");
    }

    #[test]
    fn value_matches_the_last_segment_only() {
        let f = found(&[("TestBytesSent", "5"), ("TotalBytesSent", "7")]);
        assert_eq!(value(&f, "TestBytesSent").as_deref(), Some("5"));
        assert_eq!(value(&f, "BytesSent"), None);
    }
}

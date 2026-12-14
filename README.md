# app-sample-lmap

A sample app from [cpecontainers](https://github.com/cpecontainers): an
LMAP measurement agent for a broadband gateway. It serves TR-181's
`Device.LMAP.` and runs the gateway's own TR-471 and TR-143 speed tests
on the schedules a Controller writes there.

An ACS that runs a speed test on every gateway itself has to start each
one, wait, and collect each result: hundreds of thousands of sessions
for one test of a fleet. LMAP (RFC 7594, RFC 8193) moves the schedule to
the gateway. The ACS writes one policy, the same for every gateway:
tasks, events and the schedules that join them. Each gateway then runs
it on its own clock, spread across a window by the event's
RandomnessSpread, and keeps the results as Reports the ACS reads or is
notified of. TR-181 has modelled this since LMAP was published, but
neither prplOS nor RDK-B implements `Device.LMAP.`. This app is that
implementation, installed as a container.

The tests are the firmware's own, started through its data model, so
they run in the firmware's own path and, where the chipset has one, its
hardware offload. The app adds the schedule, not another test client.

It is built from the
[cpecontainers app template](https://github.com/cpecontainers/app-template),
on the [usp](https://github.com/cpecontainers/usp) library.

## What a gateway can run

| Task registry entry | Test | Options |
|---|---|---|
| `urn:cpecontainers-io:lmap:tr471-ip-capacity` | TR-471 maximum IP-layer capacity, `Device.IP.Diagnostics.IPLayerCapacityMetrics.` | `server` (required), `direction` (`downstream`, the default, or `upstream`), `duration` (seconds, 5 to 60, default 10) |
| `urn:cpecontainers-io:lmap:tr143-download` | TR-143 `Device.IP.Diagnostics.DownloadDiagnostics.` | `url` (required) |
| `urn:cpecontainers-io:lmap:tr143-upload` | TR-143 `Device.IP.Diagnostics.UploadDiagnostics.` | `url` (required), `bytes` (default 10000000) |

Any task can also take `idle-interface`, a `Device.IP.Interface.{i}.`
path, and `idle-kbps` (default 2000). Before the test the agent reads
that interface's byte counters over five seconds, and while the line
carries more than `idle-kbps` it waits a minute and reads again, ten
times, before giving up with `Busy`. Which interface is the WAN differs
by firmware, so the policy names it.

Each measurement agent lists in `TaskCapability.` the tests the
gateway's data model has, checked when the app starts. A Controller can
read it before choosing what to send.

An action's options are added after its task's, and a name given twice
takes the later value. Options are read in their `Order`.

## A policy

A Controller writes a policy with ordinary USP Add and Set. This one
measures upstream capacity every night, starting between 01:00 and
05:00 UTC:

```
Add  Device.LMAP.MeasurementAgent.             Enable=true, Identifier=<uuid>
Add  Device.LMAP.Event.                        Name=nightly, Type=CalendarTiming,
                                               RandomnessSpread=14400, Enable=true
Set  Device.LMAP.Event.1.CalendarTimer.        ScheduleHoursOfDay=1
Add  Device.LMAP.MeasurementAgent.1.Task.      Name=capacity, Enable=true
Add  Device.LMAP.MeasurementAgent.1.Task.1.Registry.
                                               RegistryEntry=urn:cpecontainers-io:lmap:tr471-ip-capacity,
                                               Enable=true
Add  Device.LMAP.MeasurementAgent.1.Task.1.Option.
                                               Name=server, Value=diag.example.net, Enable=true
Add  Device.LMAP.MeasurementAgent.1.Schedule.  Name=nightly, Start=Device.LMAP.Event.1
Add  Device.LMAP.MeasurementAgent.1.Schedule.1.Action.
                                               Task=Device.LMAP.MeasurementAgent.1.Task.1, Enable=true
Add  Device.LMAP.MeasurementAgent.1.Schedule.1.Action.1.Option.
                                               Name=direction, Value=upstream, Enable=true
Set  Device.LMAP.MeasurementAgent.1.Schedule.1. Enable=true
```

A test run now, on one gateway, is an event of `Type=Immediate` and a
schedule that starts on it.

## Reports

Each run of a schedule writes one `Device.LMAP.Report.{i}.`, with a
`Result.{i}.` for each action that ran: the task, schedule and action
names, the event's time, the action's start and end, the cycle number
when the event has a CycleInterval, the tags, the options used, and one
`ReportTable.{i}.` row. A Controller subscribed to ObjectCreation on
`Device.LMAP.Report.` is notified of each new Report.

| Test | ColumnLabels |
|---|---|
| Capacity | `status,mbps,loss-ratio,milliseconds,detail` |
| Download, upload | `status,mbps,bytes,milliseconds,detail` |

`status` is the firmware's `DiagnosticsState` when it has one, such as
`Complete` or `Error_RejectedByRemote`, or the agent's own. A comma in
`detail` is written as a semicolon. `Result.Status` is an integer:

| Status | Meaning |
|---|---|
| 0 | Complete |
| 1 | The firmware's test ended in an error state, named in `status` |
| 2 | The gateway's data model does not have the test |
| 3 | The task is not one the agent runs, or an option is missing or wrong |
| 4 | The gateway refused to set up or start the test |
| 5 | The test did not end within its duration and two minutes |
| 6 | The line stayed busy |
| 7 | The Broker could not be reached |
| 8 | Not run: the schedule's Duration or End passed, or a suppression with StopRunning began |

The last 32 Reports are kept; the oldest is deleted first, with an
ObjectDeletion notification.

## Seen working

Both gateways emulated in
[cpe-labs](https://github.com/ispx-limited/cpe-labs), each driven
through its own USP agent as a Controller would, against
[diagd](https://github.com/ispx-limited/diagd) 0.3.0 as the test server.

**prplOS 5.2.1** (x86-64), 0.1.0 installed by `InstallDU()` from
ghcr.io by its `amd64` tag:

- a policy of one periodic event, three tasks and one schedule of four
  actions ran TR-471 downstream and upstream and TR-143 download and
  upload every 2 minutes, each start moved by up to 20 seconds of
  RandomnessSpread; the Report carried each result, its options and the
  cycle number;
- a Controller subscribed on the Broker was notified of each Report;
- an Immediate event ran its schedule once, at once;
- a MeasurementSuppression went Active, and the next run of the schedule
  was counted as suppressed and not run;
- after a reboot the app registered again, with no policy until one was
  written;
- 416 KB in use at start, 944 KB after its tests had run.

**RDK-B 2026Q1** (64-bit Arm), 0.1.0 installed by `dsm` from the
release's bundle, in its own network namespace:

- the same policy: the gateway's TaskCapability lists the two TR-143
  tests only, the capacity actions reported status 2, the TR-143
  download (diagd's `?time=5`) and upload completed, and the Report and
  its notification reached the Controller;
- 544 KB resident.

Each run is recorded in `compatibility.yaml`.

## Settings

The policy comes from a Controller. The environment only says where the
Broker is:

| Variable | Sets | Default |
|---|---|---|
| `LMAP_CLIENT_SOCKET` | The Broker's socket for clients, to run the tests | `/var/run/usp/broker_agent_path`, then `/run/usp/broker_agent_path` |
| `LMAP_SERVICE_SOCKET` | The Broker's socket for Services, to serve `Device.LMAP.` | `/var/run/usp/broker_controller_path`, then `/run/usp/broker_controller_path` |

Each result is also one line of JSON on stdout.

## Limitations

- **Nothing is kept across a restart.** A reboot or an update of the app
  starts it with no policy and no Reports; the Controller writes the
  policy again.
- **Actions run one after another**, whatever ExecutionMode says: a
  gateway runs one diagnostic at a time.
- **Reports stay on the gateway.** `CommunicationChannel.`,
  `Controller.` and `Action.OutputDestination` are not implemented, and
  a Report is not sent anywhere; the Controller reads it or is notified
  of it.
- **Events:** Startup is taken as Immediate, since the agent has no
  configuration until a Controller writes one. ControllerLost and
  ControllerConnected never occur. A periodic timer with no StartTime
  runs on multiples of its Interval since the epoch. In a calendar
  timer, an empty minutes or seconds field means 0 and any other empty
  field means every value; days of the month and of the week must both
  match.
- **Suppression:** Start and End are honoured when they name one-off or
  Immediate events. A suppression with no SuppressionMatch suppresses
  every schedule.
- **Left out of the object:** the measurement agent's credentials and
  EventLog, and a result's `Conflict.` and `ReportTable.{i}.Registry.`.
- **TR-069 cannot reach it.** The object is served to USP Controllers
  through the Broker. Neither firmware's TR-069 client offers it to an
  ACS.
- **RDK-B gives test times to the second.** A test that starts and ends
  in the same second has no rate, and a short one is rough: use a
  duration-based download URL and an upload of several seconds.
- **TR-471 runs with jumbo sizes off.** With them on and the 1500 byte
  MTU option prplOS sends by default, its client cannot send upstream.
  A test server has to accept that combination: OB-UDPST's own server
  must be started with `-j -T`; diagd accepts any.

//! The part of TR-181's `Device.LMAP.` this agent serves, as TR-181 2.21
//! defines it. Left out, so a Controller's request for them is refused
//! as an unknown path: the measurement agent's credentials and event log,
//! `Controller.`, `CommunicationChannel.`, and a report's `Conflict.` and
//! `ReportTable.{i}.Registry.` tables.

use usp::tree::{obj, p, Access, Obj, P};
use usp::{BOOLEAN, DATE_TIME, INT, STRING, UNSIGNED_INT, UNSIGNED_LONG};

const RO: Access = Access::ReadOnly;
const RW: Access = Access::ReadWrite;

pub const ROOT: &str = "Device.LMAP.";

const fn with_default(p: P, default: &'static str) -> P {
    P { default, ..p }
}

const fn one_of(p: P, values: &'static [&'static str], default: &'static str) -> P {
    P {
        values,
        default,
        ..p
    }
}

const ENABLE: P = with_default(p("Enable", BOOLEAN, RW), "false");
const ALIAS: P = p("Alias", STRING, RW);
const STATS: &[P] = &[
    with_default(p("Invocations", UNSIGNED_LONG, RO), "0"),
    with_default(p("Suppressions", UNSIGNED_LONG, RO), "0"),
    with_default(p("Overlaps", UNSIGNED_LONG, RO), "0"),
    with_default(p("Failures", UNSIGNED_LONG, RO), "0"),
];
const OPTION: &[P] = &[
    ENABLE,
    ALIAS,
    p("Order", UNSIGNED_INT, RW),
    p("Name", STRING, RW),
    p("Value", STRING, RW),
];
const STATE: &[&str] = &["Enabled", "Suppressed", "Disabled", "Running"];

const fn table(
    path: &'static str,
    creatable: bool,
    params: &'static [P],
    keys: &'static [&'static str],
) -> Obj {
    Obj {
        keys,
        ..obj(path, creatable, params)
    }
}

const fn counted(o: Obj, counter: &'static str) -> Obj {
    Obj { counter, ..o }
}

pub static SCHEMA: &[Obj] = &[
    obj(ROOT, false, &[]),
    table(
        "Device.LMAP.MeasurementAgent.{i}.",
        true,
        &[
            ALIAS,
            ENABLE,
            p("Version", STRING, RO),
            p("LastStarted", DATE_TIME, RO),
            p("CapabilityTags", STRING, RO),
            p("Identifier", STRING, RW),
            p("GroupIdentifier", STRING, RW),
            p("MeasurementPoint", STRING, RW),
            with_default(p("UseAgentIdentifierInReports", BOOLEAN, RW), "true"),
            with_default(p("UseGroupIdentifierInReports", BOOLEAN, RW), "false"),
            with_default(p("UseMeasurementPointInReports", BOOLEAN, RW), "false"),
        ],
        &["Alias"],
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.TaskCapability.{i}.",
        false,
        &[p("Name", STRING, RO), p("Version", STRING, RO)],
        &["Name"],
    ),
    counted(
        obj(
            "Device.LMAP.MeasurementAgent.{i}.TaskCapability.{i}.Registry.{i}.",
            false,
            &[p("RegistryEntry", STRING, RO), p("Roles", STRING, RO)],
        ),
        "TaskCapabilityRegistryNumberOfEntries",
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Schedule.{i}.",
        true,
        &[
            ENABLE,
            ALIAS,
            p("Name", STRING, RW),
            one_of(p("State", STRING, RO), STATE, "Disabled"),
            p("Start", STRING, RW),
            p("End", STRING, RW),
            with_default(p("Duration", UNSIGNED_INT, RW), "0"),
            p("Tags", STRING, RW),
            p("SuppressionTags", STRING, RW),
            one_of(
                p("ExecutionMode", STRING, RW),
                &["Sequential", "Parallel", "Pipelined"],
                "Pipelined",
            ),
            p("LastInvocation", DATE_TIME, RO),
            with_default(p("Storage", UNSIGNED_LONG, RO), "0"),
        ],
        &["Alias", "Name"],
    ),
    obj(
        "Device.LMAP.MeasurementAgent.{i}.Schedule.{i}.Stats.",
        false,
        STATS,
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Schedule.{i}.Action.{i}.",
        true,
        &[
            ENABLE,
            ALIAS,
            one_of(p("State", STRING, RO), STATE, "Disabled"),
            p("Order", UNSIGNED_INT, RW),
            p("Task", STRING, RW),
            p("OutputDestination", STRING, RW),
            p("SuppressionTags", STRING, RW),
            p("Tags", STRING, RW),
            with_default(p("Storage", UNSIGNED_LONG, RO), "0"),
            p("LastInvocation", DATE_TIME, RO),
            p("LastSuccessfulCompletion", DATE_TIME, RO),
            p("LastSuccessfulStatusCode", INT, RO),
            p("LastSuccessfulMessage", STRING, RO),
            p("LastFailedCompletion", DATE_TIME, RO),
            p("LastFailedStatusCode", INT, RO),
            p("LastFailedMessage", STRING, RO),
        ],
        &["Alias"],
    ),
    obj(
        "Device.LMAP.MeasurementAgent.{i}.Schedule.{i}.Action.{i}.Stats.",
        false,
        STATS,
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Schedule.{i}.Action.{i}.Option.{i}.",
        true,
        OPTION,
        &["Alias"],
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Task.{i}.",
        true,
        &[ENABLE, ALIAS, p("Name", STRING, RW), p("Tags", STRING, RW)],
        &["Alias", "Name"],
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Task.{i}.Option.{i}.",
        true,
        OPTION,
        &["Alias"],
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Task.{i}.Registry.{i}.",
        true,
        &[
            ENABLE,
            ALIAS,
            p("RegistryEntry", STRING, RW),
            p("Roles", STRING, RW),
        ],
        &["Alias"],
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Instruction.{i}.",
        true,
        &[
            ENABLE,
            ALIAS,
            p("LastChange", DATE_TIME, RO),
            p("InstructionSchedules", STRING, RW),
            p("InstructionTasks", STRING, RW),
            p("ReportChannels", STRING, RW),
        ],
        &["Alias"],
    ),
    table(
        "Device.LMAP.MeasurementAgent.{i}.Instruction.{i}.MeasurementSuppression.{i}.",
        true,
        &[
            ENABLE,
            ALIAS,
            p("Name", STRING, RW),
            one_of(
                p("State", STRING, RO),
                &["Enabled", "Active", "Disabled"],
                "Disabled",
            ),
            with_default(p("StopRunning", BOOLEAN, RW), "false"),
            p("Start", STRING, RW),
            p("End", STRING, RW),
            p("SuppressionMatch", STRING, RW),
        ],
        &["Alias", "Name"],
    ),
    table(
        "Device.LMAP.Event.{i}.",
        true,
        &[
            ENABLE,
            ALIAS,
            p("Name", STRING, RW),
            one_of(
                p("Type", STRING, RW),
                &[
                    "PeriodicTiming",
                    "CalendarTiming",
                    "OneOffTiming",
                    "Immediate",
                    "Startup",
                    "ControllerLost",
                    "ControllerConnected",
                ],
                "Immediate",
            ),
            with_default(p("RandomnessSpread", INT, RW), "0"),
            with_default(p("CycleInterval", INT, RW), "0"),
        ],
        &["Alias", "Name"],
    ),
    obj(
        "Device.LMAP.Event.{i}.PeriodicTimer.",
        false,
        &[
            p("StartTime", DATE_TIME, RW),
            p("EndTime", DATE_TIME, RW),
            with_default(p("Interval", UNSIGNED_INT, RW), "0"),
        ],
    ),
    obj(
        "Device.LMAP.Event.{i}.CalendarTimer.",
        false,
        &[
            p("StartTime", DATE_TIME, RW),
            p("EndTime", DATE_TIME, RW),
            p("ScheduleMonths", STRING, RW),
            p("ScheduleDaysOfMonth", STRING, RW),
            p("ScheduleDaysOfWeek", STRING, RW),
            p("ScheduleHoursOfDay", STRING, RW),
            p("ScheduleMinutesOfHour", STRING, RW),
            p("ScheduleSecondsOfMinute", STRING, RW),
            with_default(p("EnableScheduleTimezoneOffset", BOOLEAN, RW), "false"),
            with_default(p("ScheduleTimezoneOffset", INT, RW), "0"),
        ],
    ),
    obj(
        "Device.LMAP.Event.{i}.OneOff.",
        false,
        &[p("StartTime", DATE_TIME, RW)],
    ),
    obj(
        "Device.LMAP.Report.{i}.",
        false,
        &[
            p("ReportDate", DATE_TIME, RO),
            p("AgentIdentifier", STRING, RO),
            p("GroupIdentifier", STRING, RO),
            p("MeasurementPoint", STRING, RO),
        ],
    ),
    obj(
        "Device.LMAP.Report.{i}.Result.{i}.",
        false,
        &[
            p("TaskName", STRING, RO),
            p("ScheduleName", STRING, RO),
            p("ActionName", STRING, RO),
            p("EventTime", DATE_TIME, RO),
            p("StartTime", DATE_TIME, RO),
            p("EndTime", DATE_TIME, RO),
            p("CycleNumber", STRING, RO),
            p("Status", INT, RO),
            p("Tags", STRING, RO),
        ],
    ),
    // TR-181 2.21 types this Name as an int; it holds an option's name, so
    // it is served as the string the task's option was.
    obj(
        "Device.LMAP.Report.{i}.Result.{i}.Option.{i}.",
        false,
        &[
            p("Order", UNSIGNED_INT, RO),
            p("Name", STRING, RO),
            p("Value", STRING, RO),
        ],
    ),
    counted(
        obj(
            "Device.LMAP.Report.{i}.Result.{i}.ReportTable.{i}.",
            false,
            &[p("ColumnLabels", STRING, RO)],
        ),
        "ResultReportTableNumberOfEntries",
    ),
    counted(
        obj(
            "Device.LMAP.Report.{i}.Result.{i}.ReportTable.{i}.ResultRow.{i}.",
            false,
            &[p("Values", STRING, RO)],
        ),
        "ResultReportRowNumberOfEntries",
    ),
];

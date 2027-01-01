// SPDX-License-Identifier: AGPL-3.0-or-later

//! Join a versioned HTTP inventory with one sanitized scenario comparison.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;
use std::{env, fs, io};

const USAGE: &str = "coverage <inventory.json> <comparison.json>";
const MAPPING: &str = include_str!("../../../contracts/jellyfin.tsv");

#[derive(Deserialize)]
struct Inventory {
    version: String,
    summary: InventoryCounts,
    operations: Vec<Operation>,
}

#[derive(Deserialize)]
struct InventoryCounts {
    operations: usize,
    paths: usize,
    deprecated: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Operation {
    version: String,
    method: String,
    path: String,
    operation_id: String,
    deprecated: bool,
    issue: u32,
    status: String,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Source {
    Synthetic,
    Jellyfin,
    Gms,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    source: Source,
    version: String,
}

impl Input {
    fn validate(&self, contract: &str) -> Result<(), &'static str> {
        let mut parts = self.version.split('.');
        if !(2..=4).contains(&parts.clone().count())
            || parts.any(|p| p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("invalid source version");
        }
        if self.source == Source::Jellyfin && self.version != contract {
            return Err("Jellyfin version differs from the inventory");
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Comparison {
    reference: Input,
    observed: Input,
    summary: ComparisonCounts,
    steps: Vec<Step>,
}

#[derive(Deserialize, Default, PartialEq)]
struct ComparisonCounts {
    operations: usize,
    paths: usize,
    http: usize,
    websocket: usize,
    streaming: usize,
    hls: usize,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Http,
    Websocket,
    Streaming,
    Hls,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Passed,
    Failed,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Step {
    step: usize,
    transport: Transport,
    method: String,
    path: Option<String>,
    expected_status: Option<u16>,
    observed_status: Option<u16>,
    status: Status,
    differences: Vec<String>,
}

impl Step {
    fn valid(&self, number: usize) -> bool {
        if self.step != number
            || !matches!(
                self.method.as_str(),
                "GET" | "POST" | "DELETE" | "PUT" | "PATCH" | "HEAD" | "OPTIONS" | "TRACE"
            )
            || [self.expected_status, self.observed_status]
                .into_iter()
                .flatten()
                .any(|c| !(100..=599).contains(&c))
        {
            return false;
        }
        match (&self.status, self.expected_status, self.observed_status) {
            (Status::Passed, Some(a), Some(b)) => a == b && self.differences.is_empty(),
            (Status::Failed, Some(_), Some(_)) => !self.differences.is_empty(),
            (Status::Failed, Some(_), None) => self.differences == ["missing"],
            (Status::Failed, None, Some(_)) => self.differences == ["unexpected"],
            _ => false,
        }
    }
}

#[derive(Default)]
struct Evidence {
    matched: usize,
    failed: usize,
}

type Key<'a> = (&'a str, &'a str);

impl Inventory {
    fn index(&self) -> Result<BTreeMap<Key<'_>, Evidence>, &'static str> {
        // The public mapping is also the allowlist for fields printed verbatim.
        // Accept subsets so a focused report can retain its exact input scope.
        if MAPPING
            .lines()
            .nth(1)
            .and_then(|v| v.strip_prefix("# version "))
            != Some(&self.version)
        {
            return Err("unsupported inventory version");
        }
        let public: BTreeSet<_> = MAPPING.lines().skip(3).collect();
        let mut index = BTreeMap::new();
        let mut paths = BTreeSet::new();
        let mut deprecated = 0;
        for op in &self.operations {
            let row = format!(
                "{}\t{}\t{}\t{}\t{}",
                op.method, op.path, op.operation_id, op.deprecated, op.issue
            );
            if op.version != self.version
                || op.status != "untested"
                || !public.contains(row.as_str())
            {
                return Err("inventory entry differs from the public mapping");
            }
            if index
                .insert((op.method.as_str(), op.path.as_str()), Evidence::default())
                .is_some()
            {
                return Err("duplicate inventory operation");
            }
            deprecated += usize::from(op.deprecated);
            paths.insert(&op.path);
        }
        if index.is_empty()
            || index.len() != self.summary.operations
            || paths.len() != self.summary.paths
            || deprecated != self.summary.deprecated
        {
            return Err("inconsistent inventory counts");
        }
        Ok(index)
    }
}

impl Comparison {
    fn validate(&self, version: &str) -> Result<(), &'static str> {
        self.reference.validate(version)?;
        self.observed.validate(version)?;
        if self.steps.is_empty() {
            return Err("empty comparison");
        }
        let mut counts = ComparisonCounts::default();
        let mut operations = BTreeSet::new();
        let mut paths = BTreeSet::new();
        let mut hidden = 0;
        for (index, step) in self.steps.iter().enumerate() {
            if !step.valid(index + 1) {
                return Err("inconsistent comparison step");
            }
            // The compare command's summary only counts reference steps.
            if step.expected_status.is_none() {
                continue;
            }
            match step.transport {
                Transport::Http => {
                    counts.http += 1;
                    if let Some(path) = &step.path {
                        paths.insert(path);
                        operations.insert((&step.method, path));
                    } else {
                        hidden += 1;
                    }
                }
                Transport::Websocket => counts.websocket += 1,
                Transport::Streaming => counts.streaming += 1,
                Transport::Hls => counts.hls += 1,
            }
        }
        // Redacted paths cannot be deduplicated beyond these bounds.
        counts.paths = self.summary.paths;
        counts.operations = self.summary.operations;
        if counts != self.summary
            || counts.paths > counts.operations
            || !(paths.len()..=paths.len() + hidden).contains(&counts.paths)
            || !(operations.len()..=operations.len() + hidden).contains(&counts.operations)
        {
            return Err("inconsistent comparison counts");
        }
        Ok(())
    }
}

fn coverage(inventory: Inventory, comparison: Comparison) -> Result<(Value, bool), &'static str> {
    let mut index = inventory.index()?;
    comparison.validate(&inventory.version)?;
    let eligible = comparison.reference.source == Source::Jellyfin
        && comparison.observed.source == Source::Gms;
    let mut extra = ComparisonCounts::default();
    let mut failed_steps = 0;
    for step in &comparison.steps {
        failed_steps += usize::from(step.status == Status::Failed);
        match step.transport {
            Transport::Websocket => extra.websocket += 1,
            Transport::Streaming => extra.streaming += 1,
            Transport::Hls => extra.hls += 1,
            Transport::Http => {
                let key = (
                    step.method.as_str(),
                    step.path.as_deref().unwrap_or_default(),
                );
                if let Some(row) = index.get_mut(&key) {
                    match step.status {
                        Status::Passed => row.matched += 1,
                        Status::Failed => row.failed += 1,
                    }
                } else {
                    extra.http += 1;
                }
            }
        }
    }
    let mut partial = 0;
    let mut failed = 0;
    let mut rows = Vec::new();
    for op in &inventory.operations {
        let evidence = &index[&(op.method.as_str(), op.path.as_str())];
        let status = if eligible && evidence.failed > 0 {
            failed += 1;
            "failed"
        } else if eligible && evidence.matched > 0 {
            partial += 1;
            "partial"
        } else {
            "untested"
        };
        rows.push(json!({
            "version": op.version, "method": op.method, "path": op.path,
            "operationId": op.operation_id, "issue": op.issue, "deprecated": op.deprecated,
            "status": status, "matchedSteps": evidence.matched, "failedSteps": evidence.failed
        }));
    }
    Ok((
        json!({
            "version": inventory.version, "reference": comparison.reference, "observed": comparison.observed,
            "evidence": if eligible { "partial-scenarios" } else { "tool-only" },
            "summary": {
                "operations": rows.len(), "paths": inventory.summary.paths, "deprecated": inventory.summary.deprecated,
                "partial": partial, "failed": failed, "untested": rows.len() - partial - failed,
                "steps": comparison.steps.len(), "failedSteps": failed_steps,
            },
            "supplementary": {
                "websocket": extra.websocket, "streaming": extra.streaming,
                "hls": extra.hls, "unmappedHttp": extra.http,
            },
            "operations": rows
        }),
        failed_steps == 0,
    ))
}

fn run() -> Result<bool, &'static str> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.iter().any(|v| v == "--help" || v == "-h") {
        println!("{USAGE}\nReport partial scenario evidence and untested operations as JSON.");
        return Ok(true);
    }
    if args.iter().any(|v| v == "--version") {
        println!("coverage {}", env!("CARGO_PKG_VERSION"));
        return Ok(true);
    }
    let [inventory, comparison] = args.as_slice() else {
        return Err(USAGE);
    };
    // Neither parser diagnostics nor file names are safe to publish.
    let inventory = fs::read(inventory).map_err(|_| "cannot read inventory")?;
    let comparison = fs::read(comparison).map_err(|_| "cannot read comparison")?;
    let inventory = serde_json::from_slice(&inventory).map_err(|_| "invalid inventory JSON")?;
    let comparison = serde_json::from_slice(&comparison).map_err(|_| "invalid comparison JSON")?;
    let (result, matched) = coverage(inventory, comparison)?;
    serde_json::to_writer_pretty(io::stdout().lock(), &result)
        .map_err(|_| "cannot write report")?;
    Ok(matched)
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

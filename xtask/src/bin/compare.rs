// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;
use std::{env, fs, io};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Synthetic,
    Jellyfin,
    Gms,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Http,
    Websocket,
    Streaming,
    Hls,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    source: Source,
    version: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    name: String,
    transport: Transport,
    method: String,
    path: String,
    status: u16,
    headers: BTreeMap<String, String>,
    body: Value,
    state: Value,
    #[serde(default)]
    ids: BTreeMap<String, String>,
    #[serde(default)]
    times: BTreeSet<String>,
}

impl Trace {
    fn read(path: &Path) -> Result<Self, &'static str> {
        let bytes = fs::read(path).map_err(|_| "cannot read file")?;
        // Serde diagnostics can contain arbitrary values and field names.
        let mut parser = serde_json::Deserializer::from_slice(&bytes);
        let value = UniqueJson
            .deserialize(&mut parser)
            .map_err(|_| "invalid trace JSON")?;
        parser.end().map_err(|_| "trailing data")?;
        // Serde also accepts positional arrays for structs. Require named fields.
        if !value["source"].is_string()
            || value["steps"].as_array().is_none_or(|steps| {
                steps.is_empty() || steps.iter().any(|s| !s["transport"].is_string())
            })
        {
            return Err("expected a trace object with named steps");
        }
        let mut trace: Trace = serde_json::from_value(value).map_err(|_| "invalid trace fields")?;
        let mut parts = trace.version.split('.');
        if !(2..=4).contains(&parts.clone().count())
            || parts.any(|s| s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("invalid version");
        }
        let mut names = BTreeSet::new();
        for step in &mut trace.steps {
            if step.name.trim().is_empty() || !names.insert(&step.name) {
                return Err("missing or duplicate step name");
            }
            if !matches!(
                step.method.as_str(),
                "GET" | "POST" | "PUT" | "DELETE" | "HEAD" | "PATCH" | "OPTIONS" | "TRACE"
            ) || !step.path.starts_with('/')
                || !(100..=599).contains(&step.status)
            {
                return Err("invalid method, path or status");
            }
            for (name, value) in std::mem::take(&mut step.headers) {
                if name.is_empty()
                    || step
                        .headers
                        .insert(name.to_ascii_lowercase(), value)
                        .is_some()
                {
                    return Err("empty or duplicate header");
                }
            }
        }
        Ok(trace)
    }
}

impl Step {
    fn target(&self, pointer: &str) -> Option<&str> {
        if pointer
            .split('~')
            .skip(1)
            .any(|s| !s.starts_with(['0', '1']))
        {
            return None;
        }
        let (section, rest) = pointer.strip_prefix('/')?.split_once('/')?;
        let value = match section {
            "body" => &self.body,
            "state" => &self.state,
            _ => return None,
        };
        value.pointer(&format!("/{rest}"))?.as_str()
    }

    fn validate_rules(&self) -> Result<(), &'static str> {
        for (pointer, context) in &self.ids {
            if context.trim().is_empty()
                || self.target(pointer).is_none_or(|id| id.trim().is_empty())
            {
                return Err("invalid ID rule");
            }
        }
        for pointer in &self.times {
            if self.ids.contains_key(pointer) || !self.target(pointer).is_some_and(timestamp) {
                return Err("invalid timestamp rule");
            }
        }
        Ok(())
    }

    // Only public contract templates and the fixed synthetic examples may be printed.
    fn public_path(&self) -> Option<&str> {
        let known = match self.transport {
            Transport::Http => include_str!("../../../contracts/jellyfin.tsv")
                .lines()
                .any(|row| {
                    let mut fields = row.split('\t');
                    fields.next() == Some(&self.method) && fields.next() == Some(&self.path)
                }),
            Transport::Websocket => self.path == "/socket",
            Transport::Streaming => self.path == "/fixture/stream/{itemId}",
            Transport::Hls => self.path == "/fixture/{itemId}/index.m3u8",
        };
        known.then_some(&self.path)
    }
}

// Require a UTC date and time, with optional fractional seconds. Numeric
// playback positions and durations cannot be hidden behind timestamp rules.
fn timestamp(text: &str) -> bool {
    let Some(utc) = text
        .strip_suffix('Z')
        .or_else(|| text.strip_suffix("+00:00"))
    else {
        return false;
    };
    let whole = match utc.split_once('.') {
        Some((whole, part)) if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) => {
            whole
        }
        Some(_) => return false,
        None => utc,
    };
    if whole.len() != 19
        || !whole
            .bytes()
            .zip(b"0000-00-00T00:00:00")
            .all(|(byte, &mark)| {
                if mark == b'0' {
                    byte.is_ascii_digit()
                } else {
                    byte == mark
                }
            })
    {
        return false;
    }
    let Ok(year) = whole[..4].parse::<u16>() else {
        return false;
    };
    let days = match &whole[5..7] {
        "02" if year.is_multiple_of(4)
            && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
        {
            "29"
        }
        "02" => "28",
        "04" | "06" | "09" | "11" => "30",
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => "31",
        _ => return false,
    };
    ("01"..=days).contains(&&whole[8..10])
        && &whole[11..13] <= "23"
        && &whole[14..16] <= "59"
        && &whole[17..] <= "59"
}

#[derive(Default)]
struct Ids<'a> {
    forward: BTreeMap<(&'a str, &'a str), &'a str>,
    assigned: BTreeSet<(&'a str, &'a str)>,
}

impl<'a> Ids<'a> {
    fn matches(&mut self, context: &'a str, left: &'a str, right: &'a str) -> bool {
        if let Some(previous) = self.forward.get(&(context, left)) {
            return *previous == right;
        }
        if right.trim().is_empty() || !self.assigned.insert((context, right)) {
            return false;
        }
        self.forward.insert((context, left), right);
        true
    }
}

// Map arbitrary JSON keys (including user-supplied names) to a placeholder.
fn public_key(name: &str) -> &str {
    match name {
        "Id"
        | "UserId"
        | "ItemId"
        | "User"
        | "Name"
        | "Items"
        | "Type"
        | "DateCreated"
        | "UserData"
        | "IsFavorite"
        | "PlaybackPositionTicks"
        | "MessageType"
        | "accept-ranges"
        | "content-type"
        | "content-length"
        | "content-range"
        | "upgrade" => name,
        _ => "*",
    }
}

struct Comparison<'a, 'run> {
    reference: &'a Step,
    ids: &'run mut Ids<'a>,
    differences: BTreeSet<String>,
}

impl<'a> Comparison<'a, '_> {
    fn visit(
        &mut self,
        pointer: &str,
        display: &str,
        left: Option<&'a Value>,
        right: Option<&'a Value>,
    ) {
        match (left, right) {
            (Some(Value::Object(a)), Some(Value::Object(b))) => {
                for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                    let token = key.replace('~', "~0").replace('/', "~1");
                    self.visit(
                        &format!("{pointer}/{token}"),
                        &format!("{display}/{}", public_key(key)),
                        a.get(key),
                        b.get(key),
                    );
                }
            }
            (Some(Value::Array(a)), Some(Value::Array(b))) => {
                for index in 0..a.len().max(b.len()) {
                    self.visit(
                        &format!("{pointer}/{index}"),
                        &format!("{display}/{index}"),
                        a.get(index),
                        b.get(index),
                    );
                }
            }
            (Some(Value::String(a)), Some(Value::String(b)))
                if self.reference.ids.contains_key(pointer) =>
            {
                if !self.ids.matches(&self.reference.ids[pointer], a, b) {
                    self.differences.insert(display.into());
                }
            }
            (Some(Value::String(_)), Some(Value::String(b)))
                if self.reference.times.contains(pointer) && timestamp(b) => {}
            _ if left != right => {
                self.differences.insert(display.into());
            }
            _ => {}
        }
    }

    fn compare(mut self, observed: &'a Step) -> BTreeSet<String> {
        let expected = self.reference;
        for (field, differs) in [
            ("name", expected.name != observed.name),
            ("transport", expected.transport != observed.transport),
            ("method", expected.method != observed.method),
            ("path", expected.path != observed.path),
            ("status", expected.status != observed.status),
        ] {
            if differs {
                self.differences.insert(field.into());
            }
        }
        for key in expected.headers.keys().chain(observed.headers.keys()) {
            if expected.headers.get(key) != observed.headers.get(key) {
                self.differences
                    .insert(format!("/headers/{}", public_key(key)));
            }
        }
        self.visit("/body", "/body", Some(&expected.body), Some(&observed.body));
        self.visit(
            "/state",
            "/state",
            Some(&expected.state),
            Some(&observed.state),
        );
        self.differences
    }
}

fn report(reference: &Trace, observed: &Trace) -> Result<(Value, bool), &'static str> {
    let mut ids = Ids::default();
    let mut steps = Vec::new();
    let mut passed = true;
    for index in 0..reference.steps.len().max(observed.steps.len()) {
        let expected = reference.steps.get(index);
        let actual = observed.steps.get(index);
        if let Some(step) = expected {
            step.validate_rules()?;
        }
        let (step, differences) = match (expected, actual) {
            (Some(a), Some(b)) => {
                if (!b.ids.is_empty() && a.ids != b.ids)
                    || (!b.times.is_empty() && a.times != b.times)
                {
                    return Err("candidate cannot change comparison rules");
                }
                let comparison = Comparison {
                    reference: a,
                    ids: &mut ids,
                    differences: BTreeSet::new(),
                };
                (a, comparison.compare(b))
            }
            (Some(a), None) => (a, BTreeSet::from(["missing".into()])),
            (None, Some(b)) => (b, BTreeSet::from(["unexpected".into()])),
            (None, None) => unreachable!(),
        };
        passed &= differences.is_empty();
        steps.push(json!({
            "step": index + 1,
            "transport": step.transport,
            "method": step.method,
            "path": step.public_path(),
            "expectedStatus": expected.map(|s| s.status),
            "observedStatus": actual.map(|s| s.status),
            "status": if differences.is_empty() { "passed" } else { "failed" },
            "differences": differences,
        }));
    }
    let count = |transport| {
        reference
            .steps
            .iter()
            .filter(|s| s.transport == transport)
            .count()
    };
    let http = reference
        .steps
        .iter()
        .filter(|s| s.transport == Transport::Http);
    let operations = http
        .clone()
        .map(|s| (&s.method, &s.path))
        .collect::<BTreeSet<_>>();
    let paths = http.map(|s| &s.path).collect::<BTreeSet<_>>();
    Ok((
        json!({
            "reference": {"source": reference.source, "version": reference.version},
            "observed": {"source": observed.source, "version": observed.version},
            "summary": {
                "operations": operations.len(),
                "paths": paths.len(),
                "http": count(Transport::Http),
                "websocket": count(Transport::Websocket),
                "streaming": count(Transport::Streaming),
                "hls": count(Transport::Hls),
            },
            "steps": steps
        }),
        passed,
    ))
}

fn run() -> Result<bool, String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [reference, observed] = args.as_slice() else {
        return Err("Usage: compare <reference.json> <observed.json>".into());
    };
    let reference = Trace::read(Path::new(reference)).map_err(|why| format!("Reference: {why}"))?;
    let observed = Trace::read(Path::new(observed)).map_err(|why| format!("Observed: {why}"))?;
    let (result, passed) = report(&reference, &observed)?;
    serde_json::to_writer_pretty(io::stdout().lock(), &result)
        .map_err(|_| "cannot write report")?;
    Ok(passed)
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}

// A regular serde_json::Value keeps the last occurrence of a key. Reject
// ambiguous input recursively, including headers, ID rules and nested bodies.
struct UniqueJson;

impl<'de> DeserializeSeed<'de> for UniqueJson {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for UniqueJson {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("JSON without duplicate keys")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(A::Error::custom("duplicate key"));
            }
            object.insert(key, map.next_value_seed(UniqueJson)?);
        }
        Ok(Value::Object(object))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(UniqueJson)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }
}

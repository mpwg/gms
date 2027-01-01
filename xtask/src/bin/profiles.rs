// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const USAGE: &str = "profiles [<samples.json> [<run.json>]]";
const REQUIRED: &str = include_str!("../../../contracts/media/required.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    container: String,
    tracks: Vec<RequiredTrack>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredTrack {
    id: String,
    kind: Kind,
    profile: String,
    decoder: u32,
    #[serde(default)]
    external: bool,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Synthetic,
    Media,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    scope: Scope,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    id: String,
    version: String,
    source: String,
    rights: String,
    oracle: String,
    container: String,
    tracks: Vec<Track>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Track {
    id: String,
    profile: String,
    language: String,
    default: bool,
    forced: bool,
    external: bool,
    references: Vec<Reference>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    stage: Stage,
    target: Option<String>,
    units: Vec<Unit>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Unit {
    pts_ns: i64,
    data: Payload,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Detect,
    Original,
    Remux,
    Decode,
    Filter,
    Encode,
    Segment,
}

impl Stage {
    const ALL: [Self; 7] = [
        Self::Detect,
        Self::Original,
        Self::Remux,
        Self::Decode,
        Self::Filter,
        Self::Encode,
        Self::Segment,
    ];

    fn owner(self, track: &RequiredTrack, container: &str) -> Option<u32> {
        use Kind::*;
        Some(match self {
            Self::Detect if track.external => 54,
            Self::Detect if container == "mp4" => 38,
            Self::Detect => 39,
            Self::Original if track.external => 73,
            Self::Original => 42,
            Self::Remux => 63,
            Self::Decode => track.decoder,
            Self::Filter => match track.kind {
                Video
                    if track.profile.contains("Dolby Vision")
                        || track.profile.ends_with("HDR10+") =>
                {
                    76
                }
                Video if track.profile.ends_with("HDR10") => 71,
                Video => 70,
                Audio => 66,
                Subtitle => track.decoder,
            },
            Self::Encode => match track.kind {
                Video => 72,
                Audio => 67,
                Subtitle => return None,
            },
            Self::Segment => 64,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    scope: Scope,
    module: String,
    version: String,
    observations: Vec<Observation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    sample: String,
    version: String,
    track: String,
    stage: Stage,
    target: Option<String>,
    result: Outcome,
    native_codec: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Outcome {
    Header {
        container: String,
        profile: String,
        language: String,
        default: bool,
        forced: bool,
        external: bool,
    },
    Units(Vec<Unit>),
    Missing(String),
}

fn compare(
    sample: &Sample,
    track: &Track,
    reference: Option<&Reference>,
    observation: &Observation,
    cell: &mut Value,
) -> Result<&'static str, String> {
    let matches = match &observation.result {
        Outcome::Missing(reason) => {
            cell["reason"] = json!(reason);
            return Ok("missing");
        }
        Outcome::Header {
            container,
            profile,
            language,
            default,
            forced,
            external,
        } if observation.stage == Stage::Detect => {
            container == &sample.container
                && profile == &track.profile
                && language == &track.language
                && *default == track.default
                && *forced == track.forced
                && *external == track.external
        }
        Outcome::Units(actual) => {
            let expected = &reference
                .ok_or("no reference units for this measurement")?
                .units;
            cell["expected"] = json!(expected.len());
            cell["actual"] = json!(actual.len());
            if actual != expected {
                let index = expected
                    .iter()
                    .zip(actual)
                    .take_while(|(a, b)| a == b)
                    .count();
                cell["first_difference"] = json!(index);
                false
            } else {
                true
            }
        }
        _ => return Err("only detection accepts a header".into()),
    };
    if let Some(library) = &observation.native_codec {
        cell["native_codec"] = json!(library);
        cell["values_match"] = json!(matches);
        Ok("excluded")
    } else if matches {
        Ok("verified")
    } else {
        Ok("mismatch")
    }
}

fn validate_samples<'a>(
    manifest: &'a Manifest,
    cases: &[Case],
) -> Result<BTreeMap<&'a str, &'a Sample>, String> {
    let mut samples = BTreeMap::new();
    for sample in &manifest.samples {
        if [
            &sample.source,
            &sample.version,
            &sample.rights,
            &sample.oracle,
        ]
        .iter()
        .any(|s| s.trim().is_empty())
        {
            return Err(format!("missing sample metadata for {}", sample.id));
        }
        let case = cases
            .iter()
            .find(|c| c.id == sample.id && c.container == sample.container)
            .ok_or_else(|| format!("unknown sample or container for {}", sample.id))?;
        if samples.insert(sample.id.as_str(), sample).is_some() {
            return Err(format!("duplicate sample {}", sample.id));
        }
        let mut ids = BTreeSet::new();
        for track in &sample.tracks {
            if track.language.trim().is_empty() {
                return Err(format!("missing language for {}/{}", sample.id, track.id));
            }
            let spec = case
                .tracks
                .iter()
                .find(|r| {
                    r.id == track.id && r.profile == track.profile && r.external == track.external
                })
                .ok_or_else(|| {
                    format!("unexpected track or profile for {}/{}", sample.id, track.id)
                })?;
            if !ids.insert(&track.id) {
                return Err(format!("duplicate track {}/{}", sample.id, track.id));
            }
            let mut keys = BTreeSet::new();
            for r in &track.references {
                if r.stage == Stage::Remux
                    && !cases
                        .iter()
                        .any(|c| Some(&c.container) == r.target.as_ref())
                {
                    return Err(format!(
                        "unknown remux target for {}/{}",
                        sample.id, track.id
                    ));
                }
                let needs_target = matches!(
                    r.stage,
                    Stage::Remux | Stage::Filter | Stage::Encode | Stage::Segment
                );
                if r.stage == Stage::Detect
                    || r.stage.owner(spec, &case.container).is_none()
                    || r.units.is_empty()
                    || r.target.as_ref().is_some_and(|s| s.trim().is_empty())
                    || (r.stage == Stage::Original
                        && (r.units.len() != 1 || r.units[0].pts_ns != 0))
                    || needs_target != r.target.is_some()
                    || !keys.insert((r.stage, &r.target))
                {
                    return Err(format!(
                        "invalid or duplicate reference for {}/{}",
                        sample.id, track.id
                    ));
                }
            }
        }
    }

    Ok(samples)
}

type Key<'a> = (&'a str, &'a str, &'a str, Stage, Option<&'a str>);

fn index_run<'a>(
    scope: &Scope,
    run: Option<&'a Run>,
) -> Result<BTreeMap<Key<'a>, &'a Observation>, String> {
    let mut observations = BTreeMap::new();
    if let Some(run) = run {
        if run.module.trim().is_empty() || run.version.trim().is_empty() {
            return Err("missing module name or version".into());
        }
        if *scope != run.scope {
            return Err("different scopes".into());
        }
        for o in &run.observations {
            if o.native_codec.as_ref().is_some_and(|s| s.trim().is_empty())
                || matches!(&o.result, Outcome::Missing(reason) if reason.trim().is_empty() || o.native_codec.is_some())
            {
                return Err("invalid missing or excluded evidence".into());
            }
            let key: Key<'_> = (
                &o.sample,
                &o.version,
                &o.track,
                o.stage,
                o.target.as_deref(),
            );
            if observations.insert(key, o).is_some() {
                return Err(format!(
                    "duplicate observation for {}/{}",
                    o.sample, o.track
                ));
            }
        }
    }

    Ok(observations)
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    metadata: Value,
    #[serde(flatten)]
    columns: BTreeMap<Stage, Vec<Value>>,
}

fn inventory(manifest: Manifest, run: Option<Run>) -> Result<Value, String> {
    let cases: Vec<Case> = serde_json::from_str(REQUIRED).map_err(|e| e.to_string())?;
    let samples = validate_samples(&manifest, &cases)?;
    let mut observations = index_run(&manifest.scope, run.as_ref())?;
    let mut rows = BTreeMap::new();
    let mut open = Vec::new();
    let mut summary = BTreeMap::from([("verified", 0usize)]);
    for case in &cases {
        let sample = samples.get(case.id.as_str()).copied();
        for spec in &case.tracks {
            let key = format!("{}/{}", case.id, spec.id);
            let mut metadata = json!({
                "container": case.container, "kind": spec.kind,
                "profile": spec.profile, "external": spec.external
            });
            let input = sample.and_then(|sample| {
                sample
                    .tracks
                    .iter()
                    .find(|t| t.id == spec.id)
                    .map(|t| (sample, t))
            });
            let mut refs = BTreeMap::<Stage, Vec<Option<&Reference>>>::new();
            if let Some((sample, track)) = input {
                metadata["version"] = json!(sample.version);
                metadata["source"] = json!(sample.source);
                metadata["rights"] = json!(sample.rights);
                metadata["oracle"] = json!(sample.oracle);
                metadata["language"] = json!(track.language);
                metadata["default"] = json!(track.default);
                metadata["forced"] = json!(track.forced);
                for r in &track.references {
                    refs.entry(r.stage).or_default().push(Some(r));
                }
            } else {
                open.push(key.clone());
            }
            let mut columns = BTreeMap::new();
            for stage in Stage::ALL {
                let issue = stage.owner(spec, &case.container);
                let mut cells = Vec::new();
                // Even an absent sample must retain all seven columns.
                for reference in refs.remove(&stage).unwrap_or_else(|| vec![None]) {
                    let target = reference.and_then(|r| r.target.as_deref());
                    let mut cell = json!({"issue":issue, "target":target});
                    let status = if issue.is_none() {
                        "not_applicable"
                    } else if let Some((sample, track)) = input
                        && let Some(o) = observations.remove(&(
                            case.id.as_str(),
                            sample.version.as_str(),
                            spec.id.as_str(),
                            stage,
                            target,
                        ))
                    {
                        compare(sample, track, reference, o, &mut cell)?
                    } else {
                        "untested"
                    };
                    *summary.entry(status).or_default() += 1;
                    cell["status"] = json!(status);
                    cells.push(cell);
                }
                columns.insert(stage, cells);
            }
            rows.insert(key, Row { metadata, columns });
        }
    }
    if let Some(o) = observations.values().next() {
        return Err(format!(
            "unmatched observation for {}/{} at version {}",
            o.sample, o.track, o.version
        ));
    }
    Ok(json!({
        "scope": manifest.scope,
        "module": run.as_ref().map(|r| &r.module),
        "version": run.as_ref().map(|r| &r.version),
        "rows": rows,
        "open": open,
        "summary": summary
    }))
}

fn read(path: &Path) -> io::Result<String> {
    if path == "-" {
        io::read_to_string(io::stdin())
    } else {
        fs::read_to_string(path)
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}\nUse - for stdin. See contracts/media/README.md for the JSON formats.");
        return Ok(());
    }
    if args.len() > 2 || args.iter().filter(|a| *a == "-").count() > 1 {
        return Err(USAGE.into());
    }
    let manifest = match args.first() {
        Some(path) => serde_json::from_str(&read(path)?)?,
        None => Manifest {
            scope: Scope::Media,
            samples: Vec::new(),
        },
    };
    let run = args
        .get(1)
        .map(|path| read(path))
        .transpose()?
        .map(|s| serde_json::from_str(&s))
        .transpose()?;
    serde_json::to_writer_pretty(io::stdout().lock(), &inventory(manifest, run)?)?;
    Ok(())
}

#[derive(Deserialize, PartialEq)]
#[serde(try_from = "String")]
struct Payload(String);

impl TryFrom<String> for Payload {
    type Error = &'static str;

    fn try_from(data: String) -> Result<Self, Self::Error> {
        let bytes = data.strip_prefix("sha256:").unwrap_or(&data);
        if bytes.is_empty()
            || !bytes.len().is_multiple_of(2)
            || (bytes.len() != data.len() && bytes.len() != 64)
            || !bytes
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err("expected non-empty lowercase hex or sha256:<64 lowercase hex digits>");
        }
        Ok(Self(data))
    }
}

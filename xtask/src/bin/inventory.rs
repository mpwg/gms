// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, Visitor};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fs, io};

const USAGE: &str = "inventory <openapi.json> <mapping.tsv> [<previous-openapi.json>]";
const HEADER: &str = "# method\tpath\toperationId\tdeprecated\tissue";

fn main() -> ExitCode {
    let paths: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
    if paths.iter().any(|p| p == "-h" || p == "--help") {
        println!("{USAGE}\nValidate the HTTP operation mapping and write the inventory as JSON.");
        return ExitCode::SUCCESS;
    }
    if !(2..=3).contains(&paths.len()) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match run(&paths) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(paths: &[PathBuf]) -> Result<(), Box<dyn std::error::Error>> {
    let read = |file: &PathBuf| {
        fs::read_to_string(file).map_err(|error| format!("{}: {error}", file.display()))
    };
    let current = parse_contract(&read(&paths[0])?)?;
    let mapping = read(&paths[1])?;
    let previous = paths.get(2).map(read).transpose()?;
    let previous = previous.as_deref().map(parse_contract).transpose()?;
    let report = inventory(&current, &mapping, previous.as_ref())?;
    serde_json::to_writer_pretty(io::stdout().lock(), &report)?;
    Ok(())
}

// A plain Value silently overwrites duplicate keys. Check the three maps that
// establish operation identity before handing the remaining data to serde_json.
enum ContractMap {
    Root,
    Paths,
    PathItem,
}

impl<'de> DeserializeSeed<'de> for ContractMap {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ContractMap {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("an OpenAPI object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(A::Error::custom(format!("Duplicate OpenAPI key {key}")));
            }
            let value = match self {
                Self::Root if key == "paths" => map.next_value_seed(Self::Paths)?,
                Self::Paths if key.starts_with('/') => map.next_value_seed(Self::PathItem)?,
                _ => map.next_value()?,
            };
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

fn parse_contract(text: &str) -> serde_json::Result<Value> {
    let mut parser = serde_json::Deserializer::from_str(text);
    let document = ContractMap::Root.deserialize(&mut parser)?;
    parser.end()?;
    Ok(document)
}

type Key<'a> = (String, &'a str);

#[derive(Debug, PartialEq)]
struct Metadata<'a> {
    id: &'a str,
    deprecated: bool,
}

struct Assignment<'a> {
    expected: Metadata<'a>,
    issue: u32,
}

fn assignments<'a>(
    table: &'a str,
    version: &str,
) -> Result<BTreeMap<Key<'a>, Assignment<'a>>, String> {
    let mut lines = table.lines();
    if lines.next() != Some("# SPDX-License-Identifier: AGPL-3.0-or-later") {
        return Err("TSV: missing SPDX header".into());
    }
    let declared = lines
        .next()
        .and_then(|line| line.strip_prefix("# version "))
        .ok_or("TSV: missing version")?;
    if declared != version {
        return Err(format!(
            "TSV version {declared} does not match contract version {version}"
        ));
    }
    if lines.next() != Some(HEADER) {
        return Err(format!("TSV: expected {HEADER}"));
    }

    let mut owners = BTreeMap::new();
    for (index, row) in lines.enumerate() {
        let line = index + 4;
        let fields: Vec<_> = row.split('\t').collect();
        let [method, path, id, flag, issue] = fields.as_slice() else {
            return Err(format!("TSV line {line}: expected five columns"));
        };
        let deprecated = flag
            .parse()
            .map_err(|_| format!("TSV line {line}: deprecated must be true or false"))?;
        // HTTP test owners listed in #2, including deprecated operations.
        let issue = match issue.parse() {
            Ok(number @ (35 | 36 | 41..=44 | 47 | 88..=103)) => number,
            _ => {
                return Err(format!(
                    "TSV line {line}: #{issue} is not a subtask of the HTTP contract"
                ));
            }
        };
        let assignment = Assignment {
            expected: Metadata { id, deprecated },
            issue,
        };
        if owners
            .insert((method.to_string(), *path), assignment)
            .is_some()
        {
            return Err(format!(
                "TSV line {line}: duplicate assignment for {method} {path}"
            ));
        }
    }
    Ok(owners)
}

fn operations(document: &Value) -> Result<BTreeMap<Key<'_>, Metadata<'_>>, String> {
    let paths = document["paths"]
        .as_object()
        .ok_or("OpenAPI: missing paths object")?;
    let mut operations = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for (path, item) in paths {
        if path.starts_with("x-") {
            continue;
        }
        if !path.starts_with('/') {
            return Err(format!("Invalid path template {path}"));
        }
        for (verb, operation) in item
            .as_object()
            .ok_or_else(|| format!("{path}: missing path item object"))?
        {
            match verb.as_str() {
                "get" | "post" | "put" | "delete" | "head" | "options" | "patch" | "trace" => {}
                "parameters" | "description" | "summary" | "servers" => continue,
                extension if extension.starts_with("x-") => continue,
                _ => return Err(format!("Unknown path item field {verb} at {path}")),
            }
            let method = verb.to_ascii_uppercase();
            let id = operation["operationId"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| format!("{method} {path}: missing operationId"))?;
            if !ids.insert(id) {
                return Err(format!("{method} {path}: duplicate operationId {id}"));
            }
            let deprecated = match operation.get("deprecated") {
                None => false,
                Some(Value::Bool(value)) => *value,
                _ => return Err(format!("{method} {path}: deprecated must be a boolean")),
            };
            operations.insert((method, path.as_str()), Metadata { id, deprecated });
        }
    }
    Ok(operations)
}

fn pointer_token(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

#[derive(Default)]
struct Difference {
    fields: BTreeSet<String>,
    references: BTreeSet<String>,
}

impl Difference {
    fn compare(&mut self, location: &str, before: Option<&Value>, after: Option<&Value>) {
        match (before, after) {
            (Some(Value::Object(old)), Some(Value::Object(new))) => {
                for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
                    let (left, right) = (old.get(key), new.get(key));
                    if key == "$ref"
                        && left == right
                        && let Some(Value::String(reference)) = left
                    {
                        self.references.insert(reference.clone());
                    } else if key == "required"
                        && [left, right].iter().any(|v| v.is_some_and(Value::is_array))
                    {
                        // Each name identifies one required property, independently of array order.
                        let names = |v: Option<&Value>| {
                            v.and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(pointer_token)
                                .collect::<BTreeSet<_>>()
                        };
                        for name in names(left).symmetric_difference(&names(right)) {
                            self.fields.insert(format!("{location}/required/{name}"));
                        }
                    } else {
                        self.compare(&format!("{location}/{}", pointer_token(key)), left, right);
                    }
                }
            }
            (Some(Value::Array(old)), Some(Value::Array(new))) => {
                for index in 0..old.len().max(new.len()) {
                    self.compare(
                        &format!("{location}/{index}"),
                        old.get(index),
                        new.get(index),
                    );
                }
            }
            _ if before != after => {
                self.fields.insert(location.to_owned());
            }
            _ => {}
        }
    }

    fn between(
        old: &Value,
        new: &Value,
        (method, path): &Key<'_>,
    ) -> Result<BTreeSet<String>, String> {
        let mut diff = Self::default();
        let base = format!("#/paths/{}", pointer_token(path));
        let verb = method.to_ascii_lowercase();
        let before = &old["paths"][path];
        let after = &new["paths"][path];
        diff.compare(
            &format!("{base}/parameters"),
            before.get("parameters"),
            after.get("parameters"),
        );
        for field in [
            "operationId",
            "deprecated",
            "parameters",
            "requestBody",
            "responses",
            "security",
        ] {
            diff.compare(
                &format!("{base}/{verb}/{field}"),
                before[&verb].get(field),
                after[&verb].get(field),
            );
        }

        // Even unchanged references can point to changed schemas. Follow each once per operation,
        // keeping cycles and long reference chains off the call stack.
        let mut visited = BTreeSet::new();
        while let Some(reference) = diff.references.pop_first() {
            if !visited.insert(reference.clone()) {
                continue;
            }
            let pointer = reference
                .strip_prefix('#')
                .ok_or_else(|| format!("Unsupported external reference {reference}"))?;
            let (left, right) = old
                .pointer(pointer)
                .zip(new.pointer(pointer))
                .ok_or_else(|| format!("{method} {path}: missing reference target {reference}"))?;
            diff.compare(&reference, Some(left), Some(right));
        }
        Ok(diff.fields)
    }
}

fn changes(
    previous: &Value,
    current: &Value,
    keys: &BTreeMap<Key<'_>, Metadata<'_>>,
) -> Result<Vec<Value>, String> {
    let old = operations(previous)?;
    let mut changes = Vec::new();
    for key in old.keys().chain(keys.keys()).collect::<BTreeSet<_>>() {
        let (kind, fields) = if !old.contains_key(key) {
            ("added", BTreeSet::new())
        } else if !keys.contains_key(key) {
            ("removed", BTreeSet::new())
        } else {
            let fields = Difference::between(previous, current, key)?;
            if fields.is_empty() {
                continue;
            }
            ("changed", fields)
        };
        changes.push(json!({"method":key.0,"path":key.1,"kind":kind,"fields":fields}));
    }
    Ok(changes)
}

fn version(document: &Value) -> Result<&str, &'static str> {
    document["info"]["version"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("OpenAPI: missing info.version")
}

fn inventory(document: &Value, mapping: &str, previous: Option<&Value>) -> Result<Value, String> {
    let previous_version = previous.map(version).transpose()?;
    let version = version(document)?;
    let mut owners = assignments(mapping, version)?;
    let operations = operations(document)?;
    let mut errors = Vec::new();
    let mut rows = Vec::new();
    let mut deprecated = 0;
    let mut templates = BTreeSet::new();
    for (key, meta) in &operations {
        let (method, path) = key;
        let Some(owner) = owners.remove(key) else {
            errors.push(format!("Missing assignment for {method} {path}"));
            continue;
        };
        if owner.expected != *meta {
            errors.push(format!(
                "{method} {path}: operationId/deprecated is {}/{} in the TSV and {}/{} in the contract",
                owner.expected.id, owner.expected.deprecated, meta.id, meta.deprecated
            ));
            continue;
        }
        deprecated += usize::from(meta.deprecated);
        templates.insert(path);
        rows.push(json!({
            "version": version,
            "method": method,
            "path": path,
            "operationId": meta.id,
            "deprecated": meta.deprecated,
            "issue": owner.issue,
            "status": "untested",
        }));
    }
    for (method, path) in owners.keys() {
        errors.push(format!("Stale assignment for {method} {path}"));
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok(json!({
        "version": version,
        "summary": {"operations": rows.len(), "paths": templates.len(), "deprecated": deprecated},
        "operations": rows,
        "previousVersion":previous_version,
        "changes":previous.map(|old|changes(old, document, &operations)).transpose()?.unwrap_or_default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic OpenAPI 3.0.4 fixtures for #32, separate from the published T1.
    const TABLE: &str = "# SPDX-License-Identifier: AGPL-3.0-or-later\n\
        # version 1\n\
        # method\tpath\toperationId\tdeprecated\tissue\n\
        GET\t/items\tList\tfalse\t41\n\
        POST\t/items\tCreate\ttrue\t42\n";

    fn example() -> Value {
        json!({
            "openapi":"3.0.4", "info":{"version":"1","title":"Fixture"},
            "paths":{"/items":{
                "get":{"operationId":"List","responses":{"200":{"description":"OK"}}},
                "post":{"operationId":"Create","deprecated":true,"responses":{"204":{"description":"OK"}}}
            }}
        })
    }

    #[test]
    fn two_methods_share_a_template_without_counting_metadata_as_operations() {
        let mut doc = example();
        doc["paths"]["/items"]["parameters"] = json!([]);
        doc["paths"]["/items"]["x-note"] = json!("synthetic extension");
        let report = inventory(&doc, TABLE, None).unwrap();
        assert_eq!(
            report["summary"],
            json!({"operations":2,"paths":1,"deprecated":1})
        );
        let rows = report["operations"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            json!({
                "method":"GET", "path":"/items", "issue":41, "operationId":"List",
                "deprecated":false, "status":"untested", "version":"1",
            })
        );
        assert_eq!(
            rows[1],
            json!({
                "method":"POST", "path":"/items", "issue":42, "operationId":"Create",
                "deprecated":true, "status":"untested", "version":"1",
            })
        );
    }

    #[test]
    fn reports_both_missing_and_stale_keys_even_when_counts_match() {
        let error = inventory(&example(), &TABLE.replace("POST", "PUT"), None).unwrap_err();
        assert!(
            error.contains("Missing assignment for POST /items")
                && error.contains("Stale assignment for PUT /items"),
            "{error}"
        );
    }

    #[test]
    fn rejects_duplicate_assignment_instead_of_overwriting_its_owner() {
        let mapping = format!("{TABLE}GET\t/items\tList\tfalse\t42\n");
        let error = inventory(&example(), &mapping, None).unwrap_err();
        assert!(error.contains("GET /items"), "{error}");
    }

    #[test]
    fn rejects_invalid_and_outdated_assignments() {
        for (original, bad) in [
            ("version 1", "version 2"),
            ("# method", "method"),
            ("List", "Renamed"),
            ("true", "false"),
            ("false", "0"),
            ("41", "0"),
            ("41", "32"),
        ] {
            let table = TABLE.replace(original, bad);
            assert!(
                inventory(&example(), &table, None).is_err(),
                "{original} -> {bad}"
            );
        }
    }

    #[test]
    fn duplicate_paths_or_methods_must_not_hide_the_first_declaration() {
        for (paths, key) in [
            (r#"{"/items":{},"/items":{}}"#, "/items"),
            (
                r#"{"/items":{"get":{"operationId":"A"},"get":{"operationId":"B"}}}"#,
                "get",
            ),
        ] {
            let raw = format!(r#"{{"info":{{"version":"1"}},"paths":{paths}}}"#);
            let error = parse_contract(&raw).unwrap_err();
            assert!(error.to_string().contains(key), "{error}");
        }
    }

    #[test]
    fn malformed_contract_cannot_silently_drop_or_mislabel_operations() {
        for (key, value) in [
            ("operationId", json!("Create")),
            ("operationId", Value::Null),
            ("deprecated", json!("true")),
        ] {
            let mut doc = example();
            doc["paths"]["/items"]["get"][key] = value;
            assert!(inventory(&doc, TABLE, None).is_err(), "{doc}");
        }
    }

    #[test]
    fn version_change_reports_only_the_added_removed_and_affected_operations() {
        let mut current = example();
        current["paths"]["/items"]["get"]["responses"]["200"]["content"] = json!({
            "application/json": {"schema": {"$ref":"#/components/schemas/Page"}}
        });
        current["components"]["schemas"] = json!({
            "Page": {"type":"array","items":{"$ref":"#/components/schemas/Item"}},
            "Item": {"type":"object", "required":["id","name"], "properties":{
                "id":{"type":"integer"},"name":{"type":"string"},
                "related":{"$ref":"#/components/schemas/Item"}
            }}
        });
        let mut previous = current.clone();
        previous["info"]["version"] = json!("0");
        previous["components"]["schemas"]["Item"]["required"] = json!(["id"]);
        previous["paths"]["/items"]
            .as_object_mut()
            .unwrap()
            .remove("post");
        previous["paths"]["/old"]["delete"] =
            json!({"operationId":"Remove","responses":{"204":{"description":"OK"}}});

        let report = inventory(&current, TABLE, Some(&previous)).unwrap();
        assert_eq!(
            report["changes"],
            json!([
                {"method":"DELETE","path":"/old","kind":"removed","fields":[]},
                {"method":"GET","path":"/items","kind":"changed","fields":["#/components/schemas/Item/required/name"]},
                {"method":"POST","path":"/items","kind":"added","fields":[]}
            ])
        );
        assert_eq!(report["previousVersion"], "0");
    }

    #[test]
    fn changes_to_inherited_parameters_requests_and_responses_reach_the_right_methods() {
        let mut previous = example();
        previous["paths"]["/items"]["parameters"] = json!([
            {"name":"scope","in":"query","required":false,"schema":{"type":"string"}}
        ]);
        previous["paths"]["/items"]["post"]["requestBody"] = json!({
            "content":{"application/json":{"schema":{"type":"integer"}}}
        });
        let mut current = previous.clone();
        let path = &mut current["paths"]["/items"];
        path["parameters"][0]["required"] = json!(true);
        path["post"]["requestBody"]["content"]["application/json"]["schema"]["type"] =
            json!("number");
        path["get"]["responses"]["400"] = json!({"description":"Bad request"});
        path["get"]["summary"] = json!("Documentation update");
        let report = inventory(&current, TABLE, Some(&previous)).unwrap();
        assert_eq!(
            report["changes"],
            json!([
                {"method":"GET","path":"/items","kind":"changed","fields":[
                    "#/paths/~1items/get/responses/400", "#/paths/~1items/parameters/0/required"
                ]},
                {"method":"POST","path":"/items","kind":"changed","fields":[
                    "#/paths/~1items/parameters/0/required",
                    "#/paths/~1items/post/requestBody/content/application~1json/schema/type"
                ]}
            ])
        );
    }
}

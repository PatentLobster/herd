//! Contract test: the crate's request and response shapes against the
//! vendored herdr API schema (`schema/herdr-api.schema.json`).
//!
//! The schema is the JSON Schema herdr 0.9.5 bundles and prints with
//! `herdr api schema --json`. To check a newer herdr, replace the vendored
//! file with that output and run this test: every difference that touches a
//! shape this crate uses fails here, with the method or type named.
//!
//! What is checked, for every method of the crate:
//!
//! * the method exists in the schema, and a new schema method is noticed;
//! * params built from the schema (smallest and fullest form) decode into the
//!   crate's params type and encode back to the same JSON, so both sides have
//!   the same fields with the same types;
//! * results built from the schema decode into the crate's result type; the
//!   smallest form proves the crate requires nothing the schema calls
//!   optional, the fullest form encodes back identically;
//! * the same for every event, every subscription entry and every enum.
//!
//! The fake server's own output is validated against the schema too, so the
//! other tests of this crate run against schema-valid JSON.

use std::collections::{BTreeMap, BTreeSet};

use herdr_client::contract::{roundtrip_params, roundtrip_result};
use herdr_client::fake::FakeHerdr;
use herdr_client::*;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

// ---------------------------------------------------------------------------
// A small JSON Schema reader for the keywords herdr's schema uses.
// ---------------------------------------------------------------------------

const KNOWN_KEYWORDS: &[&str] = &[
    "$ref",
    "$schema",
    "$defs",
    "title",
    "description",
    "default",
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "oneOf",
    "anyOf",
    "enum",
    "const",
    "format",
    "minimum",
    "maximum",
    "pattern",
    "propertyNames",
    "maxProperties",
];

const TOKEN_NAME_PATTERN: &str = "^[A-Za-z0-9_-]{1,32}$";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fill {
    /// Required properties only, empty collections, first enum value.
    Min,
    /// Every property, one element per collection, last enum value.
    Max,
}

struct Schema {
    root: Value,
}

impl Schema {
    fn load() -> Self {
        Self {
            root: serde_json::from_str(VENDORED_SCHEMA_JSON).expect("vendored schema is JSON"),
        }
    }

    fn section(&self, name: &str) -> &Value {
        let section = &self.root["schemas"][name];
        assert!(section.is_object(), "schema has no section {name:?}");
        section
    }

    fn def(&self, section: &str, name: &str) -> &Value {
        let def = &self.root["schemas"][section]["$defs"][name];
        assert!(
            def.is_object(),
            "schema section {section:?} has no definition {name:?}"
        );
        def
    }

    /// Follows `$ref` chains (`#/schemas/<section>/$defs/<Name>`).
    fn resolve<'a>(&'a self, mut node: &'a Value) -> &'a Value {
        while let Some(reference) = node.get("$ref").and_then(Value::as_str) {
            let pointer = reference.strip_prefix('#').expect("local $ref");
            node = self
                .root
                .pointer(pointer)
                .unwrap_or_else(|| panic!("dangling $ref {reference}"));
        }
        node
    }

    /// Alternatives of a `oneOf` / `anyOf` node, resolved.
    fn alternatives<'a>(&'a self, node: &'a Value) -> Vec<&'a Value> {
        let node = self.resolve(node);
        node.get("oneOf")
            .or_else(|| node.get("anyOf"))
            .and_then(Value::as_array)
            .map(|alternatives| alternatives.iter().map(|alt| self.resolve(alt)).collect())
            .unwrap_or_default()
    }

    /// The `oneOf` branch whose property `tag` is the constant `value`.
    fn branch<'a>(&'a self, node: &'a Value, tag: &str, value: &str) -> Option<&'a Value> {
        self.alternatives(node)
            .into_iter()
            .find(|alt| alt["properties"][tag]["const"] == value)
    }

    /// Constants of property `tag` over all `oneOf` branches, in order.
    fn tags(&self, node: &Value, tag: &str) -> Vec<String> {
        self.alternatives(node)
            .into_iter()
            .filter_map(|alt| alt["properties"][tag]["const"].as_str().map(str::to_owned))
            .collect()
    }

    fn enum_values(&self, section: &str, name: &str) -> Vec<String> {
        self.def(section, name)["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("{section}/{name} is not an enum"))
            .iter()
            .map(|value| value.as_str().expect("string enum").to_owned())
            .collect()
    }

    fn request_methods(&self) -> Vec<String> {
        self.tags(self.section("request"), "method")
    }

    fn params_schema(&self, method: &str) -> &Value {
        let branch = self
            .branch(self.section("request"), "method", method)
            .unwrap_or_else(|| panic!("schema has no method {method}"));
        &branch["properties"]["params"]
    }

    fn result_schema(&self, result_type: &str) -> &Value {
        self.branch(
            self.def("success_response", "ResponseResult"),
            "type",
            result_type,
        )
        .unwrap_or_else(|| panic!("schema has no result type {result_type}"))
    }

    /// The node with every `$ref` replaced by what it points to, so that a
    /// change in a shared definition shows in the node. A reference back
    /// into a definition that is being expanded (layout nodes are recursive)
    /// is kept as a reference.
    fn expanded(&self, node: &Value, open: &mut Vec<String>) -> Value {
        match node {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                    if open.iter().any(|name| name == reference) {
                        return node.clone();
                    }
                    let target = self
                        .root
                        .pointer(reference.strip_prefix('#').expect("local $ref"))
                        .unwrap_or_else(|| panic!("dangling $ref {reference}"));
                    open.push(reference.to_owned());
                    let expanded = self.expanded(target, open);
                    open.pop();
                    return expanded;
                }
                Value::Object(
                    map.iter()
                        .map(|(key, value)| (key.clone(), self.expanded(value, open)))
                        .collect(),
                )
            }
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.expanded(item, open)).collect())
            }
            other => other.clone(),
        }
    }

    /// A fingerprint of a schema node and everything it refers to: FNV-1a
    /// (64 bit) of the expanded node as JSON text with sorted keys.
    fn fingerprint(&self, node: &Value) -> String {
        let text = self.expanded(node, &mut Vec::new()).to_string();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in text.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    // -- generating instances ---------------------------------------------------

    fn generate(&self, node: &Value, fill: Fill) -> Value {
        self.generate_named(node, fill, "value", 0)
    }

    fn generate_named(&self, node: &Value, fill: Fill, hint: &str, depth: usize) -> Value {
        assert!(depth < 40, "schema recursion too deep at {hint}");
        let node = self.resolve(node);
        if let Some(constant) = node.get("const") {
            return constant.clone();
        }
        if let Some(values) = node.get("enum").and_then(Value::as_array) {
            return match fill {
                Fill::Min => values.first().cloned().unwrap_or(Value::Null),
                Fill::Max => values.last().cloned().unwrap_or(Value::Null),
            };
        }
        let alternatives = self.alternatives(node);
        if !alternatives.is_empty() {
            // The first non-null alternative; for recursive unions (layout
            // nodes) that is the leaf.
            let pick = alternatives
                .into_iter()
                .find(|alt| alt.get("type") != Some(&json!("null")))
                .expect("a non-null alternative");
            return self.generate_named(pick, fill, hint, depth + 1);
        }
        let kind = match node.get("type") {
            Some(Value::String(kind)) => kind.as_str(),
            Some(Value::Array(kinds)) => kinds
                .iter()
                .filter_map(Value::as_str)
                .find(|kind| *kind != "null")
                .expect("a non-null type"),
            _ => return json!({}),
        };
        match kind {
            "object" => {
                let mut out = Map::new();
                let required: BTreeSet<&str> = node["required"]
                    .as_array()
                    .map(|names| names.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if let Some(properties) = node.get("properties").and_then(Value::as_object) {
                    for (name, property) in properties {
                        if fill == Fill::Max || required.contains(name.as_str()) {
                            out.insert(
                                name.clone(),
                                self.generate_named(property, fill, name, depth + 1),
                            );
                        }
                    }
                } else if let Some(additional) =
                    node.get("additionalProperties").filter(|a| a.is_object())
                {
                    if fill == Fill::Max {
                        out.insert(
                            "key_1".into(),
                            self.generate_named(additional, fill, hint, depth + 1),
                        );
                    }
                }
                Value::Object(out)
            }
            "array" => match (fill, node.get("items")) {
                (Fill::Max, Some(items)) => {
                    json!([self.generate_named(items, fill, hint, depth + 1)])
                }
                _ => json!([]),
            },
            "string" => json!(format!("{hint}-x")),
            "integer" => {
                let minimum = node.get("minimum").and_then(Value::as_i64).unwrap_or(0);
                json!(minimum.max(1))
            }
            "number" => json!(0.5),
            "boolean" => json!(true),
            "null" => Value::Null,
            other => panic!("unsupported type {other:?} at {hint}"),
        }
    }

    // -- validating instances ---------------------------------------------------

    /// Validates `value`. With `strict`, an object property the schema does
    /// not declare is an error.
    fn validate(&self, node: &Value, value: &Value, strict: bool) -> Vec<String> {
        let mut errors = Vec::new();
        self.check(node, value, strict, "$", &mut errors);
        errors
    }

    fn check(
        &self,
        node: &Value,
        value: &Value,
        strict: bool,
        path: &str,
        errors: &mut Vec<String>,
    ) {
        if node == &Value::Bool(true) {
            return;
        }
        let node = self.resolve(node);
        let Some(keywords) = node.as_object() else {
            errors.push(format!("{path}: schema node is not an object"));
            return;
        };
        for keyword in keywords.keys() {
            if !KNOWN_KEYWORDS.contains(&keyword.as_str()) {
                errors.push(format!(
                    "{path}: schema keyword {keyword:?} is not handled by this test"
                ));
            }
        }
        if let Some(constant) = node.get("const") {
            if constant != value {
                errors.push(format!("{path}: expected constant {constant}, got {value}"));
            }
        }
        if let Some(values) = node.get("enum").and_then(Value::as_array) {
            if !values.contains(value) {
                errors.push(format!("{path}: {value} is not one of {values:?}"));
            }
        }
        if let Some(alternatives) = node.get("anyOf").and_then(Value::as_array) {
            if !alternatives
                .iter()
                .any(|alt| self.validate(alt, value, strict).is_empty())
            {
                errors.push(format!("{path}: {value} matches no anyOf alternative"));
            }
        }
        if let Some(alternatives) = node.get("oneOf").and_then(Value::as_array) {
            let failures: Vec<Vec<String>> = alternatives
                .iter()
                .map(|alt| self.validate(alt, value, strict))
                .collect();
            let matching = failures.iter().filter(|errors| errors.is_empty()).count();
            if matching != 1 {
                let closest = failures
                    .iter()
                    .min_by_key(|errors| errors.len())
                    .cloned()
                    .unwrap_or_default();
                errors.push(format!(
                    "{path}: matches {matching} oneOf alternatives instead of 1; closest: {closest:?}"
                ));
            }
        }
        if let Some(kind) = node.get("type") {
            let kinds: Vec<&str> = match kind {
                Value::String(kind) => vec![kind.as_str()],
                Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            if !kinds.iter().any(|kind| has_type(value, kind)) {
                errors.push(format!("{path}: {value} is not of type {kinds:?}"));
                return;
            }
        }
        if let Some(number) = value.as_f64() {
            if let Some(minimum) = node.get("minimum").and_then(Value::as_f64) {
                if number < minimum {
                    errors.push(format!("{path}: {number} is below minimum {minimum}"));
                }
            }
            if let Some(maximum) = node.get("maximum").and_then(Value::as_f64) {
                if number > maximum {
                    errors.push(format!("{path}: {number} is above maximum {maximum}"));
                }
            }
            if let Some(format) = node.get("format").and_then(Value::as_str) {
                let unsigned_max = match format {
                    "uint16" => Some(u16::MAX as f64),
                    "uint32" => Some(u32::MAX as f64),
                    "uint" | "uint64" => Some(u64::MAX as f64),
                    "int32" | "float" => None,
                    other => {
                        errors.push(format!(
                            "{path}: format {other:?} is not handled by this test"
                        ));
                        None
                    }
                };
                if let Some(max) = unsigned_max {
                    if number < 0.0 || number > max || number.fract() != 0.0 {
                        errors.push(format!("{path}: {number} does not fit format {format}"));
                    }
                }
            }
        }
        if let Some(object) = value.as_object() {
            let properties = node.get("properties").and_then(Value::as_object);
            let additional = node.get("additionalProperties");
            if let Some(required) = node.get("required").and_then(Value::as_array) {
                for name in required.iter().filter_map(Value::as_str) {
                    if !object.contains_key(name) {
                        errors.push(format!("{path}: required property {name:?} is missing"));
                    }
                }
            }
            if let Some(max) = node.get("maxProperties").and_then(Value::as_u64) {
                if object.len() as u64 > max {
                    errors.push(format!("{path}: more than {max} properties"));
                }
            }
            if let Some(names) = node.get("propertyNames") {
                let pattern = names.get("pattern").and_then(Value::as_str);
                if pattern != Some(TOKEN_NAME_PATTERN) {
                    errors.push(format!(
                        "{path}: propertyNames {names} is not handled by this test"
                    ));
                } else {
                    for name in object.keys() {
                        if !is_token_name(name) {
                            errors.push(format!(
                                "{path}: property name {name:?} breaks {TOKEN_NAME_PATTERN}"
                            ));
                        }
                    }
                }
            }
            for (name, member) in object {
                let child = format!("{path}.{name}");
                match (
                    properties.and_then(|properties| properties.get(name)),
                    additional,
                ) {
                    (Some(property), _) => self.check(property, member, strict, &child, errors),
                    (None, Some(additional)) if additional.is_object() => {
                        self.check(additional, member, strict, &child, errors)
                    }
                    (None, _) if strict && node.get("type").is_some() => {
                        errors.push(format!("{child}: property is not in the schema"));
                    }
                    (None, _) => {}
                }
            }
        }
        if let (Some(items), Some(array)) = (node.get("items"), value.as_array()) {
            for (index, member) in array.iter().enumerate() {
                self.check(items, member, strict, &format!("{path}[{index}]"), errors);
            }
        }
        if let Some(pattern) = node.get("pattern") {
            errors.push(format!(
                "{path}: pattern {pattern} is not handled by this test"
            ));
        }
    }
}

/// Every keyword used anywhere in a schema node, to notice new ones.
fn keywords_of(node: &Value, out: &mut BTreeSet<String>) {
    let Some(keywords) = node.as_object() else {
        return;
    };
    for (keyword, value) in keywords {
        out.insert(keyword.clone());
        match keyword.as_str() {
            "properties" | "$defs" => {
                for child in value.as_object().into_iter().flat_map(Map::values) {
                    keywords_of(child, out);
                }
            }
            "items" | "additionalProperties" | "propertyNames" => keywords_of(value, out),
            "oneOf" | "anyOf" => {
                for child in value.as_array().into_iter().flatten() {
                    keywords_of(child, out);
                }
            }
            _ => {}
        }
    }
}

fn has_type(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0)
        }
        _ => false,
    }
}

fn is_token_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn assert_valid(schema: &Schema, node: &Value, value: &Value, what: &str) {
    let errors = schema.validate(node, value, true);
    assert!(
        errors.is_empty(),
        "{what} is not schema-valid:\n  {}\n  value: {value}",
        errors.join("\n  ")
    );
}

// ---------------------------------------------------------------------------
// The schema itself
// ---------------------------------------------------------------------------

#[test]
fn vendored_schema_is_the_herdr_0_9_5_schema() {
    let schema = Schema::load();
    assert_eq!(schema.root["title"], "Herdr API");
    assert_eq!(schema.root["schema_version"], 1);
    // herdr's binary protocol number at 0.9.5 (`src/protocol/wire.rs:20`).
    assert_eq!(schema.root["protocol"], 22);
    for section in [
        "request",
        "success_response",
        "error_response",
        "event",
        "subscription_event",
    ] {
        schema.section(section);
    }
}

#[test]
fn schema_uses_only_keywords_this_test_understands() {
    let schema = Schema::load();
    let mut seen = BTreeSet::new();
    for section in [
        "request",
        "success_response",
        "error_response",
        "event",
        "subscription_event",
    ] {
        keywords_of(schema.section(section), &mut seen);
    }
    let unknown: Vec<&String> = seen
        .iter()
        .filter(|keyword| !KNOWN_KEYWORDS.contains(&keyword.as_str()))
        .collect();
    assert!(
        unknown.is_empty(),
        "new JSON Schema keywords in the herdr schema: {unknown:?}"
    );
}

#[test]
fn validator_rejects_wrong_instances() {
    let schema = Schema::load();
    let pane_info = schema.def("success_response", "PaneInfo");
    let good = schema.generate(pane_info, Fill::Max);
    assert!(schema.validate(pane_info, &good, true).is_empty());

    let mut missing = good.clone();
    missing.as_object_mut().unwrap().remove("terminal_id");
    assert!(schema.validate(pane_info, &missing, true)[0].contains("terminal_id"));

    let mut wrong_type = good.clone();
    wrong_type["revision"] = json!("seven");
    assert!(!schema.validate(pane_info, &wrong_type, true).is_empty());

    let mut negative = good.clone();
    negative["revision"] = json!(-1);
    assert!(!schema.validate(pane_info, &negative, true).is_empty());

    let mut bad_enum = good.clone();
    bad_enum["agent_status"] = json!("sleeping");
    assert!(!schema.validate(pane_info, &bad_enum, true).is_empty());

    let mut extra = good.clone();
    extra["invented"] = json!(1);
    assert!(schema.validate(pane_info, &extra, false).is_empty());
    assert!(schema.validate(pane_info, &extra, true)[0].contains("invented"));

    let mut bad_token = good;
    bad_token["tokens"] = json!({ "has space": "x" });
    assert!(!schema.validate(pane_info, &bad_token, true).is_empty());

    let request = schema.section("request");
    let no_method = json!({ "id": "1", "method": "does.not.exist", "params": {} });
    assert!(!schema.validate(request, &no_method, false).is_empty());
}

// ---------------------------------------------------------------------------
// Methods
// ---------------------------------------------------------------------------

/// Methods herdr 0.9.5 has that this crate has no typed call for. A method
/// added by a newer herdr shows up as a difference here.
const SCHEMA_METHODS_WITHOUT_A_TYPED_CALL: &[&str] = &[
    "agent.explain",
    "agent.focus",
    "agent.read",
    "agent.send_keys",
    "agent.view.clear",
    "agent.view.set",
    "agent.wait",
    "client.window_title.clear",
    "client.window_title.set",
    "client_shell.surface.set",
    "command.invoke",
    "events.wait",
    "integration.install",
    "integration.list",
    "integration.uninstall",
    "layout.apply",
    "pane.clear",
    "pane.clear_agent_authority",
    "pane.copy_motion",
    "pane.copy_search",
    "pane.current",
    "pane.edges",
    "pane.edit_scrollback",
    "pane.focus_direction",
    "pane.input.set",
    "pane.link.activate",
    "pane.link.resolve",
    "pane.neighbor",
    "pane.release_agent",
    "pane.report_agent",
    "pane.scroll",
    "pane.selection.read",
    "pane.wait_for_output",
    "pane.zoom",
    "plugin.action.invoke",
    "plugin.action.list",
    "plugin.disable",
    "plugin.enable",
    "plugin.link",
    "plugin.list",
    "plugin.log.list",
    "plugin.pane.close",
    "plugin.pane.focus",
    "plugin.pane.open",
    "plugin.unlink",
    "popup.close",
    "product_announcement.dismiss",
    "release_notes.dismiss",
    "server.agent_manifests",
    "server.live_handoff",
    "server.reload_agent_manifests",
    "server.reload_config",
    "server.ssh_agent.register",
    "server.stop",
    "tab.focus",
    "workspace.close",
    "workspace.focus",
    "workspace.get",
    "workspace.move",
    "workspace.move_block",
    "workspace.rename",
    "workspace.report_metadata",
    "worktree.create",
    "worktree.list",
    "worktree.open",
    "worktree.remove",
];

#[test]
fn every_method_of_the_crate_is_in_the_schema() {
    let schema = Schema::load();
    let in_schema: BTreeSet<String> = schema.request_methods().into_iter().collect();
    let missing: Vec<&str> = Method::ALL
        .iter()
        .map(|method| method.as_str())
        .filter(|name| !in_schema.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "methods of the crate that the schema does not have: {missing:?}"
    );
}

#[test]
fn a_new_schema_method_is_noticed() {
    let schema = Schema::load();
    let typed: BTreeSet<&str> = Method::ALL.iter().map(|method| method.as_str()).collect();
    let untyped: BTreeSet<String> = schema
        .request_methods()
        .into_iter()
        .filter(|name| !typed.contains(name.as_str()))
        .collect();
    let expected: BTreeSet<String> = SCHEMA_METHODS_WITHOUT_A_TYPED_CALL
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let added: Vec<&String> = untyped.difference(&expected).collect();
    let removed: Vec<&String> = expected.difference(&untyped).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "herdr's method list changed. New methods: {added:?}. Methods that are gone: {removed:?}."
    );
    // Sanity: the two lists together are the whole schema.
    assert_eq!(typed.len() + expected.len(), schema.request_methods().len());
}

#[test]
fn params_of_every_method_match_the_schema() {
    let schema = Schema::load();
    for method in Method::ALL {
        let name = method.as_str();
        let params_schema = schema.params_schema(name);
        for fill in [Fill::Min, Fill::Max] {
            let generated = schema.generate(params_schema, fill);
            let encoded = roundtrip_params(*method, generated.clone()).unwrap_or_else(|err| {
                panic!("{name}: {fill:?} schema params do not decode: {err}\n  {generated}")
            });
            assert_valid(
                &schema,
                params_schema,
                &encoded,
                &format!("{name} {fill:?} params as the crate encodes them"),
            );
            if fill == Fill::Max {
                assert_eq!(
                    encoded, generated,
                    "{name}: the crate's params type and the schema differ (left: crate, right: schema)"
                );
            }
            // The whole request line, as the client writes it.
            let line = wire::encode_request("contract:1", name, &encoded).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let errors = schema.validate(schema.section("request"), &request, false);
            assert!(
                errors.is_empty(),
                "{name}: request line is not schema-valid: {errors:?}\n  {line}"
            );
        }
    }
}

/// The smallest params herdr accepts for each method: exactly the required
/// fields. A field that becomes required (or stops being required) in a
/// newer herdr changes this table.
fn smallest_params(method: Method) -> Value {
    match method {
        Method::Ping
        | Method::SessionSnapshot
        | Method::WorkspaceList
        | Method::WorkspaceCreate
        | Method::PaneProcessInfo
        | Method::TabList
        | Method::TabCreate
        | Method::AgentList
        | Method::PaneList
        | Method::PaneLayout
        | Method::PaneSwap
        | Method::LayoutExport => json!({}),
        Method::TabGet | Method::TabClose => json!({ "tab_id": "tab_id-x" }),
        Method::TabRename => json!({ "tab_id": "tab_id-x", "label": "label-x" }),
        Method::TabMove => json!({ "tab_id": "tab_id-x", "insert_index": 1 }),
        Method::AgentGet => json!({ "target": "target-x" }),
        Method::AgentStart => json!({ "name": "name-x", "kind": "kind-x", "pane_id": "pane_id-x" }),
        Method::AgentPrompt => json!({ "target": "target-x", "text": "text-x" }),
        Method::AgentRename => json!({ "target": "target-x" }),
        Method::PaneGet
        | Method::PaneClose
        | Method::PaneFocus
        | Method::PaneRename
        | Method::PaneSendInput => {
            json!({ "pane_id": "pane_id-x" })
        }
        Method::PaneRead => json!({ "pane_id": "pane_id-x", "source": "visible" }),
        Method::PaneSplit => json!({ "direction": "right" }),
        Method::PaneMove => json!({
            "pane_id": "pane_id-x",
            "destination": { "type": "tab", "tab_id": "tab_id-x", "split": "right" },
        }),
        Method::PaneResize => json!({ "direction": "left" }),
        Method::PaneSendText => json!({ "pane_id": "pane_id-x", "text": "text-x" }),
        Method::PaneSendKeys => json!({ "pane_id": "pane_id-x", "keys": [] }),
        Method::PaneReportAgentSession => {
            json!({ "pane_id": "pane_id-x", "source": "source-x", "agent": "agent-x" })
        }
        Method::PaneReportMetadata => json!({ "pane_id": "pane_id-x", "source": "source-x" }),
        Method::LayoutSetSplitRatio => json!({ "path": [], "ratio": 0.5 }),
        Method::NotificationShow => json!({ "title": "title-x" }),
        Method::EventsSubscribe => json!({ "subscriptions": [] }),
    }
}

#[test]
fn required_params_of_every_method_are_unchanged() {
    let schema = Schema::load();
    for method in Method::ALL {
        assert_eq!(
            schema.generate(schema.params_schema(method.as_str()), Fill::Min),
            smallest_params(*method),
            "{method}: the required params changed (left: schema, right: what this crate was written for)"
        );
    }
    // Required fields of the unions inside params.
    let smallest = |name: &str| -> Vec<Value> {
        schema
            .alternatives(schema.def("request", name))
            .into_iter()
            .map(|alternative| schema.generate(alternative, Fill::Min))
            .filter(|value| value.as_object().is_some_and(|object| object.len() > 1))
            .collect()
    };
    assert_eq!(
        smallest("PaneMoveDestination"),
        [json!({ "type": "tab", "tab_id": "tab_id-x", "split": "right" })]
    );
    assert_eq!(
        smallest("Subscription"),
        [
            json!({
                "type": "pane.output_matched",
                "pane_id": "pane_id-x",
                "source": "visible",
                "match": { "type": "substring", "value": "value-x" },
            }),
            json!({ "type": "pane.agent_status_changed", "pane_id": "pane_id-x" }),
            json!({ "type": "pane.scroll_changed", "pane_id": "pane_id-x" }),
        ]
    );
}

#[test]
fn results_of_every_method_match_the_schema() {
    let schema = Schema::load();
    for method in Method::ALL {
        let name = method.as_str();
        let result_schema = schema.result_schema(method.result_type());
        for fill in [Fill::Min, Fill::Max] {
            let generated = schema.generate(result_schema, fill);
            assert_valid(
                &schema,
                result_schema,
                &generated,
                &format!("generated {name} {fill:?} result"),
            );
            let encoded = roundtrip_result(*method, generated.clone()).unwrap_or_else(|err| {
                panic!(
                    "{name}: a schema-valid {fill:?} result does not decode ({err}).\n  \
                     The crate requires a field the schema calls optional, or a type changed.\n  {generated}"
                )
            });
            assert_valid(
                &schema,
                result_schema,
                &encoded,
                &format!("{name} {fill:?} result as the crate encodes it"),
            );
            if fill == Fill::Max {
                assert_eq!(
                    encoded, generated,
                    "{name}: the crate's result type and the schema differ (left: crate, right: schema)"
                );
            }
        }
    }
}

/// The result herdr 0.9.5 answers each typed method with: `(method, result type, where
/// herdr writes that answer)`, read from herdr's source at tag `v0.9.5`.
///
/// The vendored schema lists the result shapes but not which method returns which, and
/// every other test here takes the pairing from this crate's own method table. So a wrong
/// pairing passed all of them: `pane.focus` was declared `ok` while herdr answers
/// `pane_info`, and every focus failed on a real herdr. This table is the second opinion.
/// When you move to a newer herdr, read each handler again before you change a row.
const RESULT_HERDR_ANSWERS_WITH: &[(&str, &str, &str)] = &[
    ("ping", "pong", "src/api/server.rs:562"),
    (
        "session.snapshot",
        "session_snapshot",
        "src/app/api/session.rs:7",
    ),
    (
        "workspace.list",
        "workspace_list",
        "src/app/api/workspaces.rs:14",
    ),
    (
        "workspace.create",
        "workspace_created",
        "src/app/api/workspaces.rs:39, src/app/creation.rs:275",
    ),
    ("tab.list", "tab_list", "src/app/api/tabs.rs:12"),
    ("tab.get", "tab_info", "src/app/api/tabs.rs:36"),
    (
        "tab.create",
        "tab_created",
        "src/app/api/tabs.rs:47, src/app/creation.rs:286",
    ),
    ("tab.rename", "tab_info", "src/app/api/tabs.rs:142"),
    ("tab.move", "tab_list", "src/app/api/tabs.rs:174"),
    ("tab.close", "ok", "src/app/api/tabs.rs:216"),
    ("agent.list", "agent_list", "src/app/api/agents.rs:36"),
    ("agent.get", "agent_info", "src/app/api/agents.rs:45"),
    ("agent.start", "agent_started", "src/app/api/agents.rs:73"),
    (
        "agent.prompt",
        "agent_prompted",
        "src/app/api/agents.rs:110",
    ),
    (
        "agent.rename",
        "agent_info",
        "not read in herdr's source: as tab.rename and pane.rename answer with the renamed thing",
    ),
    ("pane.list", "pane_list", "src/app/api/panes.rs:144"),
    ("pane.get", "pane_info", "src/app/api/panes.rs:166"),
    ("pane.read", "pane_read", "src/app/api/panes.rs:1512"),
    ("pane.layout", "pane_layout", "src/app/api/panes.rs:509"),
    (
        "pane.process_info",
        "pane_process_info",
        "src/app/api/panes.rs:526",
    ),
    ("pane.split", "pane_info", "src/app/api/panes.rs:34"),
    ("pane.swap", "pane_swap", "src/app/api/panes.rs:774"),
    ("pane.move", "pane_move", "src/app/api/panes.rs:947"),
    ("pane.resize", "pane_resize", "src/app/api/panes.rs:720"),
    ("pane.rename", "pane_info", "src/app/api/panes.rs:1486"),
    ("pane.send_text", "ok", "src/app/api/panes.rs:1912"),
    ("pane.send_keys", "ok", "src/app/api/panes.rs:2035"),
    ("pane.send_input", "ok", "src/app/api/panes.rs:1930"),
    (
        "pane.report_agent_session",
        "ok",
        "src/app/api/panes.rs:1599, :1668",
    ),
    ("pane.report_metadata", "ok", "src/app/api/panes.rs:1701"),
    ("pane.close", "ok", "src/app/api/panes.rs:1959"),
    ("pane.focus", "pane_info", "src/app/api/panes.rs:491"),
    (
        "layout.export",
        "layout_export",
        "src/app/api/layouts.rs:19",
    ),
    (
        "layout.set_split_ratio",
        "layout_split_ratio_set",
        "src/app/api/layouts.rs:229",
    ),
    (
        "notification.show",
        "notification_show",
        "src/app/api.rs:1271",
    ),
    (
        "events.subscribe",
        "subscription_started",
        "src/api/server.rs:952",
    ),
];

#[test]
fn every_method_declares_the_result_herdr_answers_with() {
    let schema = Schema::load();
    let pinned: BTreeMap<&str, (&str, &str)> = RESULT_HERDR_ANSWERS_WITH
        .iter()
        .map(|(method, result_type, source)| (*method, (*result_type, *source)))
        .collect();
    assert_eq!(
        pinned.len(),
        RESULT_HERDR_ANSWERS_WITH.len(),
        "a method is listed twice"
    );
    for method in Method::ALL {
        let name = method.as_str();
        let (result_type, source) = pinned.get(name).unwrap_or_else(|| {
            panic!("{name}: read which result herdr answers it with and add it to the table")
        });
        assert_eq!(
            method.result_type(),
            *result_type,
            "{name}: the method table and herdr ({source}) differ (left: crate, right: herdr)"
        );
        // The pinned name is a result the schema has.
        schema.result_schema(result_type);
    }
    assert_eq!(
        pinned.len(),
        Method::ALL.len(),
        "the table lists a method this crate has no typed call for"
    );
}

#[test]
fn the_client_decodes_schema_generated_results_end_to_end() {
    // Same as above, but through the socket: the fake returns the generated
    // result and the typed client method must accept it.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let schema = Schema::load();
        let fake = FakeHerdr::start().await.unwrap();
        let client = fake.client();
        for fill in [Fill::Min, Fill::Max] {
            let result =
                |method: Method| schema.generate(schema.result_schema(method.result_type()), fill);
            let script =
                |method: Method| fake.script(method.as_str(), fake::Reply::Result(result(method)));

            script(Method::Ping);
            client.ping().await.unwrap();
            script(Method::SessionSnapshot);
            let snapshot = client.session_snapshot().await.unwrap();
            assert_eq!(snapshot.agents.len(), usize::from(fill == Fill::Max));
            script(Method::AgentList);
            let agents = client.agent_list().await.unwrap();
            if fill == Fill::Max {
                assert_eq!(agents[0].pane_id, "pane_id-x");
                assert_eq!(agents[0].terminal_id, "terminal_id-x");
                assert_eq!(agents[0].agent.as_deref(), Some("agent-x"));
                assert_eq!(agents[0].agent_status, AgentStatus::Unknown);
                assert_eq!(agents[0].agent_session.as_ref().unwrap().value, "value-x");
            }
            script(Method::WorkspaceList);
            client.workspace_list().await.unwrap();
            script(Method::TabList);
            client.tab_list(None).await.unwrap();
            script(Method::PaneList);
            client.pane_list(None).await.unwrap();
            script(Method::PaneRead);
            client
                .pane_read(&PaneReadParams::visible("w1:p1"))
                .await
                .unwrap();
            script(Method::TabMove);
            client.tab_move("w1:t1", 0).await.unwrap();
            script(Method::LayoutSetSplitRatio);
            client
                .layout_set_split_ratio(&LayoutSetSplitRatioParams {
                    tab_id: None,
                    pane_id: None,
                    path: vec![],
                    ratio: 0.5,
                })
                .await
                .unwrap();
            script(Method::PaneMove);
            client
                .pane_move(&PaneMoveParams {
                    pane_id: "w1:p1".into(),
                    destination: PaneMoveDestination::NewTab {
                        workspace_id: None,
                        label: None,
                    },
                    focus: false,
                })
                .await
                .unwrap();
            script(Method::PaneSwap);
            client
                .pane_swap(&PaneSwapParams::explicit("a", "b"))
                .await
                .unwrap();
            script(Method::PaneResize);
            client
                .pane_resize(&PaneResizeParams {
                    pane_id: None,
                    direction: PaneDirection::Right,
                    amount: None,
                })
                .await
                .unwrap();
            script(Method::AgentStart);
            client
                .agent_start(&AgentStartParams {
                    name: "n".into(),
                    kind: "claude".into(),
                    pane_id: "w1:p1".into(),
                    args: vec![],
                    timeout_ms: None,
                })
                .await
                .unwrap();
            script(Method::NotificationShow);
            client
                .notification_show(&NotificationShowParams {
                    title: "t".into(),
                    ..Default::default()
                })
                .await
                .unwrap();
            script(Method::PaneProcessInfo);
            let info = client.pane_process_info("w1:p1").await.unwrap();
            assert_eq!(info.pane_id, "pane_id-x");
            assert_eq!(
                info.foreground_processes.len(),
                usize::from(fill == Fill::Max)
            );
            script(Method::WorkspaceCreate);
            let created = client
                .workspace_create(&WorkspaceCreateParams::default())
                .await
                .unwrap();
            assert_eq!(created.workspace.workspace_id, "workspace_id-x");
            assert_eq!(created.tab.tab_id, "tab_id-x");
            assert_eq!(created.root_pane.pane_id, "pane_id-x");
        }
    });
}

#[test]
fn the_two_calls_herdd_starts_sessions_with_match_the_schema_field_by_field() {
    // `pane.process_info` and `workspace.create` are covered by the loops
    // over `Method::ALL` above; this pins what their typed values carry,
    // smallest and fullest form, so a field that is decoded into the wrong
    // place (or dropped) fails here by name.
    let schema = Schema::load();
    let params = |method: &str, fill| schema.generate(schema.params_schema(method), fill);
    let result = |kind: &str, fill| schema.generate(schema.result_schema(kind), fill);

    // Params.
    let smallest: PaneProcessInfoParams =
        serde_json::from_value(params("pane.process_info", Fill::Min)).unwrap();
    assert_eq!(smallest, PaneProcessInfoParams { pane_id: None });
    let fullest: PaneProcessInfoParams =
        serde_json::from_value(params("pane.process_info", Fill::Max)).unwrap();
    assert_eq!(fullest.pane_id.as_deref(), Some("pane_id-x"));

    let smallest: WorkspaceCreateParams =
        serde_json::from_value(params("workspace.create", Fill::Min)).unwrap();
    assert_eq!(smallest, WorkspaceCreateParams::default());
    let fullest: WorkspaceCreateParams =
        serde_json::from_value(params("workspace.create", Fill::Max)).unwrap();
    assert_eq!(
        fullest,
        WorkspaceCreateParams {
            cwd: Some("cwd-x".into()),
            env: [("key_1".to_owned(), "env-x".to_owned())].into(),
            focus: true,
            label: Some("label-x".into()),
            source_workspace_id: Some("source_workspace_id-x".into()),
        }
    );

    // Results.
    let smallest: PaneProcessInfoResult =
        serde_json::from_value(result("pane_process_info", Fill::Min)).unwrap();
    assert_eq!(
        smallest.process_info,
        PaneProcessInfo {
            pane_id: "pane_id-x".into(),
            ..Default::default()
        }
    );
    let fullest: PaneProcessInfoResult =
        serde_json::from_value(result("pane_process_info", Fill::Max)).unwrap();
    let info = fullest.process_info;
    assert_eq!(info.shell_pid, Some(1));
    assert_eq!(info.foreground_process_group_id, Some(1));
    assert_eq!(info.tty.as_deref(), Some("tty-x"));
    assert_eq!(
        info.foreground_processes,
        [ProcessInfoEntry {
            pid: Some(1),
            name: "name-x".into(),
            argv: Some(vec!["argv-x".into()]),
            argv0: Some("argv0-x".into()),
            cmdline: Some("cmdline-x".into()),
            cwd: Some("cwd-x".into()),
        }]
    );
    assert!(info.foreground_is_shell());
    assert_eq!(info.foreground_group_leader().unwrap().name, "name-x");

    let smallest: WorkspaceCreated =
        serde_json::from_value(result("workspace_created", Fill::Min)).unwrap();
    assert_eq!(smallest.root_pane.pane_id, "pane_id-x");
    let fullest: WorkspaceCreated =
        serde_json::from_value(result("workspace_created", Fill::Max)).unwrap();
    assert_eq!(fullest.workspace.workspace_id, "workspace_id-x");
    assert_eq!(fullest.tab.tab_id, "tab_id-x");
    assert_eq!(fullest.root_pane.pane_id, "pane_id-x");
    assert_eq!(fullest.root_pane.terminal_id, "terminal_id-x");
}

#[test]
fn the_layout_calls_herd_places_and_tidies_panes_with_match_the_schema_field_by_field() {
    // herd's layout (herd-exec `panes` and `tidy`)
    // sends these requests exactly as built here, and reads the fields named
    // below from the answers. Each request is checked against the vendored herdr 0.9.5 schema
    // strictly (a field the schema does not declare fails), and each answer the schema allows,
    // smallest and fullest, decodes with those fields where herd reads them.
    let schema = Schema::load();
    let strict = |method: &str, params: Value| {
        let errors = schema.validate(schema.params_schema(method), &params, true);
        assert!(errors.is_empty(), "{method} {params}: {errors:?}");
    };
    fn to<T: serde::Serialize>(params: &T) -> Value {
        serde_json::to_value(params).expect("params encode")
    }
    let split = PaneSplitParams {
        workspace_id: None,
        target_pane_id: Some("w1:p1".into()),
        direction: SplitDirection::Right,
        ratio: None,
        cwd: Some("/home/user/src".into()),
        focus: false,
        right_click: PaneRightClickTarget::default(),
        env: [("HERD_SESSION".to_owned(), "s-1".to_owned())].into(),
    };
    strict("pane.split", to(&split));
    strict(
        "pane.split",
        to(&PaneSplitParams {
            direction: SplitDirection::Down,
            ..split.clone()
        }),
    );
    for destination in [
        PaneMoveDestination::NewTab {
            workspace_id: Some("w1".into()),
            label: Some("Demo plan".into()),
        },
        PaneMoveDestination::Tab {
            tab_id: "w1:t2".into(),
            target_pane_id: Some("w1:p1".into()),
            split: SplitDirection::Down,
            ratio: None,
        },
    ] {
        strict(
            "pane.move",
            to(&PaneMoveParams {
                pane_id: "w1:p3".into(),
                destination,
                focus: false,
            }),
        );
    }
    strict(
        "tab.move",
        to(&TabMoveParams {
            tab_id: "w1:t3".into(),
            insert_index: 1,
        }),
    );
    strict(
        "tab.rename",
        to(&TabRenameParams {
            tab_id: "w1:t1".into(),
            label: "Demo plan · 2".into(),
        }),
    );
    strict(
        "pane.rename",
        to(&PaneRenameParams {
            pane_id: "w1:p1".into(),
            label: Some("PR 3b · ACME-7514 · #1201".into()),
        }),
    );
    strict(
        "layout.export",
        to(&LayoutExportParams {
            tab_id: Some("w1:t1".into()),
            pane_id: None,
        }),
    );
    strict(
        "layout.set_split_ratio",
        to(&LayoutSetSplitRatioParams {
            tab_id: Some("w1:t1".into()),
            pane_id: None,
            path: vec![],
            ratio: 1.0 / 3.0,
        }),
    );

    // Answers: the new pane of a split; the moved pane, the tab a move made and the tab it
    // emptied; the tab list after a move; a tab's split tree.
    let result = |kind: &str, fill| schema.generate(schema.result_schema(kind), fill);
    for fill in [Fill::Min, Fill::Max] {
        let made: PaneInfoResult = serde_json::from_value(result("pane_info", fill)).unwrap();
        assert_eq!(
            (
                made.pane.pane_id.as_str(),
                made.pane.terminal_id.as_str(),
                made.pane.tab_id.as_str()
            ),
            ("pane_id-x", "terminal_id-x", "tab_id-x")
        );
        let moved: PaneMoveOutcome = serde_json::from_value(result("pane_move", fill)).unwrap();
        let m = moved.move_result;
        assert!(m.changed);
        assert_eq!(m.pane.pane_id, "pane_id-x");
        assert_eq!(m.pane.tab_id, "tab_id-x");
        let tabs: TabListResult = serde_json::from_value(result("tab_list", fill)).unwrap();
        let exported: LayoutExportResult =
            serde_json::from_value(result("layout_export", fill)).unwrap();
        assert_eq!(exported.layout.tab_id, "tab_id-x");
        if fill == Fill::Max {
            assert_eq!(m.created_tab.map(|t| t.tab_id).as_deref(), Some("tab_id-x"));
            assert_eq!(m.closed_tab_id.as_deref(), Some("closed_tab_id-x"));
            assert_eq!(tabs.tabs.items[0].tab_id, "tab_id-x");
            assert_eq!(exported.layout.root.pane_ids(), vec!["pane_id-x"]);
        } else {
            assert_eq!(m.created_tab, None);
            assert_eq!(m.closed_tab_id, None);
            assert!(tabs.tabs.items.is_empty());
        }
    }
}

// ---------------------------------------------------------------------------
// Tagged unions and enums used inside params and results
// ---------------------------------------------------------------------------

fn roundtrip_each_alternative<T>(
    schema: &Schema,
    section: &str,
    name: &str,
    expected_alternatives: usize,
) where
    T: serde::de::DeserializeOwned + serde::Serialize,
{
    let def = schema.def(section, name);
    let alternatives = schema.alternatives(def);
    assert_eq!(
        alternatives.len(),
        expected_alternatives,
        "{section}/{name}: number of variants changed"
    );
    for alternative in alternatives {
        for fill in [Fill::Min, Fill::Max] {
            let generated = schema.generate(alternative, fill);
            let typed: T = serde_json::from_value(generated.clone()).unwrap_or_else(|err| {
                panic!("{section}/{name}: {generated} does not decode: {err}")
            });
            let encoded = serde_json::to_value(typed).unwrap();
            assert_valid(
                schema,
                def,
                &encoded,
                &format!("{section}/{name} as the crate encodes it"),
            );
            if fill == Fill::Max {
                assert_eq!(
                    encoded, generated,
                    "{section}/{name} differs from the schema"
                );
            }
        }
    }
}

#[test]
fn tagged_unions_match_the_schema() {
    let schema = Schema::load();
    roundtrip_each_alternative::<PaneMoveDestination>(&schema, "request", "PaneMoveDestination", 3);
    roundtrip_each_alternative::<OutputMatch>(&schema, "request", "OutputMatch", 2);
    roundtrip_each_alternative::<LayoutNode>(&schema, "success_response", "LayoutNode", 2);
    // No layout variant may fall back to `Other`, in its smallest form
    // either: a node that does not fit decodes to `Other` instead of
    // failing, so the round trip above would not notice.
    for alternative in schema.alternatives(schema.def("success_response", "LayoutNode")) {
        for fill in [Fill::Min, Fill::Max] {
            let generated = schema.generate(alternative, fill);
            let node: LayoutNode = serde_json::from_value(generated.clone()).unwrap();
            assert!(
                !matches!(node, LayoutNode::Other(_)),
                "{fill:?} layout node is not typed: {generated}"
            );
        }
    }
}

/// Decodes a schema definition STRICTLY into the crate's type (smallest and
/// fullest form) and compares the fullest form after encoding.
fn roundtrip_definition<T>(schema: &Schema, name: &str)
where
    T: serde::de::DeserializeOwned + serde::Serialize,
{
    let def = schema.def("success_response", name);
    for fill in [Fill::Min, Fill::Max] {
        let generated = schema.generate(def, fill);
        let typed: T = serde_json::from_value(generated.clone()).unwrap_or_else(|err| {
            panic!(
                "{name}: a schema-valid {fill:?} value does not decode ({err}).\n  \
                 The crate requires a field the schema calls optional, or a type changed.\n  {generated}"
            )
        });
        let encoded = serde_json::to_value(typed).unwrap();
        assert_valid(
            schema,
            def,
            &encoded,
            &format!("{name} as the crate encodes it"),
        );
        if fill == Fill::Max {
            assert_eq!(encoded, generated, "{name} differs from the schema");
        }
    }
}

#[test]
fn types_that_are_decoded_leniently_match_the_schema_strictly() {
    // Inside a result these types are decoded leniently: a nested object
    // that does not fit becomes `None` or a default, and a row that does not
    // fit is left out of its list. That must not hide a difference between
    // the crate and the schema, so each of them is also decoded on its own,
    // where nothing is lenient.
    let schema = Schema::load();
    roundtrip_definition::<AgentSessionInfo>(&schema, "AgentSessionInfo");
    roundtrip_definition::<PaneScrollInfo>(&schema, "PaneScrollInfo");
    roundtrip_definition::<WorkspaceWorktreeInfo>(&schema, "WorkspaceWorktreeInfo");
    roundtrip_definition::<ServerCapabilities>(&schema, "ServerCapabilities");
    roundtrip_definition::<PaneLayoutSnapshot>(&schema, "PaneLayoutSnapshot");
    roundtrip_definition::<PaneLayoutSplit>(&schema, "PaneLayoutSplit");
    // `pid` and `name` are required by the schema and defaulted here.
    roundtrip_definition::<ProcessInfoEntry>(&schema, "PaneProcessInfoProcess");
    roundtrip_definition::<PaneProcessInfo>(&schema, "PaneProcessInfo");
    // The row types of the lists.
    roundtrip_definition::<WorkspaceInfo>(&schema, "WorkspaceInfo");
    roundtrip_definition::<TabInfo>(&schema, "TabInfo");
    roundtrip_definition::<PaneInfo>(&schema, "PaneInfo");
    roundtrip_definition::<AgentInfo>(&schema, "AgentInfo");

    // And in the fullest form of every result nothing was dropped: no row
    // skipped, no optional object lost.
    let snapshot: SessionSnapshot = serde_json::from_value(
        schema.generate(schema.result_schema("session_snapshot"), Fill::Max)["snapshot"].clone(),
    )
    .unwrap();
    assert_eq!(snapshot.skipped_rows(), 0);
    assert_eq!(
        (
            snapshot.workspaces.len(),
            snapshot.tabs.len(),
            snapshot.panes.len(),
            snapshot.layouts.len(),
            snapshot.agents.len()
        ),
        (1, 1, 1, 1, 1)
    );
    assert!(snapshot.panes[0].agent_session.is_some());
    assert!(snapshot.panes[0].scroll.is_some());
    assert!(snapshot.agents[0].agent_session.is_some());
    assert!(snapshot.workspaces[0].worktree.is_some());
    assert_eq!(snapshot.panes[0].tokens.len(), 1);
    assert_eq!(snapshot.panes[0].state_labels.len(), 1);
}

#[test]
fn subscription_entries_match_the_schema() {
    let schema = Schema::load();
    let def = schema.def("request", "Subscription");
    let in_schema = schema.tags(def, "type");

    let mut expected: Vec<&str> = LifecycleKind::ALL
        .iter()
        .filter(|kind| kind.is_subscribable())
        .map(|kind| kind.dot_name())
        .collect();
    expected.extend([
        "pane.output_matched",
        "pane.agent_status_changed",
        "pane.scroll_changed",
    ]);
    let have: BTreeSet<&str> = in_schema.iter().map(String::as_str).collect();
    let want: BTreeSet<&str> = expected.into_iter().collect();
    assert_eq!(
        have, want,
        "subscription types differ (left: schema, right: crate)"
    );

    for alternative in schema.alternatives(def) {
        for fill in [Fill::Min, Fill::Max] {
            let generated = schema.generate(alternative, fill);
            let subscription = Subscription::from_value(generated.clone());
            assert!(
                !matches!(subscription, Subscription::Custom(_)),
                "subscription entry {generated} is not typed"
            );
            let encoded = subscription.to_value();
            assert_valid(
                &schema,
                def,
                &encoded,
                "subscription entry as the crate encodes it",
            );
            if fill == Fill::Max {
                assert_eq!(encoded, generated);
            }
        }
    }

    // There is no global agent-status subscription: the entry needs a pane.
    let status = schema
        .branch(def, "type", "pane.agent_status_changed")
        .unwrap();
    assert!(status["required"]
        .as_array()
        .unwrap()
        .contains(&json!("pane_id")));
    assert!(!have.contains("pane.output_changed"));

    // `Subscription::all_lifecycle()` is exactly the global entries.
    let all: Vec<Value> = Subscription::all_lifecycle()
        .iter()
        .map(Subscription::to_value)
        .collect();
    assert_eq!(all.len(), have.len() - 3);
    for entry in &all {
        assert_valid(&schema, def, entry, "lifecycle subscription entry");
    }
}

#[test]
fn enum_values_match_the_schema() {
    let schema = Schema::load();
    let cases: &[(&str, &str, &[&str])] = &[
        ("request", "AgentStatus", AgentStatus::KNOWN),
        ("success_response", "AgentStatus", AgentStatus::KNOWN),
        ("event", "AgentStatus", AgentStatus::KNOWN),
        ("subscription_event", "AgentStatus", AgentStatus::KNOWN),
        ("request", "SplitDirection", SplitDirection::KNOWN),
        ("success_response", "SplitDirection", SplitDirection::KNOWN),
        ("request", "PaneDirection", PaneDirection::KNOWN),
        ("request", "ReadSource", ReadSource::KNOWN),
        ("success_response", "ReadSource", ReadSource::KNOWN),
        ("request", "ReadFormat", ReadFormat::KNOWN),
        ("success_response", "ReadFormat", ReadFormat::KNOWN),
        (
            "success_response",
            "AgentSessionRefKind",
            AgentSessionRefKind::KNOWN,
        ),
        (
            "request",
            "PaneRightClickTarget",
            PaneRightClickTarget::KNOWN,
        ),
        ("success_response", "PaneSwapReason", PaneSwapReason::KNOWN),
        ("success_response", "PaneMoveReason", PaneMoveReason::KNOWN),
        (
            "success_response",
            "PaneResizeReason",
            PaneResizeReason::KNOWN,
        ),
        (
            "success_response",
            "NotificationShowReason",
            NotificationShowReason::KNOWN,
        ),
        ("request", "NotificationShowSound", NotificationSound::KNOWN),
        ("request", "ToastHerdrPosition", ToastPosition::KNOWN),
    ];
    for (section, name, known) in cases {
        assert_eq!(
            schema.enum_values(section, name),
            *known,
            "{section}/{name}: enum values differ (left: schema, right: crate)"
        );
    }
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_events_match_the_schema() {
    let schema = Schema::load();
    let kinds = schema.enum_values("event", "EventKind");
    let known: Vec<&str> = LifecycleKind::ALL
        .iter()
        .map(|kind| kind.wire_name())
        .collect();
    assert_eq!(
        kinds, known,
        "event kinds differ (left: schema, right: crate)"
    );

    let data = schema.def("event", "EventData");
    assert_eq!(
        schema.tags(data, "type"),
        kinds,
        "EventData variants and EventKind disagree"
    );

    for kind in &kinds {
        let variant = schema.branch(data, "type", kind).unwrap();
        for fill in [Fill::Min, Fill::Max] {
            let envelope = json!({ "event": kind, "data": schema.generate(variant, fill) });
            assert_valid(
                &schema,
                schema.section("event"),
                &envelope,
                "generated event",
            );
            let event = Event::from_envelope(&envelope).unwrap();
            assert!(
                event.is_typed(),
                "{kind}: a schema-valid {fill:?} event decodes to Other: {envelope}"
            );
            assert_eq!(
                event.lifecycle_kind().map(LifecycleKind::wire_name),
                Some(kind.as_str())
            );
            // The status event is re-encoded in its per-pane form; all others
            // must come back unchanged.
            if kind != "pane_agent_status_changed" {
                let encoded = event.to_envelope();
                assert_valid(
                    &schema,
                    schema.section("event"),
                    &encoded,
                    "event as the crate encodes it",
                );
                if fill == Fill::Max {
                    assert_eq!(
                        encoded, envelope,
                        "{kind}: the crate's event and the schema differ"
                    );
                }
            }
        }
    }
}

#[test]
fn per_pane_subscription_events_match_the_schema() {
    let schema = Schema::load();
    let kinds = schema.enum_values("subscription_event", "SubscriptionEventKind");
    assert_eq!(
        kinds,
        [
            "pane.output_matched",
            "pane.agent_status_changed",
            "pane.scroll_changed"
        ]
    );
    let payloads = [
        "PaneOutputMatchedEvent",
        "PaneAgentStatusChangedEvent",
        "PaneScrollChangedEvent",
    ];
    // The payload union is untagged, in the same order as the kinds
    // (`src/api/schema/events.rs:368-390`).
    let union: Vec<&Value> =
        schema.alternatives(schema.def("subscription_event", "SubscriptionEventData"));
    assert_eq!(union.len(), payloads.len());

    for (kind, payload) in kinds.iter().zip(payloads) {
        let payload_schema = schema.def("subscription_event", payload);
        for fill in [Fill::Min, Fill::Max] {
            let envelope = json!({ "event": kind, "data": schema.generate(payload_schema, fill) });
            let errors = schema.validate(schema.section("subscription_event"), &envelope, false);
            assert!(errors.is_empty(), "{errors:?}");
            let event = Event::from_envelope(&envelope).unwrap();
            assert!(event.is_typed(), "{kind}: decodes to Other: {envelope}");
            let encoded = event.to_envelope();
            assert_eq!(encoded["event"], json!(kind));
            assert_valid(
                &schema,
                payload_schema,
                &encoded["data"],
                "subscription event payload",
            );
            if fill == Fill::Max {
                assert_eq!(
                    encoded, envelope,
                    "{kind}: the crate's event and the schema differ"
                );
            }
        }
    }
}

fn sorted_keys(node: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = node
        .as_object()
        .map(|map| map.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    keys
}

#[test]
fn error_responses_match_the_schema() {
    let schema = Schema::load();
    let error = schema.section("error_response");

    // The exact shape `wire::decode_line` reads: `{id, error: {code,
    // message}}`, all four required, all strings. A field that is added,
    // removed, renamed or made required in a newer herdr changes these.
    assert_eq!(error["type"], "object");
    assert_eq!(sorted_keys(&error["properties"]), ["error", "id"]);
    assert_eq!(error["required"], json!(["id", "error"]));
    assert_eq!(error["properties"]["id"], json!({ "type": "string" }));
    assert_eq!(
        error["properties"]["error"],
        json!({ "$ref": "#/schemas/error_response/$defs/ErrorBody" })
    );
    assert_eq!(sorted_keys(&error["$defs"]), ["ErrorBody"]);
    let body = schema.def("error_response", "ErrorBody");
    assert_eq!(
        *body,
        json!({
            "type": "object",
            "properties": { "code": { "type": "string" }, "message": { "type": "string" } },
            "required": ["code", "message"],
        })
    );

    for fill in [Fill::Min, Fill::Max] {
        let generated = schema.generate(error, fill);
        assert_valid(&schema, error, &generated, "generated error response");
        assert_eq!(
            generated,
            json!({ "id": "id-x", "error": { "code": "code-x", "message": "message-x" } })
        );
        match wire::decode_line("ping", &generated.to_string()).unwrap() {
            wire::Line::Failure { id, code, message } => {
                assert_eq!(id, "id-x");
                assert_eq!(code, ErrorCode::Other("code-x".into()));
                assert_eq!(message, "message-x");
            }
            other => panic!("expected a failure line, got {other:?}"),
        }
    }
    // The fake writes its errors in exactly this shape (strict: no extras).
    let fake_line = json!({ "id": "x", "error": { "code": "pane_not_found", "message": "m" } });
    assert_valid(
        &schema,
        error,
        &fake_line,
        "an error line as the fake writes it",
    );

    // The envelope of a success response.
    let success = schema.section("success_response");
    assert_eq!(success["required"], json!(["id", "result"]));
    assert_eq!(sorted_keys(&success["properties"]), ["id", "result"]);
}

/// Methods without a typed call that herdd is expected to use through
/// `call_raw`: `(method, result type, fingerprint of the params schema,
/// fingerprint of the result schema)`. The result type is what herdr 0.9.5
/// answers with (`src/app/api/layouts.rs:226`, `src/api/wait.rs:645`,
/// `:806`, `src/app/api/panes.rs:1554-1597`). `workspace.create` was pinned
/// here until it got a typed call; `pane.process_info` never was.
///
/// The fingerprints cover every definition the schemas refer to. When one
/// changes with a newer herdr, read the diff of the schema for that method,
/// adjust the `call_raw` callers, and update the value.
const UNTYPED_METHODS_HERDD_USES: &[(&str, &str, &str, &str)] = &[
    (
        "layout.apply",
        "layout_apply",
        "ecd97d7fa7584a02",
        "aefafc31e4038d31",
    ),
    (
        "agent.wait",
        "agent_info",
        "ea25e60cad0bd063",
        "33b2f1b3e696fd85",
    ),
    (
        "events.wait",
        "wait_matched",
        "dc45d895224e3749",
        "d95764b70f063377",
    ),
    (
        "pane.report_agent",
        "ok",
        "ad654bbb5f6591a5",
        "0c187240b8dc6378",
    ),
];

#[test]
fn untyped_methods_herdd_uses_are_pinned() {
    let schema = Schema::load();
    let actual: Vec<(String, String, String, String)> = UNTYPED_METHODS_HERDD_USES
        .iter()
        .map(|(method, result_type, _, _)| {
            assert!(
                SCHEMA_METHODS_WITHOUT_A_TYPED_CALL.contains(method),
                "{method} has a typed call now; drop it from this list"
            );
            (
                (*method).to_owned(),
                (*result_type).to_owned(),
                schema.fingerprint(schema.params_schema(method)),
                schema.fingerprint(schema.result_schema(result_type)),
            )
        })
        .collect();
    let pinned: Vec<(String, String, String, String)> = UNTYPED_METHODS_HERDD_USES
        .iter()
        .map(|(method, result_type, params, result)| {
            (
                (*method).to_owned(),
                (*result_type).to_owned(),
                (*params).to_owned(),
                (*result).to_owned(),
            )
        })
        .collect();
    assert_eq!(
        actual, pinned,
        "the params or result schema of a method herdd calls through call_raw changed \
         (left: vendored schema, right: pinned)"
    );
}

#[test]
fn the_fingerprint_sees_changes_in_referenced_definitions() {
    // The pin above is only worth something if a change deep inside a shared
    // definition changes the fingerprint.
    let mut schema = Schema::load();
    let before: Vec<String> = ["layout.apply", "agent.wait", "pane.report_agent"]
        .iter()
        .map(|method| schema.fingerprint(schema.params_schema(method)))
        .collect();
    let result_before = schema.fingerprint(schema.result_schema("agent_info"));
    let layout_before = schema.fingerprint(schema.result_schema("layout_apply"));

    // A new optional field on a definition that `agent_info` refers to.
    schema.root["schemas"]["success_response"]["$defs"]["AgentInfo"]["properties"]["mood"] =
        json!({ "type": "string" });
    assert_ne!(
        schema.fingerprint(schema.result_schema("agent_info")),
        result_before
    );
    // An unrelated result is untouched.
    assert_eq!(
        schema.fingerprint(schema.result_schema("layout_apply")),
        layout_before
    );
    // A new required param.
    let params = schema.root["schemas"]["request"]["oneOf"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|branch| branch["properties"]["method"]["const"] == "pane.report_agent")
        .unwrap();
    let target = params["properties"]["params"]["$ref"]
        .as_str()
        .map(|reference| reference.trim_start_matches('#').to_owned());
    match target {
        Some(pointer) => {
            schema.root.pointer_mut(&pointer).unwrap()["required"] = json!(["cwd", "why"]);
        }
        None => params["properties"]["params"]["required"] = json!(["cwd", "why"]),
    }
    let after: Vec<String> = ["layout.apply", "agent.wait", "pane.report_agent"]
        .iter()
        .map(|method| schema.fingerprint(schema.params_schema(method)))
        .collect();
    assert_eq!(after[..2], before[..2]);
    assert_ne!(after[2], before[2]);
}

// ---------------------------------------------------------------------------
// The fake server speaks schema-valid JSON
// ---------------------------------------------------------------------------

struct Recorder<'a> {
    schema: &'a Schema,
    client: Client,
    seen: BTreeSet<&'static str>,
}

impl Recorder<'_> {
    /// Calls a method on the fake with typed params and validates the raw
    /// result against the schema.
    async fn call<P: serde::Serialize>(&mut self, method: Method, params: &P) -> Value {
        let name = method.as_str();
        let params = serde_json::to_value(params).unwrap();
        assert_valid(
            self.schema,
            self.schema.params_schema(name),
            &params,
            &format!("{name} params"),
        );
        let result = self
            .client
            .call_raw(name, params)
            .await
            .unwrap_or_else(|err| panic!("{name} failed on the fake: {err}"));
        assert_eq!(result["type"], method.result_type(), "{name}");
        assert_valid(
            self.schema,
            self.schema.def("success_response", "ResponseResult"),
            &result,
            &format!("the fake's {name} result"),
        );
        self.seen.insert(name);
        result
    }
}

#[tokio::test]
async fn the_fake_server_speaks_schema_valid_json() {
    let schema = Schema::load();
    let fake = FakeHerdr::start().await.unwrap();
    let mut rec = Recorder {
        schema: &schema,
        client: fake.client(),
        seen: BTreeSet::new(),
    };

    // A raw subscription connection, to see the event lines as written.
    let mut events = tokio::net::UnixStream::connect(fake.socket_path())
        .await
        .unwrap();
    let mut subscriptions = Subscription::all_lifecycle();
    subscriptions.push(Subscription::PaneAgentStatusChanged {
        pane_id: "w1:p1".into(),
        agent_status: None,
    });
    let subscribe = wire::encode_request(
        "contract:sub",
        "events.subscribe",
        &EventsSubscribeParams { subscriptions },
    )
    .unwrap();
    let request: Value = serde_json::from_str(&subscribe).unwrap();
    assert!(schema
        .validate(schema.section("request"), &request, false)
        .is_empty());
    events
        .write_all(format!("{subscribe}\n").as_bytes())
        .await
        .unwrap();
    let mut events = BufReader::new(events).lines();
    let ack: Value = serde_json::from_str(&events.next_line().await.unwrap().unwrap()).unwrap();
    assert_valid(
        &schema,
        schema.section("success_response"),
        &ack,
        "subscription ack",
    );
    assert_eq!(ack["id"], "contract:sub");
    rec.seen.insert("events.subscribe");

    rec.call(Method::Ping, &Empty {}).await;
    rec.call(Method::WorkspaceList, &Empty {}).await;
    let created = rec
        .call(
            Method::TabCreate,
            &TabCreateParams {
                workspace_id: Some("w1".into()),
                label: Some("scratch".into()),
                ..Default::default()
            },
        )
        .await;
    let tab_id = created["tab"]["tab_id"].as_str().unwrap().to_owned();
    let root = created["root_pane"]["pane_id"].as_str().unwrap().to_owned();
    rec.call(
        Method::WorkspaceCreate,
        &WorkspaceCreateParams {
            cwd: Some("/home/user/src".into()),
            env: [("HERD_SESSION".to_owned(), "s-1".to_owned())].into(),
            focus: false,
            label: Some("ws-created".into()),
            source_workspace_id: Some("w1".into()),
        },
    )
    .await;
    rec.call(
        Method::PaneProcessInfo,
        &PaneProcessInfoParams {
            pane_id: Some(root.clone()),
        },
    )
    .await;
    let split = rec
        .call(
            Method::PaneSplit,
            &PaneSplitParams::new(&root, SplitDirection::Right),
        )
        .await;
    let second = split["pane"]["pane_id"].as_str().unwrap().to_owned();
    rec.call(Method::TabList, &TabListParams::default()).await;
    rec.call(
        Method::TabGet,
        &TabTarget {
            tab_id: tab_id.clone(),
        },
    )
    .await;
    rec.call(
        Method::TabRename,
        &TabRenameParams {
            tab_id: tab_id.clone(),
            label: "renamed".into(),
        },
    )
    .await;
    rec.call(
        Method::TabMove,
        &TabMoveParams {
            tab_id: tab_id.clone(),
            insert_index: 0,
        },
    )
    .await;
    rec.call(Method::PaneList, &PaneListParams::default()).await;
    rec.call(
        Method::PaneGet,
        &PaneTarget {
            pane_id: root.clone(),
        },
    )
    .await;
    rec.call(Method::PaneRead, &PaneReadParams::visible(&root).lines(5))
        .await;
    rec.call(
        Method::PaneLayout,
        &PaneLayoutParams {
            pane_id: Some(root.clone()),
        },
    )
    .await;
    rec.call(
        Method::LayoutExport,
        &LayoutExportParams {
            tab_id: Some(tab_id.clone()),
            pane_id: None,
        },
    )
    .await;
    rec.call(
        Method::LayoutSetSplitRatio,
        &LayoutSetSplitRatioParams {
            tab_id: Some(tab_id.clone()),
            pane_id: None,
            path: vec![],
            ratio: 0.3,
        },
    )
    .await;
    rec.call(Method::PaneSwap, &PaneSwapParams::explicit(&root, &second))
        .await;
    rec.call(
        Method::PaneSwap,
        &PaneSwapParams::directional(&root, PaneDirection::Left),
    )
    .await;
    rec.call(
        Method::PaneResize,
        &PaneResizeParams {
            pane_id: Some(root.clone()),
            direction: PaneDirection::Right,
            amount: Some(0.1),
        },
    )
    .await;
    rec.call(
        Method::PaneRename,
        &PaneRenameParams {
            pane_id: root.clone(),
            label: Some("probe".into()),
        },
    )
    .await;
    rec.call(
        Method::PaneSendText,
        &PaneSendTextParams {
            pane_id: root.clone(),
            text: "echo hi".into(),
        },
    )
    .await;
    rec.call(
        Method::PaneSendKeys,
        &PaneSendKeysParams {
            pane_id: root.clone(),
            keys: vec!["enter".into()],
        },
    )
    .await;
    rec.call(
        Method::PaneSendInput,
        &PaneSendInputParams {
            pane_id: root.clone(),
            text: "ls".into(),
            keys: vec!["enter".into()],
        },
    )
    .await;
    rec.call(
        Method::PaneReportMetadata,
        &PaneReportMetadataParams {
            pane_id: root.clone(),
            source: "user:test".into(),
            title: Some("Title".into()),
            tokens: [("model".to_owned(), Some("x".to_owned()))].into(),
            ttl_ms: Some(1000),
            ..Default::default()
        },
    )
    .await;
    rec.call(
        Method::PaneReportAgentSession,
        &PaneReportAgentSessionParams {
            pane_id: root.clone(),
            source: "herd:test".into(),
            agent: "claude".into(),
            agent_session_id: Some("session-1".into()),
            ..Default::default()
        },
    )
    .await;
    rec.call(
        Method::AgentStart,
        &AgentStartParams {
            name: "worker-1".into(),
            kind: "claude".into(),
            pane_id: "w1:p1".into(),
            args: vec!["--resume".into()],
            timeout_ms: Some(30_000),
        },
    )
    .await;
    assert_eq!(fake.set_agent_status("w1:p1", AgentStatus::Idle), 1);
    rec.call(Method::AgentList, &Empty {}).await;
    rec.call(
        Method::AgentGet,
        &AgentTarget {
            target: "worker-1".into(),
        },
    )
    .await;
    rec.call(
        Method::AgentPrompt,
        &AgentPromptParams {
            target: "worker-1".into(),
            text: "hello".into(),
            wait: Some(AgentPromptWait {
                until: vec![AgentStatus::Done],
                timeout_ms: Some(5000),
            }),
        },
    )
    .await;
    rec.call(
        Method::AgentRename,
        &AgentRenameParams {
            target: "w1:p1".into(),
            name: Some("worker-2".into()),
        },
    )
    .await;
    rec.call(Method::SessionSnapshot, &Empty {}).await;
    rec.call(
        Method::NotificationShow,
        &NotificationShowParams {
            title: "done".into(),
            body: Some("body".into()),
            position: Some(ToastPosition::TopRight),
            sound: NotificationSound::Done,
        },
    )
    .await;
    for destination in [
        PaneMoveDestination::NewTab {
            workspace_id: None,
            label: Some("moved".into()),
        },
        PaneMoveDestination::Tab {
            tab_id: tab_id.clone(),
            target_pane_id: Some(root.clone()),
            split: SplitDirection::Down,
            ratio: Some(0.4),
        },
        PaneMoveDestination::NewWorkspace {
            label: Some("ws".into()),
            tab_label: Some("tab".into()),
        },
    ] {
        let moved = rec
            .call(
                Method::PaneMove,
                &PaneMoveParams {
                    pane_id: fake
                        .with_model(|model| model.snapshot())
                        .panes
                        .iter()
                        .find(|pane| {
                            pane.label.is_none()
                                && pane.agent.is_none()
                                && pane.workspace_id == "w1"
                        })
                        .map(|pane| pane.pane_id.clone())
                        .unwrap_or_else(|| second.clone()),
                    destination,
                    focus: false,
                },
            )
            .await;
        assert_eq!(moved["move_result"]["changed"], true);
    }
    let extra = rec
        .call(
            Method::PaneSplit,
            &PaneSplitParams::new(&root, SplitDirection::Down),
        )
        .await;
    rec.call(
        Method::PaneFocus,
        &PaneTarget {
            pane_id: extra["pane"]["pane_id"].as_str().unwrap().to_owned(),
        },
    )
    .await;
    rec.call(
        Method::PaneClose,
        &PaneTarget {
            pane_id: extra["pane"]["pane_id"].as_str().unwrap().to_owned(),
        },
    )
    .await;
    rec.call(
        Method::TabClose,
        &TabTarget {
            tab_id: tab_id.clone(),
        },
    )
    .await;

    // Every method of the crate went through the fake.
    let all: BTreeSet<&str> = Method::ALL.iter().map(|method| method.as_str()).collect();
    assert_eq!(rec.seen, all);

    // Every request the fake received is schema-valid.
    for request in fake.requests() {
        let line = json!({ "id": request.id, "method": request.method, "params": request.params });
        let errors = schema.validate(schema.section("request"), &line, false);
        assert!(errors.is_empty(), "{}: {errors:?}", request.method);
    }

    // Every event line the fake wrote is schema-valid and typed.
    fake.close_subscribers();
    let mut names = BTreeSet::new();
    while let Some(line) = events.next_line().await.unwrap() {
        let envelope: Value = serde_json::from_str(&line).unwrap();
        let name = envelope["event"].as_str().unwrap().to_owned();
        let section = if name.contains('.') {
            "subscription_event"
        } else {
            "event"
        };
        if section == "event" {
            assert_valid(
                &schema,
                schema.section(section),
                &envelope,
                &format!("the fake's {name} event"),
            );
        } else {
            let errors = schema.validate(schema.section(section), &envelope, false);
            assert!(errors.is_empty(), "the fake's {name} event: {errors:?}");
        }
        assert!(
            Event::from_envelope(&envelope).unwrap().is_typed(),
            "{line}"
        );
        names.insert(name);
    }
    for expected in [
        "workspace_created",
        "tab_created",
        "pane_created",
        "layout_updated",
        "tab_renamed",
        "tab_moved",
        "pane_updated",
        "pane_agent_detected",
        "pane.agent_status_changed",
        "pane_moved",
        "pane_closed",
        "tab_closed",
    ] {
        assert!(
            names.contains(expected),
            "the fake never emitted {expected}; saw {names:?}"
        );
    }
}

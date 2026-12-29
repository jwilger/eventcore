//! Read the structural subset of directional Serde schemas.
//! Reject unfamiliar shapes rather than treating missing information as `any`.

use std::collections::BTreeMap;

use schemars::{JsonSchema, generate::SchemaSettings};
use serde_json::Value;

use crate::{Fact, Fields, Messages};

pub(super) type Variants = BTreeMap<String, Record>;

#[derive(Debug, Default)]
pub(super) struct Record {
    pub unit: bool,
    fields: BTreeMap<String, Field>,
}

#[derive(Debug)]
struct Field {
    ty: String,
    required: bool,
    nullable: bool,
}

impl Record {
    // Keep the public vocabulary coarse; don't use it to decide compatibility.
    pub(super) fn logical(&self) -> Fields {
        self.fields
            .iter()
            .map(|(name, field)| {
                let mut ty = field.ty.clone();
                let scalar = ty.trim_end_matches("[]");
                if integer_bounds(scalar).is_some() {
                    ty.replace_range(..scalar.len(), "int");
                }
                if !field.required || field.nullable {
                    ty.push('?');
                }
                (name.clone(), ty)
            })
            .collect()
    }

    pub(super) fn accepts(&self, output: &Self) -> bool {
        self.fields.len() == output.fields.len()
            && self.fields.iter().all(|(name, input)| {
                output.fields.get(name).is_some_and(|source| {
                    input.ty == source.ty
                        && (!input.required || source.required)
                        && (!source.nullable || input.nullable)
                })
            })
    }

    pub(super) fn validate(&self, fact: &Fact) -> Result<(), String> {
        let data = fact
            .data
            .as_object()
            .ok_or_else(|| format!("{}: expected a record", fact.name))?;
        if data.keys().any(|name| !self.fields.contains_key(name)) {
            return Err(format!("{}: unexpected field", fact.name));
        }
        for (name, field) in &self.fields {
            let valid = match data.get(name) {
                None => !field.required,
                Some(Value::Null) => field.nullable,
                Some(value) => matches_type(&field.ty, value),
            };
            if !valid {
                return Err(format!("{}: missing or invalid field {name}", fact.name));
            }
        }
        Ok(())
    }
}

fn integer_bounds(format: &str) -> Option<(i128, i128)> {
    Some(match format {
        "uint8" => (0, u8::MAX.into()),
        "uint16" => (0, u16::MAX.into()),
        "uint32" => (0, u32::MAX.into()),
        "uint64" | "uint" | "uint128" => (0, u64::MAX.into()),
        "int8" => (i8::MIN.into(), i8::MAX.into()),
        "int16" => (i16::MIN.into(), i16::MAX.into()),
        "int32" => (i32::MIN.into(), i32::MAX.into()),
        "int64" | "int" => (i64::MIN.into(), i64::MAX.into()),
        "int128" | "integer" => (i64::MIN.into(), u64::MAX.into()),
        _ => return None,
    })
}

fn integer_value(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
}

fn matches_type(ty: &str, value: &Value) -> bool {
    if let Some(item) = ty.strip_suffix("[]") {
        return value
            .as_array()
            .is_some_and(|items| items.iter().all(|v| matches_type(item, v)));
    }
    match ty {
        "s" | "g" | "date" | "dt" => value.is_string(),
        "bool" => value.is_boolean(),
        _ => integer_bounds(ty).is_some_and(|(min, max)| {
            integer_value(value).is_some_and(|n| (min..=max).contains(&n))
        }),
    }
}

pub(super) fn select<'a>(
    names: impl IntoIterator<Item = &'a String>,
    variants: &Variants,
) -> Result<Messages, String> {
    names
        .into_iter()
        .map(|name| {
            let record = variants
                .get(name)
                .ok_or_else(|| format!("{name} is not a variant of the bound type"))?;
            Ok((name.clone(), record.logical()))
        })
        .collect()
}

pub(super) fn record<T: JsonSchema>(settings: SchemaSettings) -> Result<Record, String> {
    let schema = settings.into_generator().into_root_schema_for::<T>();
    let root = schema.as_value();
    fields(root, root)
}

pub(super) fn variants<T: JsonSchema>(settings: SchemaSettings) -> Result<Variants, String> {
    let schema = settings.into_generator().into_root_schema_for::<T>();
    parse_variants(schema.as_value())
}

fn parse_variants(root: &Value) -> Result<Variants, String> {
    let node = resolve(root, root)?;
    let mut messages = Variants::new();
    // schemars emits `not: {}` for an uninhabited enum.
    if node["not"].as_object().is_some_and(|obj| obj.is_empty()) {
        check_keys(node, &["not"])?;
        return Ok(messages);
    }
    let branches = if let Some(branches) = node["oneOf"].as_array() {
        check_keys(node, &["oneOf"])?;
        branches.as_slice()
    } else if node["type"] == "string" {
        std::slice::from_ref(node)
    } else {
        return Err("expected an externally tagged enum".into());
    };
    for branch in branches {
        let branch = resolve(root, branch)?;
        if branch["type"] == "string" {
            // Documented unit variants get individual `const` schemas.
            check_keys(branch, &["type", "enum", "const"])?;
            let names = match (branch.get("enum"), branch.get("const")) {
                (Some(Value::Array(names)), None) if !names.is_empty() => names.as_slice(),
                (None, Some(name)) => std::slice::from_ref(name),
                _ => return Err("expected unit variant names".into()),
            };
            for name in names {
                let name = name.as_str().ok_or("expected a string variant name")?;
                if messages
                    .insert(
                        name.into(),
                        Record {
                            unit: true,
                            ..Record::default()
                        },
                    )
                    .is_some()
                {
                    return Err(format!("duplicate variant {name}"));
                }
            }
            continue;
        }
        check_keys(
            branch,
            &["type", "properties", "required", "additionalProperties"],
        )?;
        let Some([Value::String(name)]) = branch["required"].as_array().map(Vec::as_slice) else {
            return Err("expected exactly one required variant tag".into());
        };
        if branch["type"] != "object"
            || branch["additionalProperties"] != false
            || !branch["properties"]
                .as_object()
                .is_some_and(|p| p.len() == 1 && p.contains_key(name))
        {
            return Err(format!("expected an external tag for {name}"));
        }
        let payload = fields(root, &branch["properties"][name])
            .map_err(|e| format!("variant {name}: {e}"))?;
        if messages.insert(name.clone(), payload).is_some() {
            return Err(format!("duplicate variant {name}"));
        }
    }
    if messages.is_empty() {
        return Err("unsupported empty oneOf".into());
    }
    Ok(messages)
}

// Only annotations may accompany a reference or composition. In particular,
// don't discard sibling constraints that could change the set of fields.
fn check_keys(node: &Value, allowed: &[&str]) -> Result<(), String> {
    for key in node.as_object().ok_or("expected a schema object")?.keys() {
        if !matches!(
            key.as_str(),
            "$schema"
                | "$defs"
                | "definitions"
                | "title"
                | "description"
                | "default"
                | "examples"
                | "deprecated"
                | "readOnly"
                | "writeOnly"
        ) && !allowed.contains(&key.as_str())
        {
            return Err(format!("unsupported schema keyword {key}"));
        }
    }
    Ok(())
}

fn resolve<'a>(root: &'a Value, mut node: &'a Value) -> Result<&'a Value, String> {
    for _ in 0..64 {
        let Some(reference) = node.get("$ref") else {
            return Ok(node);
        };
        check_keys(node, &["$ref"])?;
        let pointer = reference
            .as_str()
            .and_then(|s| s.strip_prefix('#'))
            .filter(|p| p.starts_with('/'))
            .ok_or_else(|| format!("unsupported reference {reference}"))?;
        node = root
            .pointer(pointer)
            .ok_or_else(|| format!("unresolved reference {reference}"))?;
    }
    Err("cyclic or excessively deep schema reference".into())
}

fn fields(root: &Value, node: &Value) -> Result<Record, String> {
    let node = resolve(root, node)?;
    if node["type"] != "object" {
        return Err("expected a record with named fields".into());
    }
    check_keys(
        node,
        &["type", "properties", "required", "additionalProperties"],
    )?;
    if node
        .get("additionalProperties")
        .is_some_and(|value| value != false)
    {
        return Err("unsupported map or open-ended record".into());
    }
    let mut result = Record::default();
    let required = match node.get("required") {
        None => &[][..],
        Some(Value::Array(names)) => names.as_slice(),
        _ => return Err("expected a list of required fields".into()),
    };
    if let Some(properties) = node.get("properties") {
        for (name, property) in properties.as_object().ok_or("expected named properties")? {
            let (ty, nullable) =
                field_type(root, property, 0).map_err(|e| format!("field {name}: {e}"))?;
            let _ = result.fields.insert(
                name.clone(),
                Field {
                    ty,
                    nullable,
                    required: required.iter().any(|key| key == name),
                },
            );
        }
    }
    for name in required {
        if !name
            .as_str()
            .is_some_and(|key| result.fields.contains_key(key))
        {
            return Err(format!("unknown required field {name}"));
        }
    }
    Ok(result)
}

fn field_type(root: &Value, node: &Value, depth: usize) -> Result<(String, bool), String> {
    // Also bound recursion through array items and nullable references.
    if depth >= 64 {
        return Err("recursive or excessively deep field type".into());
    }
    let node = resolve(root, node)?;
    if let Some(choices) = node["anyOf"].as_array() {
        check_keys(node, &["anyOf"])?;
        let (null, value) = match choices.as_slice() {
            [a, b] if a["type"] == "null" => (a, b),
            [a, b] if b["type"] == "null" => (b, a),
            _ => return Err("unsupported field union".into()),
        };
        check_keys(null, &["type"])?;
        let (ty, _) = field_type(root, value, depth + 1)?;
        return Ok((ty, true));
    }
    let (kind, nullable) = match &node["type"] {
        Value::String(kind) => (kind, false),
        Value::Array(types) => match types.as_slice() {
            [Value::String(kind), other] | [other, Value::String(kind)] if other == "null" => {
                (kind, true)
            }
            _ => return Err("unsupported field union".into()),
        },
        _ => return Err("unsupported field without a concrete type".into()),
    };
    let ty = match kind.as_str() {
        "string" => {
            check_keys(node, &["type", "format"])?;
            match node.get("format") {
                None => "s",
                Some(format) => match format.as_str() {
                    Some("uuid") => "g",
                    Some("date") => "date",
                    Some("date-time") => "dt",
                    _ => return Err(format!("unsupported string format {format}")),
                },
            }
            .into()
        }
        "integer" => {
            check_keys(node, &["type", "format", "minimum", "maximum"])?;
            let format = match node.get("format") {
                None => "integer",
                Some(value) => value.as_str().ok_or("unsupported integer format")?,
            };
            let (min, max) = integer_bounds(format).ok_or("unsupported integer format")?;
            // Schemars repeats some primitive bounds. Only these are already
            // enforced by the format when comparing and validating fields.
            for (key, bound) in [("minimum", min), ("maximum", max)] {
                if let Some(value) = node.get(key)
                    && integer_value(value) != Some(bound)
                {
                    return Err(format!("unsupported {key} {value} for {format}"));
                }
            }
            format.into()
        }
        "boolean" => {
            check_keys(node, &["type"])?;
            "bool".into()
        }
        "array" => {
            check_keys(node, &["type", "items"])?;
            let (item, optional) = field_type(root, &node["items"], depth + 1)?;
            if optional {
                return Err("unsupported nullable list element".into());
            }
            format!("{item}[]")
        }
        _ => return Err(format!("unsupported field type {kind}")),
    };
    Ok((ty, nullable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;
    use serde_json::json;

    fn record<T: JsonSchema>() -> Result<Fields, String> {
        Ok(super::record::<T>(SchemaSettings::default())?.logical())
    }

    fn variants<T: JsonSchema>() -> Result<Messages, String> {
        let variants = super::variants::<T>(SchemaSettings::default())?;
        select(variants.keys(), &variants)
    }

    #[derive(JsonSchema, Serialize)]
    struct Name(String);

    #[derive(JsonSchema, Serialize)]
    struct Input {
        #[serde(rename = "label")]
        name: String,
        count: u32,
        alias: Option<Name>,
        tags: Option<Vec<String>>,
        #[serde(default)]
        flags: Vec<bool>,
    }

    #[test]
    fn records_use_serde_names_and_mark_optional_lists_last() {
        assert_eq!(
            record::<Input>().unwrap(),
            Fields::from([
                ("label".into(), "s".into()),
                ("count".into(), "int".into()),
                ("alias".into(), "s?".into()),
                ("tags".into(), "s[]?".into()),
                ("flags".into(), "bool[]?".into()),
            ])
        );
    }

    #[test]
    fn external_tags_cover_named_referenced_unit_and_empty_variants() {
        #[derive(JsonSchema, Serialize)]
        enum Event {
            Added(Input),
            Changed { active: bool },
            Rejected,
        }
        #[derive(JsonSchema)]
        enum Never {}
        let _ = (
            Event::Added,
            Event::Changed { active: true },
            Event::Rejected,
        );
        assert_eq!(
            variants::<Event>().unwrap(),
            Messages::from([
                ("Added".into(), record::<Input>().unwrap()),
                (
                    "Changed".into(),
                    Fields::from([("active".into(), "bool".into())])
                ),
                ("Rejected".into(), Fields::new()),
            ])
        );
        assert_eq!(variants::<Never>().unwrap(), Messages::new());
    }

    #[test]
    fn unit_errors_keep_their_serde_names_with_or_without_docs() {
        #[derive(JsonSchema)]
        #[serde(rename_all = "snake_case")]
        enum Error {
            /// An item with this name exists.
            AlreadyExists,
            Missing,
        }
        let _ = (Error::AlreadyExists, Error::Missing);
        assert_eq!(
            variants::<Error>().unwrap(),
            Messages::from([
                ("already_exists".into(), Fields::new()),
                ("missing".into(), Fields::new()),
            ])
        );
    }

    #[test]
    fn external_tags_require_a_closed_object_with_only_the_required_key() {
        let tag = json!({
            "type":"object", "required":["Added"], "additionalProperties":false,
            "properties":{"Added":{"type":"object"}}
        });
        let unit = json!({"type":"string", "enum":["Removed"]});
        let parsed = parse_variants(&json!({"oneOf":[unit, tag]})).unwrap();
        assert!(parsed["Removed"].unit);
        assert!(!parsed["Added"].unit);

        for (key, value) in [
            ("type", json!("array")),
            ("additionalProperties", json!(true)),
            ("properties", json!({"Added":{"type":"object"}, "extra":{}})),
            ("properties", json!({"Other":{"type":"object"}})),
        ] {
            let mut invalid = tag.clone();
            invalid[key] = value;
            let schema = json!({"oneOf":[invalid]});
            assert_eq!(
                parse_variants(&schema).unwrap_err(),
                "expected an external tag for Added",
                "{schema}"
            );
        }
        let empty = json!({"type":"string", "enum":[]});
        assert!(parse_variants(&json!({"oneOf":[unit, empty]})).is_err());
    }

    #[test]
    fn omission_and_null_are_independent_and_directional() {
        let schema =
            json!({"type":"object", "properties":{"x":{"type":"string"}}, "required":["x"]});
        let required = fields(&schema, &schema).unwrap();
        let mut optional_schema = schema.clone();
        optional_schema["required"] = json!([]);
        let optional = fields(&optional_schema, &optional_schema).unwrap();
        let mut nullable_schema = schema;
        nullable_schema["properties"]["x"]["type"] = json!(["null", "string"]);
        let nullable = fields(&nullable_schema, &nullable_schema).unwrap();

        assert_eq!(optional.logical()["x"], "s?");
        assert_eq!(nullable.logical(), optional.logical());
        assert!(optional.accepts(&optional));
        assert!(optional.accepts(&required));
        assert!(!required.accepts(&optional));
        assert!(nullable.accepts(&required));
        assert!(!required.accepts(&nullable));
        assert!(!nullable.accepts(&optional));
        assert!(!optional.accepts(&nullable));

        let absent = Fact::new("Test", json!({}));
        let null = Fact::new("Test", json!({"x":null}));
        assert!(optional.validate(&absent).is_ok());
        assert!(optional.validate(&null).is_err());
        assert!(nullable.validate(&absent).is_err());
        assert!(nullable.validate(&null).is_ok());
    }

    #[test]
    fn constrained_consumers_are_not_treated_as_plain_producers() {
        #[derive(JsonSchema, Serialize)]
        struct Payload<T> {
            value: T,
        }
        #[derive(JsonSchema, Serialize)]
        struct Nonempty(#[schemars(length(min = 1))] String);

        fn check<Output: JsonSchema, Input: JsonSchema>(constraint: &str) {
            assert!(
                super::record::<Payload<Output>>(SchemaSettings::default().for_serialize()).is_ok()
            );
            let error =
                super::record::<Payload<Input>>(SchemaSettings::default().for_deserialize())
                    .unwrap_err();
            assert!(error.contains(constraint), "{error}");
        }

        check::<u32, std::num::NonZeroU32>("minimum");
        check::<String, Nonempty>("minLength");
        check::<Vec<u8>, [u8; 4]>("Items");
    }

    #[test]
    fn unsupported_constraints_stop_record_extraction_before_comparison() {
        for (property, constraint) in [
            (
                json!({"type":"integer", "format":"uint32", "minimum":1}),
                "minimum",
            ),
            (
                json!({"type":"integer", "format":"int8", "maximum":126}),
                "maximum",
            ),
            (
                json!({"type":"integer", "exclusiveMinimum":0}),
                "exclusiveMinimum",
            ),
            (
                json!({"type":"integer", "exclusiveMaximum":10}),
                "exclusiveMaximum",
            ),
            (json!({"type":"integer", "multipleOf":2}), "multipleOf"),
            (json!({"type":"string", "format":"email"}), "email"),
            (json!({"type":"string", "minLength":1}), "minLength"),
            (json!({"type":"string", "maxLength":4}), "maxLength"),
            (json!({"type":"string", "pattern":"^x"}), "pattern"),
            (
                json!({"type":"array", "items":{"type":"integer"}, "minItems":4}),
                "minItems",
            ),
            (
                json!({"type":"array", "items":{"type":"integer"}, "maxItems":4}),
                "maxItems",
            ),
            (
                json!({"type":"array", "items":{"type":"integer"}, "uniqueItems":true}),
                "uniqueItems",
            ),
            (
                json!({"anyOf":[{"type":"null", "not":{}}, {"type":"string"}]}),
                "not",
            ),
        ] {
            let schema = json!({"type":"object", "properties":{"value":property}});
            let error = fields(&schema, &schema).unwrap_err();
            assert!(
                error.starts_with("field value: ") && error.contains(constraint),
                "{error}"
            );
        }
    }

    #[test]
    fn integer_formats_preserve_their_json_range() {
        for (format, min, max) in [
            ("uint8", 0, u64::from(u8::MAX)),
            ("uint16", 0, u64::from(u16::MAX)),
            ("uint32", 0, u64::from(u32::MAX)),
            ("uint64", 0, u64::MAX),
            ("int8", i64::from(i8::MIN), 127),
            ("int16", i64::from(i16::MIN), 32_767),
            ("int32", i64::from(i32::MIN), 2_147_483_647),
            ("int64", i64::MIN, i64::MAX as u64),
            ("int128", i64::MIN, u64::MAX),
            ("integer", i64::MIN, u64::MAX),
        ] {
            let schema = json!({"type":"integer", "format":format, "minimum":min, "maximum":max});
            assert_eq!(
                field_type(&schema, &schema, 0).unwrap(),
                (format.into(), false)
            );
            assert!(matches_type(format, &json!(min)), "{format}");
            assert!(matches_type(format, &json!(max)), "{format}");
            if let Some(below) = min.checked_sub(1) {
                assert!(!matches_type(format, &json!(below)), "{format}");
            }
            if let Some(above) = max.checked_add(1) {
                assert!(!matches_type(format, &json!(above)), "{format}");
            }
        }
    }

    #[test]
    fn nullable_unions_require_exactly_one_null_alternative() {
        for (format, expected) in [("uuid", "g"), ("date", "date"), ("date-time", "dt")] {
            let string = json!({"type":"string", "format":format});
            let null_type = json!({"type":"null"});
            for node in [
                json!({"anyOf":[null_type, string]}),
                json!({"anyOf":[string, null_type]}),
            ] {
                assert_eq!(
                    field_type(&node, &node, 0).unwrap(),
                    (expected.into(), true)
                );
            }
        }
        for node in [
            json!({"anyOf":[{"type":"string"},{"type":"boolean"}]}),
            json!({"type":["string", "boolean"]}),
        ] {
            assert!(field_type(&node, &node, 0).is_err(), "{node}");
        }
    }

    #[test]
    fn arrays_and_nullable_unions_both_count_toward_the_depth_limit() {
        let mut array = json!({"type":"boolean"});
        let mut union = array.clone();
        for _ in 0..64 {
            assert!(field_type(&array, &array, 0).is_ok());
            assert!(field_type(&union, &union, 0).is_ok());
            array = json!({"type":"array", "items":array});
            union = json!({"anyOf":[union, {"type":"null"}]});
        }
        assert!(field_type(&array, &array, 0).is_err());
        assert!(field_type(&union, &union, 0).is_err());
    }

    #[test]
    fn ambiguous_or_unrepresentable_shapes_are_errors() {
        #[derive(JsonSchema, Serialize)]
        struct Invalid {
            values: Vec<Option<String>>,
        }
        assert!(record::<Invalid>().unwrap_err().contains("values"));
        assert!(record::<BTreeMap<String, bool>>().is_err());
        assert!(variants::<Result<String, bool>>().is_err());
        let cycle = serde_json::json!({"$ref":"#/$defs/X", "$defs":{"X":{"$ref":"#/$defs/X"}}});
        assert!(resolve(&cycle, &cycle).is_err());
    }
}

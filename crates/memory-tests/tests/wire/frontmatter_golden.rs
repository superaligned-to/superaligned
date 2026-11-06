//! The frontmatter/hash golden lane (END-1099 U2; KTD-9).
//!
//! `fixtures/store/frontmatter-shapes.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-frontmatter-shapes.mjs`.
//! Every recorded shape must parse, re-serialise to the recorded bytes,
//! reconstruct from the recorded field values, and hash to the recorded
//! digest; every recorded refusal must keep its message text. Node is the
//! oracle — these assertions are against its bytes, not against ours.

use memory_core::content_hash::compute_hash;
use memory_core::frontmatter::{parse_memory, serialize_frontmatter, serialize_memory};
use memory_core::js_json::JsonValue;
use memory_core::types::MemoryFrontmatter;

const FIXTURE: &str = include_str!("../../../../fixtures/store/frontmatter-shapes.json");

/// The shapes where a parse and re-write is allowed to change bytes: the
/// handcrafted raw files (a CRLF file, a BOM file, a padded fence, blank
/// lines, duplicate keys, an unsorted block) and a body with leading
/// whitespace, which `parse_memory` trims. Everything the Node writer itself
/// emitted is a fixed point of read-then-write.
const NOT_A_FIXED_POINT: [&str; 7] = [
    "leading-whitespace-body",
    "duplicate-keys-take-the-last-value",
    "crlf-file",
    "bom-prefixed-file",
    "padded-opening-fence",
    "blank-lines-inside-the-fence",
    "whitespace-only-required-field",
];

fn fixture() -> JsonValue {
    match JsonValue::from_json_str(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn field<'a>(value: &'a JsonValue, key: &str, shape: &str) -> &'a str {
    match value.get(key).and_then(JsonValue::as_str) {
        Some(text) => text,
        None => panic!("{shape}: {key} is missing or not a string"),
    }
}

fn shape_entries(shape: &JsonValue) -> Vec<(String, JsonValue)> {
    match shape.get("fields").and_then(JsonValue::as_str) {
        Some(fields) => match JsonValue::from_json_str(fields) {
            Ok(JsonValue::Object(entries)) => entries,
            Ok(_) => panic!("fields is not an object"),
            Err(error) => panic!("fields is not JSON: {error}"),
        },
        None => panic!("fields is missing"),
    }
}

fn named_shapes() -> Vec<(String, JsonValue)> {
    let fixture = fixture();
    let shapes = match fixture.get("shapes").and_then(JsonValue::as_array) {
        Some(shapes) => shapes,
        None => panic!("fixture has no shapes array"),
    };
    shapes
        .iter()
        .map(|shape| {
            let name = field(shape, "name", "shape").to_owned();
            (name, shape.clone())
        })
        .collect()
}

#[test]
fn the_fixture_names_the_shapes_the_lane_depends_on() {
    let names: Vec<String> = named_shapes().into_iter().map(|(name, _)| name).collect();
    for required in [
        "minimal",
        "keys-sorted-regardless-of-insertion-order",
        "superseded-record",
        "legacy-heat-and-decay-fields",
        "integer-valued-numbers",
        "unicode-body",
        "null-optional-values",
        "crlf-file",
        "bom-prefixed-file",
    ] {
        assert!(
            names.iter().any(|name| name == required),
            "missing shape {required}"
        );
    }
}

#[test]
fn every_recorded_shape_parses_re_serialises_and_hashes() {
    let shapes = named_shapes();
    assert!(!shapes.is_empty(), "fixture has no shapes");
    for (name, shape) in shapes {
        let file = field(&shape, "file", &name);
        let block = field(&shape, "block", &name);
        let stable = field(&shape, "stable", &name);
        let content = field(&shape, "content", &name);
        let hash = field(&shape, "hash", &name);

        let parsed = match parse_memory(file) {
            Ok(parsed) => parsed,
            Err(error) => panic!("{name}: the Node-written file failed to parse: {error}"),
        };
        assert_eq!(parsed.content, content, "{name}: parsed body");
        assert_eq!(
            serialize_frontmatter(&parsed.frontmatter),
            block,
            "{name}: the frontmatter block re-serialises to the recorded bytes"
        );
        assert_eq!(
            serialize_memory(&parsed.frontmatter, &parsed.content),
            stable,
            "{name}: the re-written file matches the recorded bytes"
        );
        assert_eq!(compute_hash(&parsed.content), hash, "{name}: content hash");

        // The writer's own parity claim: from the same field values the Node
        // writer serialised, the Rust writer emits the same bytes.
        let frontmatter = MemoryFrontmatter::from_entries(shape_entries(&shape));
        assert_eq!(
            serialize_memory(&frontmatter, &parsed.content),
            stable,
            "{name}: the writer reproduces the recorded bytes from the recorded fields"
        );

        // Reading the recorded re-write is a fixed point of reading and
        // writing again.
        let again = match parse_memory(stable) {
            Ok(again) => again,
            Err(error) => panic!("{name}: the recorded re-write failed to parse: {error}"),
        };
        assert_eq!(
            serialize_memory(&again.frontmatter, &again.content),
            stable,
            "{name}: the re-write is a fixed point"
        );

        let fixed_point = file == stable;
        let expected_fixed_point = !NOT_A_FIXED_POINT.contains(&name.as_str());
        assert_eq!(
            fixed_point, expected_fixed_point,
            "{name}: byte stability of a read-then-write changed; update the lane's list if the fixture changed"
        );
    }
}

#[test]
fn every_recorded_refusal_keeps_its_message() {
    let fixture = fixture();
    let rejected = match fixture.get("rejected").and_then(JsonValue::as_array) {
        Some(rejected) => rejected,
        None => panic!("fixture has no rejected array"),
    };
    assert!(!rejected.is_empty(), "fixture has no refusals");
    for case in rejected {
        let name = field(case, "name", "refusal");
        let raw = field(case, "raw", name);
        let expected = field(case, "error", name);
        let error = match parse_memory(raw) {
            Ok(_) => panic!("{name}: expected a refusal for {raw:?}"),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), expected, "{name}: refusal message");
    }
}

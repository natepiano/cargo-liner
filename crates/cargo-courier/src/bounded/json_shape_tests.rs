use serde_json::Value;
use serde_json::json;

use super::json_shape;
use super::json_shape::JsonError;
use super::json_shape::ShapeLimits;

const LIMITS: ShapeLimits = ShapeLimits {
    bytes:  200,
    depth:  3,
    values: 8,
};

fn read(text: &str) -> Result<Value, JsonError> { json_shape::parse(text.as_bytes(), LIMITS) }

fn repeated_key(text: &str) -> String {
    let error = read(text).unwrap_err();
    assert!(matches!(error, JsonError::DuplicateKey(_)), "{error}");
    error.to_string()
}

#[test]
fn a_document_inside_the_limits_gives_its_value() {
    let text = r#" { "a" : [1, -2.5e3, "x,]}\"" ], "b": {"a": null}, "c": true } "#;
    assert_eq!(
        read(text).unwrap(),
        json!({"a": [1, -2.5e3, "x,]}\""], "b": {"a": null}, "c": true})
    );
}

#[test]
fn a_text_above_the_byte_limit_stops() {
    let text = |bytes: usize| format!("\"{}\"", "a".repeat(bytes - 2));
    assert!(read(&text(LIMITS.bytes)).is_ok());
    assert!(matches!(
        read(&text(LIMITS.bytes + 1)),
        Err(JsonError::TooLarge)
    ));
}

#[test]
fn a_text_above_the_depth_limit_stops() {
    assert!(read(r#"[{"a":[]}, [[]]]"#).is_ok());
    assert!(matches!(read(r#"[{"a":[[]]}]"#), Err(JsonError::TooDeep)));
    // The scan stops before the missing ends are an error.
    assert!(matches!(read("[[[["), Err(JsonError::TooDeep)));
}

#[test]
fn a_text_above_the_value_limit_stops() {
    assert!(read("[1,2,3,4,5,6,7]").is_ok());
    assert!(matches!(
        read("[1,2,3,4,5,6,7,8]"),
        Err(JsonError::TooManyValues)
    ));
    assert!(matches!(
        read(r#"{"a":[1,"b",true],"c":[null,{},[]],"d":0}"#),
        Err(JsonError::TooManyValues)
    ));
}

#[test]
fn keys_with_no_value_stop_above_the_value_limit() {
    let text = |keys: usize| {
        let keys: Vec<String> = (0..keys).map(|key| format!("\"{key}\"")).collect();
        format!("{{{}}}", keys.join(","))
    };
    assert!(matches!(
        read(&text(LIMITS.values)),
        Err(JsonError::Syntax(_))
    ));
    assert!(matches!(
        read(&text(LIMITS.values + 1)),
        Err(JsonError::TooManyValues)
    ));
}

#[test]
fn a_repeated_key_stops_at_each_level() {
    let message = "an object has the key `a` two times";
    assert_eq!(repeated_key(r#"{"a":1,"b":2,"a":3}"#), message);
    assert_eq!(repeated_key(r#"{"b":{"a":1,"a":1}}"#), message);
    assert_eq!(repeated_key(r#"[{"b":{"a":0,"a":""}}]"#), message);
    assert_eq!(repeated_key(r#"{"a":{"b":1},"a":1}"#), message);
    assert_eq!(repeated_key(r#"{"a":1,"\u0061":2}"#), message);
}

#[test]
fn a_key_can_occur_in_different_objects_and_as_a_value() {
    assert!(read(r#"{"a":{"a":"a"},"b":["a","a"]}"#).is_ok());
    assert!(read(r#"[{"a":1},{"a":1}]"#).is_ok());
}

#[test]
fn a_text_that_is_not_json_is_a_syntax_error() {
    for text in ["", "{", "\"a", "]", "{\"a\\", "{\"a\":1,}", "[1 2]", "nul"] {
        assert!(matches!(read(text), Err(JsonError::Syntax(_))), "{text}");
    }
}

//! What a page passed to `console`, as BiDi serializes it.

use std::io::Write;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

/// The most text one message's objects add to it, in bytes.
const CONTENTS_CAP: usize = 8_192;

/// One argument of a `console` call, or a value inside one.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(crate) enum LoggedValue {
    String {
        value: String,
    },
    /// A JSON number, or the name of one JSON cannot write (`NaN`, `-0`).
    Number {
        value: Value,
    },
    Boolean {
        value: bool,
    },
    Bigint {
        value: String,
    },
    Date {
        value: String,
    },
    Null,
    Undefined,
    /// A collection the driver cut off at its depth limit has no `value`.
    Array {
        #[serde(default)]
        value: Option<Vec<LoggedValue>>,
    },
    Set {
        #[serde(default)]
        value: Option<Vec<LoggedValue>>,
    },
    Object {
        #[serde(default)]
        value: Option<Vec<(LoggedKey, LoggedValue)>>,
    },
    Map {
        #[serde(default)]
        value: Option<Vec<(LoggedKey, LoggedValue)>>,
    },
    #[serde(other)]
    Other,
}

/// A property's name, or the value a `Map` is keyed by.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum LoggedKey {
    Name(String),
    Value(LoggedValue),
}

impl LoggedKey {
    /// A collection keying a `Map` is not written out: its text would be escaped
    /// again at each level of nesting, doubling every time.
    fn text(&self) -> String {
        match self {
            Self::Name(name) => name.clone(),
            Self::Value(
                LoggedValue::String { value }
                | LoggedValue::Bigint { value }
                | LoggedValue::Date { value },
            ) => value.clone(),
            Self::Value(LoggedValue::Number {
                value: Value::String(name),
            }) => name.clone(),
            Self::Value(LoggedValue::Number { value }) => value.to_string(),
            Self::Value(LoggedValue::Boolean { value }) => value.to_string(),
            Self::Value(LoggedValue::Null) => "null".to_owned(),
            Self::Value(LoggedValue::Undefined) => "undefined".to_owned(),
            Self::Value(
                LoggedValue::Array { .. }
                | LoggedValue::Set { .. }
                | LoggedValue::Object { .. }
                | LoggedValue::Map { .. }
                | LoggedValue::Other,
            ) => "…".to_owned(),
        }
    }
}

/// Written in the order the page gave, which a `serde_json::Map` keeps only
/// with its `preserve_order` feature.
impl Serialize for LoggedValue {
    fn serialize<Output: Serializer>(&self, output: Output) -> Result<Output::Ok, Output::Error> {
        match self {
            Self::String { value } | Self::Bigint { value } | Self::Date { value } => {
                output.serialize_str(value)
            }
            Self::Number { value } => value.serialize(output),
            Self::Boolean { value } => output.serialize_bool(*value),
            Self::Null => output.serialize_unit(),
            Self::Undefined => output.serialize_str("undefined"),
            Self::Array { value: Some(items) } | Self::Set { value: Some(items) } => {
                output.collect_seq(items)
            }
            Self::Object {
                value: Some(entries),
            }
            | Self::Map {
                value: Some(entries),
            } => output.collect_map(entries.iter().map(|(key, value)| (key.text(), value))),
            Self::Array { value: None }
            | Self::Set { value: None }
            | Self::Object { value: None }
            | Self::Map { value: None }
            | Self::Other => output.serialize_str("…"),
        }
    }
}

/// Takes the first `left` bytes and refuses the rest, so a value is written no
/// further than it will be kept.
struct Capped {
    kept: Vec<u8>,
    left: usize,
}

impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let taken = bytes.len().min(self.left);
        self.kept.extend(bytes.iter().take(taken));
        self.left = self.left.saturating_sub(taken);
        Ok(taken)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LoggedValue {
    /// Whether the driver's own text gives only this argument's size.
    const fn is_collection(&self) -> bool {
        matches!(
            self,
            Self::Array { .. } | Self::Set { .. } | Self::Object { .. } | Self::Map { .. }
        )
    }
}

/// `text` followed by the contents of every object among `args`, which the
/// driver's text gives as a size, such as `Object(2)`.
pub(crate) fn with_contents(mut text: String, args: &[LoggedValue]) -> String {
    let mut contents = Capped {
        kept: Vec::new(),
        left: CONTENTS_CAP,
    };
    for value in args.iter().filter(|value| value.is_collection()) {
        let written = serde_json::to_writer(&mut contents, value);
        text.push(' ');
        // The cap can fall inside a character, whose first bytes are dropped.
        for chunk in contents.kept.utf8_chunks() {
            text.push_str(chunk.valid());
        }
        contents.kept.clear();
        if let Err(error) = written {
            if !error.is_io() {
                tracing::warn!("a logged object could not be written: {error}");
            }
            text.push('…');
            break;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{CONTENTS_CAP, LoggedValue, with_contents};
    use serde_json::json;

    fn args(value: serde_json::Value) -> Vec<LoggedValue> {
        serde_json::from_value(value).expect("arguments as BiDi sends them")
    }

    #[test]
    fn contents_keep_the_page_order_and_name_what_json_cannot() {
        let logged = args(json!([
            { "type": "string", "value": "saved" },
            { "type": "object", "value": [
                ["zeta", { "type": "number", "value": "NaN" }],
                ["alpha", { "type": "undefined" }],
                ["at", { "type": "date", "value": "2026-01-02T03:04:05.000Z" }],
                ["callback", { "type": "function" }],
                ["deeper", { "type": "object" }],
            ] },
            { "type": "map", "value": [
                [{ "type": "number", "value": 7 }, { "type": "bigint", "value": "12" }],
                ["name", { "type": "null" }],
            ] },
            { "type": "map", "value": [
                [{ "type": "array", "value": [{ "type": "string", "value": "key" }] }, { "type": "boolean", "value": true }],
            ] },
            { "type": "node", "sharedId": "node-1" },
        ]));
        assert_eq!(
            with_contents("saved Object(5) Map(2) Map(1) [node]".to_owned(), &logged),
            concat!(
                "saved Object(5) Map(2) Map(1) [node] ",
                r#"{"zeta":"NaN","alpha":"undefined","at":"2026-01-02T03:04:05.000Z","callback":"…","deeper":"…"} "#,
                r#"{"7":"12","name":null} {"…":true}"#,
            )
        );
    }

    #[test]
    fn a_message_without_objects_keeps_the_drivers_text() {
        let logged = args(json!([{ "type": "string", "value": "plain" }]));
        assert_eq!(with_contents("plain".to_owned(), &logged), "plain");
    }

    #[test]
    fn a_cut_inside_a_character_keeps_whole_ones() {
        let logged = args(json!([
            { "type": "array", "value": [{ "type": "string", "value": "é".repeat(CONTENTS_CAP) }] },
        ]));
        let text = with_contents(String::new(), &logged);
        assert!(text.ends_with("é…"), "{:?}", text.chars().last());
        assert!(text.len() <= CONTENTS_CAP + " …".len());
    }

    #[test]
    fn a_huge_object_is_cut() {
        let long = "x".repeat(CONTENTS_CAP * 2);
        let logged = args(json!([
            { "type": "array", "value": [{ "type": "string", "value": long }] },
            { "type": "array", "value": [] },
        ]));
        let text = with_contents("Array(1) Array(0)".to_owned(), &logged);
        assert!(text.ends_with('…'));
        assert_eq!(
            text.chars().count(),
            "Array(1) Array(0) ".len() + CONTENTS_CAP + 1
        );
    }
}

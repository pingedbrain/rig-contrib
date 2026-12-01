//! Reads fields of the JSON that the browser sends back.

use serde_json::Value;

static NULL: Value = Value::Null;

/// The field `key` of `value`, or null when there is none. Reading a missing
/// field gives null rather than an error, as with `serde_json`'s indexing.
pub(crate) fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL)
}

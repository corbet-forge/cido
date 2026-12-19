//! The signed deployment set the publisher serves (`channels/stable.json`, `releases/<hex>.json`): a JSON file whose
//! `payload` is base64 of a JSON document `{deploymentSetId, deploymentSet: {hosts: {<host>: ...}}}`. Reads what the shell jobs
//! read with jq: the set's id and every store target it names.

use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use serde_json::Value;

/// A failure with the exit status jq would have given (2: the input cannot be read or parsed, 5: the filter fails).
#[derive(Debug)]
pub struct SetError {
    pub code: i32,
    pub msg: String,
}

fn input_error(path: &str, e: impl std::fmt::Display) -> SetError {
    SetError {
        code: 2,
        msg: format!("jq: error: {path}: {e}"),
    }
}

fn filter_error(msg: impl Into<String>) -> SetError {
    SetError {
        code: 5,
        msg: format!("jq: error: {}", msg.into()),
    }
}

/// `.payload | @base64d | fromjson` of the file.
fn payload(path: &str) -> Result<Value, SetError> {
    let raw = std::fs::read(path).map_err(|e| input_error(path, e))?;
    let doc: Value = serde_json::from_slice(&raw).map_err(|e| input_error(path, e))?;
    let text = match doc.get("payload") {
        Some(Value::String(s)) => s,
        _ => {
            return Err(filter_error(
                "the payload is not a string and cannot be base64-decoded",
            ))
        }
    };
    let engine = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let bytes = engine
        .decode(text.trim_end_matches('='))
        .map_err(|_| filter_error("the payload is not valid base64 data"))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| filter_error(format!("the payload is not JSON: {e}")))
}

/// `jq -r .deploymentSetId`: a string as it is, a missing id as `null`, anything else as JSON.
pub fn set_id(path: &str) -> Result<String, SetError> {
    let p = payload(path)?;
    let id = match &p {
        Value::Object(o) => o.get("deploymentSetId").cloned().unwrap_or(Value::Null),
        Value::Null => Value::Null,
        _ => {
            return Err(filter_error(
                "cannot index the payload with \"deploymentSetId\"",
            ))
        }
    };
    Ok(match id {
        Value::String(s) => s,
        Value::Object(_) | Value::Array(_) => serde_json::to_string_pretty(&id).unwrap_or_default(),
        other => other.to_string(),
    })
}

fn collect(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(t)) = o.get("target") {
                if t.starts_with("/nix/store/") {
                    out.push(t.clone());
                }
            }
            o.values().for_each(|x| collect(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
        _ => {}
    }
}

/// Every store target a signed set names, wherever it sits (planes, boot roles), sorted and without repeats. `hosts_json` is a
/// JSON array of host names that limits it (`[]` = all hosts).
pub fn set_targets(path: &str, hosts_json: &str) -> Result<Vec<String>, SetError> {
    let hosts: Value = serde_json::from_str(hosts_json).map_err(|e| SetError {
        code: 2,
        msg: format!("jq: Invalid JSON text passed to --argjson: {e}"),
    })?;
    let Value::Array(hosts) = hosts else {
        return Err(filter_error("the host limit is not an array"));
    };
    let p = payload(path)?;
    let entries: Vec<(Value, &Value)> = match p.get("deploymentSet").and_then(|s| s.get("hosts")) {
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, v)| (Value::String(k.clone()), v))
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (Value::from(i), v))
            .collect(),
        _ => return Err(filter_error("null (null) has no keys")),
    };
    let mut out = Vec::new();
    for (key, value) in entries {
        if hosts.is_empty() || hosts.contains(&key) {
            collect(value, &mut out);
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

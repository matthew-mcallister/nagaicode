use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde::ser::SerializeMap;
use serde_json::{Map, Value};

pub(crate) fn value_into_object(value: Value) -> Option<Map<String, Value>> {
    if let Value::Object(map) = value {
        Some(map)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Error {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl<E> From<E> for Error
    where E: std::error::Error
{
    fn from(value: E) -> Self {
        Self {
            code: -1,
            message: value.to_string(),
            data: None,
        }
    }
}

impl Error {
    pub fn invalid_params(message: impl Into<String>) -> Error {
        Error {
            code: -32602,
            message: message.into(),
            data: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ErrorStd(pub Error);

impl std::fmt::Display for ErrorStd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "code {}: {}", self.0.code, self.0.message)
    }
}

impl std::error::Error for ErrorStd {}

pub type RequestId = Value;

pub(crate) const PROTOCOL_VERSION: &str = "2026-07-28";

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct Request {
    pub method: Cow<'static, str>,
    #[serde(default)]
    pub params: Map<String, Value>,
    #[serde(default)]
    pub id: Option<RequestId>,
}

impl Serialize for Request {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        assert!(
            !self.params.contains_key("_meta"),
            "request params already contain '_meta'",
        );
        let mut map = serializer.serialize_map(Some(4))?;
        map.serialize_entry("jsonrpc", "2.0")?;
        map.serialize_entry("method", &self.method)?;
        map.serialize_entry("params", &RequestParams { params: &self.params })?;
        if let Some(id) = &self.id {
            map.serialize_entry("id", id)?;
        }
        map.end()
    }
}

struct RequestParams<'a> {
    params: &'a Map<String, Value>,
}

impl Serialize for RequestParams<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.params.len() + 1))?;
        for (key, value) in self.params {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry("_meta", &ClientMeta)?;
        map.end()
    }
}

pub(crate) struct ClientMeta;

impl Serialize for ClientMeta {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let capabilities: &[Value] = &[];
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("io.modelcontextprotocol/protocolVersion", PROTOCOL_VERSION)?;
        map.serialize_entry("io.modelcontextprotocol/clientInfo", &ClientInfo)?;
        map.serialize_entry("io.modelcontextprotocol/clientCapabilities", capabilities)?;
        map.end()
    }
}

pub(crate) struct ClientInfo;

impl Serialize for ClientInfo {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("name", "nagai")?;
        map.serialize_entry("version", crate::version!())?;
        map.end()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ResponseBody {
    #[serde(rename = "result")]
    Result(Value),
    #[serde(rename = "error")]
    Error(Error),
}

impl From<Error> for ResponseBody {
    fn from(value: Error) -> Self {
        Self::Error(value)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct Response {
    #[serde(flatten)]
    pub body: ResponseBody,
    #[serde(default)]
    pub id: Option<RequestId>,
}

impl Serialize for Response {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("jsonrpc", "2.0")?;
        match &self.body {
            ResponseBody::Result(result) => map.serialize_entry("result", result)?,
            ResponseBody::Error(error) => map.serialize_entry("error", error)?,
        }
        if let Some(id) = &self.id {
            map.serialize_entry("id", id)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn test_serialize() {
        let request = Request {
            method: "tools/list".into(),
            params: value_into_object(json!({"one": 2, "red": "blue"})).unwrap(),
            id: Some(1.into()),
        };
        let expected = json!({
            "jsonrpc": "2.0",
            "method": "tools/list",
            "params": {
                "one": 2,
                "red": "blue",
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": {
                        "name":"nagai",
                        "version":"0.1.0",
                    },
                    "io.modelcontextprotocol/clientCapabilities": [],
                },
            },
            "id": 1,
        });
        assert_eq!(serde_json::to_value(&request).unwrap(), expected);
    }
}

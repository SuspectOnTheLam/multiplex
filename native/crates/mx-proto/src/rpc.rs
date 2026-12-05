//! JSON-RPC 2.0 envelopes and newline-delimited framing (§1).
//!
//! One JSON object per line, UTF-8, no embedded newlines. Requests carry an
//! `id` (number or string); notifications have none.

use std::fmt;

use serde::de::{self, DeserializeOwned, Deserializer};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{ErrorData, ErrorReason};

/// Standard and application JSON-RPC error codes.
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// Application errors; `data.reason` carries an [`crate::ErrorReason`].
    pub const APPLICATION: i64 = -32000;
}

/// The method of a cancel notification (`$/cancelRequest {id}`).
pub const CANCEL_REQUEST: &str = "$/cancelRequest";

/// Default upper bound of a single frame accepted by [`FrameDecoder`].
pub const DEFAULT_MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Version marker

/// The `"jsonrpc": "2.0"` marker. Deserialization rejects any other value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Version;

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("2.0")
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        if s == "2.0" {
            Ok(Version)
        } else {
            Err(de::Error::custom(format!(
                "unsupported jsonrpc version {s:?}"
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// Id

/// A request id: a number or a string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Number(i64),
    String(String),
}

impl From<i64> for Id {
    fn from(n: i64) -> Self {
        Id::Number(n)
    }
}
impl From<i32> for Id {
    fn from(n: i32) -> Self {
        Id::Number(n as i64)
    }
}
impl From<u32> for Id {
    fn from(n: u32) -> Self {
        Id::Number(n as i64)
    }
}
impl From<&str> for Id {
    fn from(s: &str) -> Self {
        Id::String(s.to_owned())
    }
}
impl From<String> for Id {
    fn from(s: String) -> Self {
        Id::String(s)
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Id::Number(n) => write!(f, "{n}"),
            Id::String(s) => write!(f, "{s:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Empty params/results

/// `{}`: the params of parameterless methods and the result of methods that
/// return nothing. Deserializes from any object (extra fields ignored).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

// ---------------------------------------------------------------------------
// Typed method descriptors

/// A request/response method: name plus params and result types.
pub trait RpcMethod {
    const NAME: &'static str;
    type Params: Serialize + DeserializeOwned;
    type Result: Serialize + DeserializeOwned;
}

/// A notification method: name plus params type.
pub trait RpcNotification {
    const NAME: &'static str;
    type Params: Serialize + DeserializeOwned;
}

/// Declares a zero-sized method marker implementing [`RpcMethod`].
macro_rules! rpc_method {
    ($(#[$meta:meta])* $ty:ident, $name:expr, $params:ty, $result:ty) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy)]
        pub struct $ty;
        impl $crate::rpc::RpcMethod for $ty {
            const NAME: &'static str = $name;
            type Params = $params;
            type Result = $result;
        }
    };
}
pub(crate) use rpc_method;

/// Declares a zero-sized notification marker implementing [`RpcNotification`].
macro_rules! rpc_notification {
    ($(#[$meta:meta])* $ty:ident, $name:expr, $params:ty) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy)]
        pub struct $ty;
        impl $crate::rpc::RpcNotification for $ty {
            const NAME: &'static str = $name;
            type Params = $params;
        }
    };
}
pub(crate) use rpc_notification;

/// Params of `$/cancelRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelRequestParams {
    pub id: Id,
}

rpc_notification!(
    /// `$/cancelRequest {id}`: the sender no longer needs the answer to request `id`.
    CancelRequest,
    CANCEL_REQUEST,
    CancelRequestParams
);

fn params_value(params: Option<&Value>) -> Value {
    match params {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v) => v.clone(),
    }
}

// ---------------------------------------------------------------------------
// Request

/// A JSON-RPC request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: Version,
    pub id: Id,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Request {
    pub fn new(
        id: impl Into<Id>,
        method: impl Into<String>,
        params: impl Serialize,
    ) -> Result<Self, serde_json::Error> {
        Ok(Request {
            jsonrpc: Version,
            id: id.into(),
            method: method.into(),
            params: Some(serde_json::to_value(params)?),
        })
    }

    /// Builds a request for a typed method.
    pub fn of<M: RpcMethod>(
        id: impl Into<Id>,
        params: &M::Params,
    ) -> Result<Self, serde_json::Error> {
        Request::new(id, M::NAME, params)
    }

    /// Decodes the params. Missing or `null` params decode as `{}`. A failure
    /// becomes an `invalid params` (-32602) error object.
    pub fn parse_params<T: DeserializeOwned>(&self) -> Result<T, ErrorObject> {
        serde_json::from_value(params_value(self.params.as_ref()))
            .map_err(|e| ErrorObject::invalid_params(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Notification

/// A JSON-RPC notification (no `id`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub jsonrpc: Version,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    pub fn new(
        method: impl Into<String>,
        params: impl Serialize,
    ) -> Result<Self, serde_json::Error> {
        Ok(Notification {
            jsonrpc: Version,
            method: method.into(),
            params: Some(serde_json::to_value(params)?),
        })
    }

    /// Builds a notification for a typed notification method.
    pub fn of<N: RpcNotification>(params: &N::Params) -> Result<Self, serde_json::Error> {
        Notification::new(N::NAME, params)
    }

    /// Decodes the params. Missing or `null` params decode as `{}`.
    pub fn parse_params<T: DeserializeOwned>(&self) -> Result<T, ErrorObject> {
        serde_json::from_value(params_value(self.params.as_ref()))
            .map_err(|e| ErrorObject::invalid_params(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Errors

/// A JSON-RPC error object: `{code, message, data?}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{message} ({code})")]
pub struct ErrorObject {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ErrorObject {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        ErrorObject {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(codes::PARSE_ERROR, message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_REQUEST, message)
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            codes::METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_PARAMS, message)
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(codes::INTERNAL_ERROR, message)
    }

    /// An application error (-32000) with `data: {reason}`.
    pub fn app(reason: ErrorReason, message: impl Into<String>) -> Self {
        Self::app_data(ErrorData::new(reason), message)
    }

    /// An application error (-32000) with a full `data` object.
    pub fn app_data(data: ErrorData, message: impl Into<String>) -> Self {
        ErrorObject {
            code: codes::APPLICATION,
            message: message.into(),
            data: Some(serde_json::to_value(data).expect("ErrorData always serializes")),
        }
    }

    /// The typed `data.reason`, if any (and known).
    pub fn reason(&self) -> Option<ErrorReason> {
        self.data.as_ref()?.get("reason")?.as_str()?.parse().ok()
    }

    /// Decodes `data` as [`ErrorData`].
    pub fn error_data(&self) -> Option<ErrorData> {
        serde_json::from_value(self.data.clone()?).ok()
    }

    pub fn is_reason(&self, reason: ErrorReason) -> bool {
        self.reason() == Some(reason)
    }
}

// ---------------------------------------------------------------------------
// Response

/// A JSON-RPC response: either `result` or `error`.
///
/// `id` is `None` only for errors about a request whose id could not be read
/// (it serializes as `"id": null`).
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub id: Option<Id>,
    pub outcome: Result<Value, ErrorObject>,
}

/// Why a response could not be turned into a typed result.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("remote error: {0}")]
    Rpc(ErrorObject),
    #[error("could not decode result: {0}")]
    Decode(#[from] serde_json::Error),
}

impl CallError {
    /// The typed reason of a remote application error.
    pub fn reason(&self) -> Option<ErrorReason> {
        match self {
            CallError::Rpc(e) => e.reason(),
            CallError::Decode(_) => None,
        }
    }
}

impl Response {
    pub fn ok(id: Id, result: impl Serialize) -> Result<Self, serde_json::Error> {
        Ok(Response {
            id: Some(id),
            outcome: Ok(serde_json::to_value(result)?),
        })
    }

    pub fn err(id: Option<Id>, error: ErrorObject) -> Self {
        Response {
            id,
            outcome: Err(error),
        }
    }

    /// Decodes a successful result as `T`, or returns the remote error.
    pub fn into_result<T: DeserializeOwned>(self) -> Result<T, CallError> {
        match self.outcome {
            Ok(v) => Ok(serde_json::from_value(v)?),
            Err(e) => Err(CallError::Rpc(e)),
        }
    }
}

impl Serialize for Response {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(3))?;
        m.serialize_entry("jsonrpc", &Version)?;
        m.serialize_entry("id", &self.id)?;
        match &self.outcome {
            Ok(v) => m.serialize_entry("result", v)?,
            Err(e) => m.serialize_entry("error", e)?,
        }
        m.end()
    }
}

fn deserialize_present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    // A present `"result": null` is `Some(Null)`, unlike a missing field.
    Value::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct RawResponse {
    jsonrpc: Version,
    #[serde(default)]
    id: Option<Id>,
    #[serde(default, deserialize_with = "deserialize_present")]
    result: Option<Value>,
    #[serde(default)]
    error: Option<ErrorObject>,
}

impl<'de> Deserialize<'de> for Response {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = RawResponse::deserialize(d)?;
        let _ = raw.jsonrpc;
        let outcome = match (raw.result, raw.error) {
            (Some(r), None) => Ok(r),
            (None, Some(e)) => Err(e),
            (Some(_), Some(_)) => {
                return Err(de::Error::custom("response has both result and error"));
            }
            (None, None) => return Err(de::Error::custom("response has neither result nor error")),
        };
        Ok(Response {
            id: raw.id,
            outcome,
        })
    }
}

// ---------------------------------------------------------------------------
// Message (any frame)

/// Any JSON-RPC frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Request(Request),
    Notification(Notification),
    Response(Response),
}

impl From<Request> for Message {
    fn from(r: Request) -> Self {
        Message::Request(r)
    }
}
impl From<Notification> for Message {
    fn from(n: Notification) -> Self {
        Message::Notification(n)
    }
}
impl From<Response> for Message {
    fn from(r: Response) -> Self {
        Message::Response(r)
    }
}

impl Message {
    /// Classifies and decodes an already-parsed JSON value.
    pub fn from_value(value: Value) -> Result<Message, FrameError> {
        let Value::Object(obj) = &value else {
            return Err(FrameError::Invalid {
                id: None,
                reason: "frame is not a JSON object".into(),
            });
        };
        let id = obj.get("id").and_then(|v| Id::deserialize(v).ok());
        let invalid = |reason: String| FrameError::Invalid {
            id: id.clone(),
            reason,
        };
        match obj.get("jsonrpc") {
            Some(Value::String(s)) if s == "2.0" => {}
            _ => {
                return Err(invalid(
                    "missing or unsupported \"jsonrpc\" (want \"2.0\")".into(),
                ));
            }
        }
        let msg = if obj.contains_key("method") {
            if obj.contains_key("id") {
                Message::Request(serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?)
            } else {
                Message::Notification(
                    serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?,
                )
            }
        } else if obj.contains_key("result") || obj.contains_key("error") {
            Message::Response(serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?)
        } else {
            return Err(invalid(
                "frame is neither a request, a notification nor a response".into(),
            ));
        };
        Ok(msg)
    }

    pub fn method(&self) -> Option<&str> {
        match self {
            Message::Request(r) => Some(&r.method),
            Message::Notification(n) => Some(&n.method),
            Message::Response(_) => None,
        }
    }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Message::Request(r) => r.serialize(s),
            Message::Notification(n) => n.serialize(s),
            Message::Response(r) => r.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Message::from_value(v).map_err(de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// Framing

/// A frame that could not be decoded.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// Not valid JSON (or not UTF-8).
    #[error("parse error: {0}")]
    Parse(#[from] serde_json::Error),
    /// Valid JSON but not a valid JSON-RPC 2.0 message. `id` is set when the
    /// frame carried a readable id, so the receiver can answer it.
    #[error("invalid message: {reason}")]
    Invalid { id: Option<Id>, reason: String },
    /// The frame exceeded the decoder's size limit and was discarded.
    #[error("frame exceeds {limit} bytes")]
    TooLong { limit: usize },
}

impl FrameError {
    /// The id to answer with, if known.
    pub fn id(&self) -> Option<&Id> {
        match self {
            FrameError::Invalid { id, .. } => id.as_ref(),
            _ => None,
        }
    }

    /// The error object to send back (-32700 or -32600).
    pub fn to_error_object(&self) -> ErrorObject {
        match self {
            FrameError::Parse(e) => ErrorObject::parse_error(e.to_string()),
            FrameError::Invalid { reason, .. } => ErrorObject::invalid_request(reason.clone()),
            FrameError::TooLong { .. } => ErrorObject::invalid_request(self.to_string()),
        }
    }

    /// The error response to send back.
    pub fn to_response(&self) -> Response {
        Response::err(self.id().cloned(), self.to_error_object())
    }
}

/// Serializes `msg` as one frame: compact JSON followed by `\n`.
///
/// Compact JSON never contains a raw newline (newlines inside strings are
/// escaped), so the frame is always exactly one line.
pub fn encode_frame<T: Serialize + ?Sized>(msg: &T) -> Result<Vec<u8>, serde_json::Error> {
    let mut out = serde_json::to_vec(msg)?;
    out.push(b'\n');
    Ok(out)
}

/// Like [`encode_frame`], as a `String`.
pub fn encode_frame_string<T: Serialize + ?Sized>(msg: &T) -> Result<String, serde_json::Error> {
    let mut out = serde_json::to_string(msg)?;
    out.push('\n');
    Ok(out)
}

#[derive(Serialize)]
struct OutRequest<'a, P: ?Sized> {
    jsonrpc: Version,
    id: &'a Id,
    method: &'a str,
    params: &'a P,
}

#[derive(Serialize)]
struct OutNotification<'a, P: ?Sized> {
    jsonrpc: Version,
    method: &'a str,
    params: &'a P,
}

#[derive(Serialize)]
struct OutResult<'a, R: ?Sized> {
    jsonrpc: Version,
    id: &'a Id,
    result: &'a R,
}

/// Encodes a request frame straight from typed params (no `Value`
/// intermediate; fields keep their declared order).
pub fn encode_request<P: Serialize + ?Sized>(
    id: &Id,
    method: &str,
    params: &P,
) -> Result<Vec<u8>, serde_json::Error> {
    encode_frame(&OutRequest {
        jsonrpc: Version,
        id,
        method,
        params,
    })
}

/// Encodes a typed request frame for method `M`.
pub fn encode_typed_request<M: RpcMethod>(
    id: &Id,
    params: &M::Params,
) -> Result<Vec<u8>, serde_json::Error> {
    encode_request(id, M::NAME, params)
}

/// Encodes a notification frame straight from typed params.
pub fn encode_notification<P: Serialize + ?Sized>(
    method: &str,
    params: &P,
) -> Result<Vec<u8>, serde_json::Error> {
    encode_frame(&OutNotification {
        jsonrpc: Version,
        method,
        params,
    })
}

/// Encodes a typed notification frame for `N`.
pub fn encode_typed_notification<N: RpcNotification>(
    params: &N::Params,
) -> Result<Vec<u8>, serde_json::Error> {
    encode_notification(N::NAME, params)
}

/// Encodes a success response frame straight from a typed result.
pub fn encode_result<R: Serialize + ?Sized>(
    id: &Id,
    result: &R,
) -> Result<Vec<u8>, serde_json::Error> {
    encode_frame(&OutResult {
        jsonrpc: Version,
        id,
        result,
    })
}

/// Encodes an error response frame.
pub fn encode_error(id: Option<&Id>, error: &ErrorObject) -> Result<Vec<u8>, serde_json::Error> {
    encode_frame(&Response {
        id: id.cloned(),
        outcome: Err(error.clone()),
    })
}

/// Decodes one frame (a line, with or without its trailing `\n`/`\r\n`).
pub fn decode_frame(line: &[u8]) -> Result<Message, FrameError> {
    let line = trim_line_end(line);
    let value: Value = serde_json::from_slice(line)?;
    Message::from_value(value)
}

/// Decodes one line into any deserializable type (for the non-RPC bootstrap
/// lines of the sidecar protocol, for example).
pub fn decode_line<T: DeserializeOwned>(line: &[u8]) -> Result<T, serde_json::Error> {
    serde_json::from_slice(trim_line_end(line))
}

fn trim_line_end(mut line: &[u8]) -> &[u8] {
    while let [rest @ .., b'\n' | b'\r'] = line {
        line = rest;
    }
    line
}

/// Splits a byte stream into newline-delimited frames.
///
/// Feed it whatever the transport delivered with [`push`](Self::push), then
/// drain complete frames with [`next_line`](Self::next_line) or
/// [`next_message`](Self::next_message). Blank lines are skipped. A line longer
/// than the limit yields one [`FrameError::TooLong`] and is discarded up to its
/// terminating newline.
#[derive(Debug)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    /// Start of the unconsumed bytes in `buf`.
    pos: usize,
    /// Bytes in `buf[pos..]` already scanned for a newline.
    scanned: usize,
    max_frame: usize,
    discarding: bool,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::with_max_frame(DEFAULT_MAX_FRAME_BYTES)
    }

    pub fn with_max_frame(max_frame: usize) -> Self {
        FrameDecoder {
            buf: Vec::new(),
            pos: 0,
            scanned: 0,
            max_frame,
            discarding: false,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if self.pos > 0 && self.pos * 2 >= self.buf.len() {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes buffered but not yet returned as a frame.
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// The next complete line, without its line terminator.
    pub fn next_line(&mut self) -> Option<Result<Vec<u8>, FrameError>> {
        loop {
            let pending = &self.buf[self.pos..];
            match pending[self.scanned..].iter().position(|&b| b == b'\n') {
                Some(off) => {
                    let end = self.pos + self.scanned + off;
                    let line_start = self.pos;
                    self.pos = end + 1;
                    self.scanned = 0;
                    if self.discarding {
                        self.discarding = false;
                        continue;
                    }
                    let line = trim_line_end(&self.buf[line_start..end]);
                    if line.len() > self.max_frame {
                        return Some(Err(FrameError::TooLong {
                            limit: self.max_frame,
                        }));
                    }
                    if line.iter().all(u8::is_ascii_whitespace) {
                        continue;
                    }
                    return Some(Ok(line.to_vec()));
                }
                None => {
                    self.scanned = pending.len();
                    if self.discarding {
                        self.buf.clear();
                        self.pos = 0;
                        self.scanned = 0;
                        return None;
                    }
                    if pending.len() > self.max_frame {
                        self.discarding = true;
                        self.buf.clear();
                        self.pos = 0;
                        self.scanned = 0;
                        return Some(Err(FrameError::TooLong {
                            limit: self.max_frame,
                        }));
                    }
                    return None;
                }
            }
        }
    }

    /// The next complete frame, decoded as a JSON-RPC message.
    pub fn next_message(&mut self) -> Option<Result<Message, FrameError>> {
        Some(self.next_line()?.and_then(|line| decode_frame(&line)))
    }

    /// At end of stream: the unterminated last line, if it has content.
    pub fn finish(&mut self) -> Option<Result<Vec<u8>, FrameError>> {
        if self.discarding {
            self.discarding = false;
            self.buf.clear();
            self.pos = 0;
            self.scanned = 0;
            return None;
        }
        let rest = trim_line_end(&self.buf[self.pos..]).to_vec();
        self.buf.clear();
        self.pos = 0;
        self.scanned = 0;
        if rest.iter().all(u8::is_ascii_whitespace) {
            None
        } else if rest.len() > self.max_frame {
            Some(Err(FrameError::TooLong {
                limit: self.max_frame,
            }))
        } else {
            Some(Ok(rest))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn id_number_and_string() {
        assert_eq!(serde_json::to_string(&Id::Number(7)).unwrap(), "7");
        assert_eq!(serde_json::to_string(&Id::from("a")).unwrap(), "\"a\"");
        assert_eq!(serde_json::from_str::<Id>("42").unwrap(), Id::Number(42));
        assert_eq!(
            serde_json::from_str::<Id>("\"x-1\"").unwrap(),
            Id::from("x-1")
        );
        assert!(serde_json::from_str::<Id>("true").is_err());
        assert_eq!(Id::from(3u32).to_string(), "3");
        assert_eq!(Id::from("q").to_string(), "\"q\"");
    }

    #[test]
    fn version_rejects_others() {
        assert!(serde_json::from_str::<Version>("\"2.0\"").is_ok());
        assert!(serde_json::from_str::<Version>("\"1.0\"").is_err());
        assert!(serde_json::from_str::<Version>("2").is_err());
    }

    #[test]
    fn request_round_trip_and_params() {
        let line = br#"{"jsonrpc":"2.0","id":"abc","method":"repo.add","params":{"path":"/x"}}"#;
        let Message::Request(req) = decode_frame(line).unwrap() else {
            panic!()
        };
        assert_eq!(req.id, Id::from("abc"));
        assert_eq!(req.method, "repo.add");
        #[derive(Deserialize)]
        struct P {
            path: String,
        }
        assert_eq!(req.parse_params::<P>().unwrap().path, "/x");
        let err = req.parse_params::<CancelRequestParams>().unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        let encoded = encode_frame(&req).unwrap();
        assert_eq!(encoded.last(), Some(&b'\n'));
        assert_eq!(decode_frame(&encoded).unwrap(), Message::Request(req));
    }

    #[test]
    fn request_without_params_parses_as_empty() {
        let Message::Request(req) =
            decode_frame(br#"{"jsonrpc":"2.0","id":1,"method":"state.get"}"#).unwrap()
        else {
            panic!()
        };
        assert_eq!(req.params, None);
        assert_eq!(req.parse_params::<Empty>().unwrap(), Empty {});
        let s = serde_json::to_string(&req).unwrap();
        assert_eq!(s, r#"{"jsonrpc":"2.0","id":1,"method":"state.get"}"#);
    }

    #[test]
    fn notification_classified() {
        let m = decode_frame(br#"{"jsonrpc":"2.0","method":"event","params":{"topic":"state"}}"#)
            .unwrap();
        assert!(matches!(m, Message::Notification(ref n) if n.method == "event"));
        assert_eq!(m.method(), Some("event"));
    }

    #[test]
    fn response_ok_err_and_null_result() {
        let ok = decode_frame(br#"{"jsonrpc":"2.0","id":1,"result":{}}"#).unwrap();
        let Message::Response(r) = ok else { panic!() };
        assert_eq!(r.outcome, Ok(json!({})));
        assert_eq!(r.clone().into_result::<Empty>().unwrap(), Empty {});

        let null = decode_frame(br#"{"jsonrpc":"2.0","id":2,"result":null}"#).unwrap();
        let Message::Response(r) = null else { panic!() };
        assert_eq!(r.outcome, Ok(Value::Null));
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"jsonrpc":"2.0","id":2,"result":null}"#
        );

        let err = br#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"nope","data":{"reason":"NOT_FOUND"}}}"#;
        let Message::Response(r) = decode_frame(err).unwrap() else {
            panic!()
        };
        let e = r.clone().into_result::<Empty>().unwrap_err();
        assert_eq!(e.reason(), Some(ErrorReason::NotFound));
        assert_eq!(serde_json::to_vec(&r).unwrap(), err.to_vec());

        // id null for errors about unreadable requests
        let r = Response::err(None, ErrorObject::parse_error("bad"));
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"bad"}})
        );
        let back: Response = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(back, r);

        assert!(serde_json::from_str::<Response>(r#"{"jsonrpc":"2.0","id":1}"#).is_err());
        assert!(
            serde_json::from_str::<Response>(
                r#"{"jsonrpc":"2.0","id":1,"result":1,"error":{"code":1,"message":"x"}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn invalid_frames() {
        let e = decode_frame(b"{not json").unwrap_err();
        assert!(matches!(e, FrameError::Parse(_)));
        assert_eq!(e.to_error_object().code, codes::PARSE_ERROR);
        assert_eq!(e.to_response().id, None);

        let e = decode_frame(br#"{"jsonrpc":"1.0","id":9,"method":"x"}"#).unwrap_err();
        assert_eq!(e.id(), Some(&Id::Number(9)));
        assert_eq!(e.to_error_object().code, codes::INVALID_REQUEST);

        let e = decode_frame(br#"{"jsonrpc":"2.0","id":"k"}"#).unwrap_err();
        assert_eq!(e.id(), Some(&Id::from("k")));

        assert!(decode_frame(b"[1,2]").is_err());
        assert!(decode_frame(br#"{"jsonrpc":"2.0","id":1,"method":5}"#).is_err());
    }

    #[test]
    fn error_object_helpers() {
        let e = ErrorObject::app(ErrorReason::GitBusy, "rebase in progress");
        assert_eq!(e.code, codes::APPLICATION);
        assert!(e.is_reason(ErrorReason::GitBusy));
        assert_eq!(e.error_data().unwrap().reason, ErrorReason::GitBusy);
        assert_eq!(
            ErrorObject::method_not_found("x.y").code,
            codes::METHOD_NOT_FOUND
        );
        assert_eq!(ErrorObject::internal_error("x").reason(), None);
        let unknown = ErrorObject {
            code: -32000,
            message: "m".into(),
            data: Some(json!({"reason": "FUTURE_REASON"})),
        };
        assert_eq!(unknown.reason(), None);
    }

    #[test]
    fn encode_never_embeds_newlines() {
        let n = Notification::new("x", json!({"text": "a\nb\r\nc"})).unwrap();
        let bytes = encode_frame(&n).unwrap();
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(decode_frame(&bytes).unwrap(), Message::Notification(n));
        let s = encode_frame_string(&Empty {}).unwrap();
        assert_eq!(s, "{}\n");
    }

    #[test]
    fn decoder_handles_partial_and_batched_input() {
        let mut d = FrameDecoder::new();
        d.push(br#"{"jsonrpc":"2.0","id":1,"res"#);
        assert!(d.next_message().is_none());
        d.push(b"ult\":{}}\r\n\n  \n{\"jsonrpc\":\"2.0\",\"method\":\"a\"}\n{\"jsonrpc\":\"2.0\",\"method\":\"b\"}");
        assert!(matches!(d.next_message(), Some(Ok(Message::Response(_)))));
        assert_eq!(d.next_message().unwrap().unwrap().method(), Some("a"));
        assert!(d.next_message().is_none());
        assert!(d.buffered() > 0);
        let last = d.finish().unwrap().unwrap();
        assert_eq!(decode_frame(&last).unwrap().method(), Some("b"));
        assert!(d.finish().is_none());
    }

    #[test]
    fn decoder_many_small_pushes() {
        let mut d = FrameDecoder::new();
        let mut out = Vec::new();
        let stream: Vec<u8> = (0..50)
            .flat_map(|i| encode_frame(&Request::new(i as i64, "m", Empty {}).unwrap()).unwrap())
            .collect();
        for chunk in stream.chunks(7) {
            d.push(chunk);
            while let Some(m) = d.next_message() {
                out.push(m.unwrap());
            }
        }
        assert_eq!(out.len(), 50);
        for (i, m) in out.iter().enumerate() {
            let Message::Request(r) = m else { panic!() };
            assert_eq!(r.id, Id::Number(i as i64));
        }
    }

    #[test]
    fn decoder_discards_oversized_frames() {
        let mut d = FrameDecoder::with_max_frame(16);
        d.push(b"0123456789abcdefXYZ");
        assert!(matches!(
            d.next_line(),
            Some(Err(FrameError::TooLong { limit: 16 }))
        ));
        d.push(b"more garbage");
        assert!(d.next_line().is_none());
        d.push(b"tail\n{}\n");
        assert_eq!(d.next_line().unwrap().unwrap(), b"{}".to_vec());
        assert!(d.next_line().is_none());

        // oversized but complete in one push
        let mut d = FrameDecoder::with_max_frame(4);
        d.push(b"123456\nok\n");
        assert!(matches!(
            d.next_line(),
            Some(Err(FrameError::TooLong { .. }))
        ));
        assert_eq!(d.next_line().unwrap().unwrap(), b"ok".to_vec());
    }

    #[test]
    fn typed_method_helpers() {
        let r =
            Request::of::<CancelRequestMethodForTest>(5i64, &CancelRequestParams { id: 4.into() })
                .unwrap();
        assert_eq!(r.method, "test.cancel");
        let n = Notification::of::<CancelRequest>(&CancelRequestParams { id: "x".into() }).unwrap();
        assert_eq!(
            serde_json::to_value(&n).unwrap(),
            json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":"x"}})
        );
    }

    rpc_method!(
        CancelRequestMethodForTest,
        "test.cancel",
        CancelRequestParams,
        Empty
    );
}

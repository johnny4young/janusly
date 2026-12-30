use axum::body::Body;
use axum::http::header::{self, HeaderValue};
use axum::http::{Response, StatusCode};
use janusly_core::headers::X_REQUEST_ID;
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Map, Value};

#[derive(Clone)]
pub struct OpResult {
    pub status: StatusCode,
    pub code: Option<String>,
    pub message: Option<String>,
    pub params: Option<Map<String, Value>>,
    pub unversioned_extras: Option<Box<Map<String, Value>>>,
    /// Serialized JSON payload stored raw so embedded `jsonb` `RawValue` fields
    /// preserve key order and numeric formatting end-to-end.
    pub data_raw: Option<Box<RawValue>>,
}

impl OpResult {
    pub fn ok<T: Serialize>(data: &T) -> Self {
        match to_raw_value(data) {
            Ok(raw) => Self {
                status: StatusCode::OK,
                code: None,
                message: None,
                params: None,
                unversioned_extras: None,
                data_raw: Some(raw),
            },
            Err(_) => Self::internal_error(),
        }
    }

    pub fn ok_status<T: Serialize>(status: StatusCode, data: &T) -> Self {
        let mut res = Self::ok(data);
        if res.succeeded() {
            res.status = status;
        }
        res
    }

    pub fn ok_null() -> Self {
        Self {
            status: StatusCode::OK,
            code: None,
            message: None,
            params: None,
            unversioned_extras: None,
            data_raw: Some(RawValue::from_string("null".to_owned()).expect("valid null")),
        }
    }

    pub fn error(
        status: StatusCode,
        code: impl Into<String>,
        message: impl Into<String>,
        params: Option<Map<String, Value>>,
    ) -> Self {
        let code = code.into();
        if code == "internal_error" {
            return Self::internal_error();
        }
        Self {
            status,
            code: Some(code),
            message: Some(message.into()),
            params,
            unversioned_extras: None,
            data_raw: None,
        }
    }

    pub fn with_unversioned_extras(mut self, extras: Map<String, Value>) -> Self {
        if self.code.as_deref() != Some("internal_error") {
            self.unversioned_extras = Some(Box::new(extras));
        }
        self
    }

    pub fn internal_error() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: Some("internal_error".to_owned()),
            message: Some("Internal error".to_owned()),
            params: None,
            unversioned_extras: None,
            data_raw: None,
        }
    }

    fn succeeded(&self) -> bool {
        self.data_raw.is_some() || (self.status.is_success() && self.code.is_none())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct V1DataEnvelope<'a> {
    api_version: &'static str,
    data: &'a RawValue,
    request_id: &'a str,
}

pub fn write_versioned(request_id: &str, result: OpResult) -> Response<Body> {
    if result.succeeded() {
        let null_raw = RawValue::from_string("null".to_owned()).expect("valid null");
        let data = result.data_raw.as_deref().unwrap_or(&null_raw);
        let envelope = V1DataEnvelope {
            api_version: "v1",
            data,
            request_id,
        };
        let bytes = serde_json::to_vec(&envelope).unwrap_or_else(|_| b"{}".to_vec());
        return raw_json_response(result.status, Some(request_id), bytes);
    }

    let code = result.code.unwrap_or_else(|| "internal_error".to_owned());
    let (status, message, params) = if code == "internal_error" {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal error".to_owned(),
            None,
        )
    } else {
        (
            result.status,
            result.message.unwrap_or_default(),
            result.params,
        )
    };

    let mut err_obj = Map::new();
    err_obj.insert("code".to_owned(), Value::String(code));
    err_obj.insert("message".to_owned(), Value::String(message));
    if let Some(p) = params {
        err_obj.insert("params".to_owned(), Value::Object(p));
    }

    let mut envelope = Map::new();
    envelope.insert("apiVersion".to_owned(), Value::String("v1".to_owned()));
    envelope.insert("error".to_owned(), Value::Object(err_obj));
    envelope.insert("requestId".to_owned(), Value::String(request_id.to_owned()));
    let bytes = serde_json::to_vec(&Value::Object(envelope)).unwrap_or_else(|_| b"{}".to_vec());
    raw_json_response(status, Some(request_id), bytes)
}

pub fn write_unversioned(result: OpResult) -> Response<Body> {
    if result.succeeded() {
        let bytes = result
            .data_raw
            .map(|raw| raw.get().as_bytes().to_vec())
            .unwrap_or_else(|| b"null".to_vec());
        return raw_json_response(result.status, None, bytes);
    }

    let code = result.code.unwrap_or_else(|| "internal_error".to_owned());
    let (status, message, params, extras) = if code == "internal_error" {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal error".to_owned(),
            None,
            None,
        )
    } else {
        (
            result.status,
            result.message.unwrap_or_default(),
            result.params,
            result.unversioned_extras,
        )
    };

    let mut body = Map::new();
    body.insert("code".to_owned(), Value::String(code));
    body.insert("error".to_owned(), Value::String(message));
    if let Some(ex) = extras {
        for (k, v) in *ex {
            body.insert(k, v);
        }
    } else if let Some(p) = params {
        body.insert("params".to_owned(), Value::Object(p));
    }
    let bytes = serde_json::to_vec(&Value::Object(body)).unwrap_or_else(|_| b"{}".to_vec());
    raw_json_response(status, None, bytes)
}

pub fn write_v1_unauthorized(request_id: &str) -> Response<Body> {
    write_versioned(
        request_id,
        OpResult::error(
            StatusCode::UNAUTHORIZED,
            "server_request_failed",
            "Unauthorized: missing Supabase JWT or dev headers",
            None,
        ),
    )
}

pub fn write_identity_unauthorized() -> Response<Body> {
    write_unversioned(OpResult::error(
        StatusCode::UNAUTHORIZED,
        "server_request_failed",
        "Unauthorized: missing or invalid identity provider",
        None,
    ))
}

fn raw_json_response(
    status: StatusCode,
    request_id: Option<&str>,
    mut bytes: Vec<u8>,
) -> Response<Body> {
    // Go's json.NewEncoder(w).Encode appends a trailing newline.
    bytes.push(b'\n');

    let mut builder = Response::builder().status(status).header(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some(id) = request_id
        && let Ok(val) = HeaderValue::from_str(id)
    {
        builder = builder.header(X_REQUEST_ID.clone(), val);
    }
    builder
        .body(Body::from(bytes))
        .expect("json response must build")
}

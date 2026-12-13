use std::fmt;
use std::sync::LazyLock;

use laravel::http::client::{Client, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::PlunkConfig;
use crate::types::{
    PlunkContact, PlunkContactRequest, PlunkError, PlunkFieldError, PlunkSendRequest,
    PlunkSendResult, PlunkTrackEventRequest, PlunkTrackEventResult,
};

static HTTP_CLIENT: LazyLock<Client> = LazyLock::new(Client::for_provider);

/// Wraps plain text in an HTML-escaped `<pre>` block for Plunk Next (which requires an HTML body).
#[must_use]
pub fn text_to_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 64);
    escaped.push_str("<pre style=\"font-family:inherit;white-space:pre-wrap\">");
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped.push_str("</pre>");
    escaped
}

/// Async HTTP client for Plunk Next (`https://next-api.useplunk.com` or self-hosted Plunk).
///
/// Uses `laravel::http::client::Client::for_provider()`, so `laravel::http::client::fake()` works
/// automatically in integration tests without live network traffic.
#[derive(Clone)]
pub struct PlunkClient {
    config: PlunkConfig,
}

impl fmt::Debug for PlunkClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlunkClient")
            .field("config", &self.config)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct PlunkErrorBody {
    code: String,
    message: String,
    #[serde(default, rename = "statusCode")]
    status_code: Option<u16>,
    #[serde(default, rename = "requestId")]
    request_id: Option<String>,
    #[serde(default)]
    suggestion: Option<String>,
    #[serde(default)]
    errors: Vec<PlunkFieldError>,
}

impl PlunkClient {
    #[must_use]
    pub fn new(config: PlunkConfig) -> Self {
        Self { config }
    }

    #[must_use]
    pub fn config(&self) -> &PlunkConfig {
        &self.config
    }

    /// Sends a transactional email through Plunk Next `POST /v1/send`.
    pub async fn send(&self, request: &PlunkSendRequest) -> Result<PlunkSendResult, PlunkError> {
        if request.to.is_empty() || request.to.iter().any(|addr| addr.trim().is_empty()) {
            return Err(PlunkError::InvalidRequest(
                "At least one non-empty recipient email is required.".into(),
            ));
        }
        if request.body.trim().is_empty() {
            return Err(PlunkError::InvalidRequest(
                "Email body must not be empty.".into(),
            ));
        }

        let response = self
            .post_json("/v1/send", request, request.idempotency_key.as_deref())
            .await?;
        let status = response.status().as_u16();
        let result: PlunkSendResult = parse_enveloped_response(response)?;
        if result.emails.is_empty() {
            return Err(PlunkError::Api {
                status_code: status,
                code: "MISSING_DELIVERY_RESULT".into(),
                message: "Plunk reported success=true with an empty emails list.".into(),
                request_id: None,
                suggestion: None,
                field_errors: Vec::new(),
            });
        }
        Ok(result)
    }

    /// Tracks a Plunk contact event (`POST /v1/track`) to trigger campaigns or automations.
    pub async fn track_event(
        &self,
        request: &PlunkTrackEventRequest,
    ) -> Result<PlunkTrackEventResult, PlunkError> {
        if request.event.trim().is_empty() || request.email.trim().is_empty() {
            return Err(PlunkError::InvalidRequest(
                "Both event name and email are required.".into(),
            ));
        }
        let response = self.post_json("/v1/track", request, None).await?;
        let status = response.status().as_u16();
        let result: PlunkTrackEventResult = parse_track_or_contact_response(response, false)?;
        if !result.has_result_data() {
            return Err(PlunkError::Api {
                status_code: status,
                code: "UNEXPECTED_RESPONSE".into(),
                message: "Plunk returned HTTP 2xx track response without contact, event, or timestamp fields.".into(),
                request_id: None,
                suggestion: None,
                field_errors: Vec::new(),
            });
        }
        Ok(result)
    }

    /// Creates or updates a contact (`POST /v1/contacts`).
    pub async fn upsert_contact(
        &self,
        request: &PlunkContactRequest,
    ) -> Result<PlunkContact, PlunkError> {
        if request.email.trim().is_empty() {
            return Err(PlunkError::InvalidRequest(
                "Contact email must not be empty.".into(),
            ));
        }
        let response = self.post_json("/v1/contacts", request, None).await?;
        parse_track_or_contact_response(response, true)
    }

    /// Subscribes an email address in Plunk (`POST /v1/contacts/subscribe`).
    pub async fn subscribe(&self, email: &str) -> Result<(), PlunkError> {
        self.update_subscription("/v1/contacts/subscribe", email)
            .await
    }

    /// Unsubscribes an email address in Plunk (`POST /v1/contacts/unsubscribe`).
    pub async fn unsubscribe(&self, email: &str) -> Result<(), PlunkError> {
        self.update_subscription("/v1/contacts/unsubscribe", email)
            .await
    }

    async fn update_subscription(&self, path: &str, email: &str) -> Result<(), PlunkError> {
        let trimmed = email.trim();
        if trimmed.is_empty() {
            return Err(PlunkError::InvalidRequest(
                "Email must not be empty.".into(),
            ));
        }
        let response = self
            .post_json(path, &serde_json::json!({ "email": trimmed }), None)
            .await?;
        let status = response.status().as_u16();
        let body = response.text();
        if status == 204 && body.trim().is_empty() {
            return Ok(());
        }
        let Ok(raw) = serde_json::from_str::<Value>(&body) else {
            return Err(unexpected_response(status, &body));
        };
        let Some(obj) = raw.as_object() else {
            return Err(unexpected_response(status, &body));
        };
        let Some(success) = obj.get("success").and_then(Value::as_bool) else {
            return Err(unexpected_response(status, &body));
        };
        if success && (200..300).contains(&status) {
            return Ok(());
        }
        Err(parse_api_failure(status, obj.get("error"), &body))
    }

    async fn post_json<T: serde::Serialize + ?Sized>(
        &self,
        path: &str,
        payload: &T,
        idempotency_key: Option<&str>,
    ) -> Result<Response, PlunkError> {
        let key = self
            .config
            .validated_secret_key()
            .map_err(PlunkError::InvalidConfig)?;
        let base_url = self
            .config
            .validated_api_url()
            .map_err(PlunkError::InvalidConfig)?;

        let url = format!("{base_url}{path}");
        let mut req = HTTP_CLIENT
            .post(&url)
            .token(key)
            .timeout(self.config.timeout())
            .json(payload);

        if let Some(idem) = idempotency_key.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Idempotency-Key", idem);
        }

        req.send()
            .await
            .map_err(|err| PlunkError::Http(err.to_string()))
    }
}

fn unexpected_response(status: u16, body: &str) -> PlunkError {
    PlunkError::Api {
        status_code: status,
        code: "UNEXPECTED_RESPONSE".into(),
        message: format!(
            "Plunk returned HTTP {status} with an unrecognised body: {}",
            truncate_body(body)
        ),
        request_id: None,
        suggestion: None,
        field_errors: Vec::new(),
    }
}

fn parse_api_failure(status: u16, error_value: Option<&Value>, body: &str) -> PlunkError {
    if let Some(err_val) = error_value
        && let Ok(err) = serde_json::from_value::<PlunkErrorBody>(err_val.clone())
    {
        return PlunkError::Api {
            status_code: err.status_code.unwrap_or(status),
            code: err.code,
            message: err.message,
            request_id: err.request_id,
            suggestion: err.suggestion,
            field_errors: err.errors,
        };
    }
    if let Some(err_obj) = error_value.and_then(Value::as_object)
        && let Some(message) = err_obj.get("message").and_then(Value::as_str)
    {
        return PlunkError::Api {
            status_code: err_obj
                .get("statusCode")
                .and_then(Value::as_u64)
                .and_then(|code| u16::try_from(code).ok())
                .unwrap_or(status),
            code: err_obj
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("API_FAILURE")
                .to_owned(),
            message: message.to_owned(),
            request_id: err_obj
                .get("requestId")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            suggestion: err_obj
                .get("suggestion")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            field_errors: Vec::new(),
        };
    }
    PlunkError::Api {
        status_code: status,
        code: "API_FAILURE".into(),
        message: truncate_body(body),
        request_id: None,
        suggestion: None,
        field_errors: Vec::new(),
    }
}

fn parse_enveloped_response<T: DeserializeOwned>(response: Response) -> Result<T, PlunkError> {
    let status = response.status().as_u16();
    let body = response.text();
    let Ok(raw) = serde_json::from_str::<Value>(&body) else {
        return Err(unexpected_response(status, &body));
    };
    let Some(obj) = raw.as_object() else {
        return Err(unexpected_response(status, &body));
    };
    let Some(success) = obj.get("success").and_then(Value::as_bool) else {
        return Err(unexpected_response(status, &body));
    };

    if !success || !(200..300).contains(&status) {
        return Err(parse_api_failure(status, obj.get("error"), &body));
    }

    let Some(data) = obj.get("data").filter(|v| !v.is_null()) else {
        return Err(PlunkError::Api {
            status_code: status,
            code: "MISSING_DATA".into(),
            message: "Plunk reported success=true without a data payload.".into(),
            request_id: None,
            suggestion: None,
            field_errors: Vec::new(),
        });
    };

    serde_json::from_value::<T>(data.clone()).map_err(|_| unexpected_response(status, &body))
}

fn parse_track_or_contact_response<T: DeserializeOwned>(
    response: Response,
    is_contact: bool,
) -> Result<T, PlunkError> {
    let status = response.status().as_u16();
    let body = response.text();

    let Ok(raw) = serde_json::from_str::<Value>(&body) else {
        return Err(unexpected_response(status, &body));
    };

    if let Some(obj) = raw.as_object() {
        let success_field = obj.get("success");
        if let Some(val) = success_field
            && val.as_bool().is_none()
        {
            return Err(PlunkError::Api {
                status_code: status,
                code: "UNEXPECTED_RESPONSE".into(),
                message: format!(
                    "Plunk returned HTTP {status} with an invalid `success` field: {}",
                    truncate_body(&body)
                ),
                request_id: None,
                suggestion: None,
                field_errors: Vec::new(),
            });
        }

        let explicit_failure = success_field == Some(&Value::Bool(false));
        let has_error_object = obj.get("error").is_some_and(|v| !v.is_null());
        if explicit_failure || !(200..300).contains(&status) || (has_error_object && success_field != Some(&Value::Bool(true))) {
            if has_error_object || explicit_failure {
                return Err(parse_api_failure(status, obj.get("error"), &body));
            }
            return Err(unexpected_response(status, &body));
        }

        let is_flat_contact =
            is_contact && obj.contains_key("id") && obj.contains_key("email");

        // Plunk Next may return either `{ "success": true, "data": ... }` or flat JSON fields.
        // For flat contact objects that also include `"success": true` and custom `"data"`,
        // prefer top-level contact deserialization instead of unwrapping `"data"` as an envelope.
        if !is_flat_contact
            && success_field == Some(&Value::Bool(true))
            && let Some(data) = obj.get("data")
        {
            if data.is_null() {
                return Err(PlunkError::Api {
                    status_code: status,
                    code: "MISSING_DATA".into(),
                    message: "Plunk reported success=true with a null data payload.".into(),
                    request_id: None,
                    suggestion: None,
                    field_errors: Vec::new(),
                });
            }
            return serde_json::from_value::<T>(data.clone()).map_err(|_| PlunkError::Api {
                status_code: status,
                code: "UNEXPECTED_RESPONSE".into(),
                message: format!(
                    "Plunk returned HTTP {status} with an invalid `data` payload: {}",
                    truncate_body(&body)
                ),
                request_id: None,
                suggestion: None,
                field_errors: Vec::new(),
            });
        }
    }

    if (200..300).contains(&status)
        && let Ok(flat) = serde_json::from_value::<T>(raw)
    {
        return Ok(flat);
    }

    Err(unexpected_response(status, &body))
}

fn truncate_body(body: &str) -> String {
    const LIMIT: usize = 240;
    let trimmed = body.trim();
    if trimmed.chars().count() <= LIMIT {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(LIMIT).collect();
        out.push('…');
        out
    }
}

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

#[derive(Debug, Deserialize)]
struct PlunkEnvelope<T> {
    success: bool,
    data: Option<T>,
    error: Option<PlunkErrorBody>,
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
        parse_enveloped_response(response)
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
        parse_track_or_contact_response(response)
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
        parse_track_or_contact_response(response)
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
        if let Ok(env) = serde_json::from_str::<PlunkEnvelope<Value>>(&body) {
            if env.success && (200..300).contains(&status) {
                return Ok(());
            }
            if let Some(err) = env.error {
                return Err(PlunkError::Api {
                    status_code: err.status_code.unwrap_or(status),
                    code: err.code,
                    message: err.message,
                    request_id: err.request_id,
                    suggestion: err.suggestion,
                    field_errors: err.errors,
                });
            }
            return Err(PlunkError::Api {
                status_code: status,
                code: "API_FAILURE".into(),
                message: truncate_body(&body),
                request_id: None,
                suggestion: None,
                field_errors: Vec::new(),
            });
        }
        if (200..300).contains(&status) {
            return Ok(());
        }
        Err(PlunkError::Api {
            status_code: status,
            code: "UNEXPECTED_RESPONSE".into(),
            message: truncate_body(&body),
            request_id: None,
            suggestion: None,
            field_errors: Vec::new(),
        })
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

fn parse_enveloped_response<T: DeserializeOwned>(response: Response) -> Result<T, PlunkError> {
    let status = response.status().as_u16();
    let body = response.text();
    let parsed: PlunkEnvelope<T> = serde_json::from_str(&body).map_err(|_| PlunkError::Api {
        status_code: status,
        code: "UNEXPECTED_RESPONSE".into(),
        message: format!(
            "Plunk returned HTTP {status} with an unrecognised body: {}",
            truncate_body(&body)
        ),
        request_id: None,
        suggestion: None,
        field_errors: Vec::new(),
    })?;

    if parsed.success && (200..300).contains(&status) {
        return parsed.data.ok_or_else(|| PlunkError::Api {
            status_code: status,
            code: "MISSING_DATA".into(),
            message: "Plunk reported success=true without a data payload.".into(),
            request_id: None,
            suggestion: None,
            field_errors: Vec::new(),
        });
    }

    if let Some(err) = parsed.error {
        return Err(PlunkError::Api {
            status_code: err.status_code.unwrap_or(status),
            code: err.code,
            message: err.message,
            request_id: err.request_id,
            suggestion: err.suggestion,
            field_errors: err.errors,
        });
    }

    Err(PlunkError::Api {
        status_code: status,
        code: "API_FAILURE".into(),
        message: truncate_body(&body),
        request_id: None,
        suggestion: None,
        field_errors: Vec::new(),
    })
}

fn parse_track_or_contact_response<T: DeserializeOwned>(
    response: Response,
) -> Result<T, PlunkError> {
    let status = response.status().as_u16();
    let body = response.text();

    let Ok(raw) = serde_json::from_str::<Value>(&body) else {
        return Err(PlunkError::Api {
            status_code: status,
            code: "UNEXPECTED_RESPONSE".into(),
            message: format!(
                "Plunk returned HTTP {status} with an unrecognised body: {}",
                truncate_body(&body)
            ),
            request_id: None,
            suggestion: None,
            field_errors: Vec::new(),
        });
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
        if explicit_failure || !(200..300).contains(&status) {
            if let Some(err_val) = obj.get("error")
                && let Ok(err) = serde_json::from_value::<PlunkErrorBody>(err_val.clone())
            {
                return Err(PlunkError::Api {
                    status_code: err.status_code.unwrap_or(status),
                    code: err.code,
                    message: err.message,
                    request_id: err.request_id,
                    suggestion: err.suggestion,
                    field_errors: err.errors,
                });
            }
            return Err(PlunkError::Api {
                status_code: status,
                code: if explicit_failure {
                    "API_FAILURE".into()
                } else {
                    "UNEXPECTED_RESPONSE".into()
                },
                message: truncate_body(&body),
                request_id: None,
                suggestion: None,
                field_errors: Vec::new(),
            });
        }

        // Plunk Next may return either `{ "success": true, "data": ... }` or flat JSON fields.
        // Only treat `"data"` as an envelope payload when `"success": true` is present (since
        // flat `PlunkContact` objects also have their own `"data"` custom-properties field!).
        if success_field == Some(&Value::Bool(true))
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

    Err(PlunkError::Api {
        status_code: status,
        code: "UNEXPECTED_RESPONSE".into(),
        message: format!(
            "Plunk returned HTTP {status} with an unrecognised body: {}",
            truncate_body(&body)
        ),
        request_id: None,
        suggestion: None,
        field_errors: Vec::new(),
    })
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

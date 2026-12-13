use std::collections::BTreeMap;

use laravel::errors::Status;
use laravel::mail::Address;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Sender representation accepted by Plunk Next (`POST /v1/send`).
///
/// Plunk Next rejects RFC 5322 `"Display Name <email@domain>"` strings with HTTP 422 (`Invalid email`),
/// requiring either a bare email string or `{ "email": "...", "name": "..." }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PlunkSender {
    Email(String),
    Named { email: String, name: String },
}

impl PlunkSender {
    /// Builds a [`PlunkSender`] from a Laravel [`Address`].
    #[must_use]
    pub fn from_address(address: &Address) -> Self {
        let email = address.email().trim().to_owned();
        match address.name().map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => Self::Named {
                email,
                name: name.to_owned(),
            },
            None => Self::Email(email),
        }
    }

    /// Parses either a plain email (`"hello@example.com"`) or an RFC 5322 display-name string
    /// (`"Flavors <hello@flavors.design>"` / `"\"Flavors\" <hello@flavors.design>"`) into the
    /// Plunk Next sender format.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if let (Some(lt), Some(gt)) = (trimmed.rfind('<'), trimmed.rfind('>'))
            && lt < gt
            && gt == trimmed.len() - 1
        {
            let email = trimmed[lt + 1..gt].trim();
            if !email.is_empty() && !email.contains(['<', '>']) {
                let raw_name = unquote_display_name(trimmed[..lt].trim());
                let name = raw_name.trim();
                return if name.is_empty() {
                    Self::Email(email.to_owned())
                } else {
                    Self::Named {
                        email: email.to_owned(),
                        name: name.to_owned(),
                    }
                };
            }
        }
        Self::Email(trimmed.to_owned())
    }
}

fn unquote_display_name(raw: &str) -> String {
    let Some(inner) = raw.strip_prefix('"') else {
        return raw.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some(escaped) => out.push(escaped),
                None => return raw.to_owned(),
            },
            '"' => {
                return if chars.as_str().is_empty() {
                    out
                } else {
                    raw.to_owned()
                };
            }
            other => out.push(other),
        }
    }
    raw.to_owned()
}

/// Request payload for `POST /v1/send`.
#[derive(Debug, Clone, Serialize)]
pub struct PlunkSendRequest {
    /// One or more recipient email addresses.
    pub to: Vec<String>,
    /// Email subject line.
    pub subject: String,
    /// HTML body (use [`crate::text_to_html`] for plain-text fallback).
    pub body: String,
    /// Optional sender override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<PlunkSender>,
    /// Optional reply-to address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// Optional custom SMTP/email headers.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Optional subscription flag for Plunk contact tracking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscribed: Option<bool>,
    /// Sent as `Idempotency-Key` HTTP header (never serialized in the JSON body).
    #[serde(skip)]
    pub idempotency_key: Option<String>,
}

impl PlunkSendRequest {
    /// Creates a transactional email request to a single recipient.
    pub fn new(
        to: impl Into<String>,
        subject: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            to: vec![to.into()],
            subject: subject.into(),
            body: body.into(),
            from: None,
            reply: None,
            headers: BTreeMap::new(),
            subscribed: None,
            idempotency_key: None,
        }
    }

    #[must_use]
    pub fn from_sender(mut self, sender: PlunkSender) -> Self {
        self.from = Some(sender);
        self
    }

    #[must_use]
    pub fn reply(mut self, reply: impl Into<String>) -> Self {
        self.reply = Some(reply.into());
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlunkSentContact {
    pub id: String,
    pub email: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlunkSentEmail {
    pub contact: PlunkSentContact,
    pub email: String,
}

/// Successful data payload returned by `POST /v1/send`.
#[derive(Debug, Clone, Deserialize)]
pub struct PlunkSendResult {
    pub emails: Vec<PlunkSentEmail>,
    #[serde(default)]
    pub timestamp: String,
}

impl PlunkSendResult {
    /// Returns the first provider message ID returned by Plunk, if any.
    #[must_use]
    pub fn first_message_id(&self) -> Option<&str> {
        self.emails
            .iter()
            .map(|e| e.email.trim())
            .find(|id| !id.is_empty())
    }
}

/// Request payload for `POST /v1/track`.
#[derive(Debug, Clone, Serialize)]
pub struct PlunkTrackEventRequest {
    pub event: String,
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscribed: Option<bool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, Value>,
}

impl PlunkTrackEventRequest {
    pub fn new(event: impl Into<String>, email: impl Into<String>) -> Self {
        Self {
            event: event.into(),
            email: email.into(),
            subscribed: None,
            data: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn subscribed(mut self, subscribed: bool) -> Self {
        self.subscribed = Some(subscribed);
        self
    }

    #[must_use]
    pub fn prop(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.data.insert(key.into(), value.into());
        self
    }
}

/// Response returned by `POST /v1/track`.
#[derive(Debug, Clone, Deserialize)]
pub struct PlunkTrackEventResult {
    #[serde(default)]
    pub contact: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub timestamp: Option<String>,
}

impl PlunkTrackEventResult {
    pub(crate) fn has_result_data(&self) -> bool {
        [
            self.contact.as_deref(),
            self.event.as_deref(),
            self.timestamp.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|value| !value.trim().is_empty())
    }
}

/// Request payload for `POST /v1/contacts`.
#[derive(Debug, Clone, Serialize)]
pub struct PlunkContactRequest {
    pub email: String,
    pub subscribed: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, Value>,
}

impl PlunkContactRequest {
    pub fn new(email: impl Into<String>, subscribed: bool) -> Self {
        Self {
            email: email.into(),
            subscribed,
            data: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn prop(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.data.insert(key.into(), value.into());
        self
    }
}

/// Contact returned by Plunk contacts endpoints.
#[derive(Debug, Clone, Deserialize)]
pub struct PlunkContact {
    pub id: String,
    pub email: String,
    pub subscribed: bool,
    #[serde(default)]
    pub data: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlunkFieldError {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub field: Option<String>,
    pub message: String,
}

/// Errors produced by [`crate::PlunkClient`] and [`crate::PlunkTransport`].
#[derive(Debug, thiserror::Error, Status)]
#[non_exhaustive]
pub enum PlunkError {
    #[error("Invalid Plunk configuration: {0}")]
    #[status(500)]
    InvalidConfig(String),

    #[error("Plunk request validation error: {0}")]
    #[status(422)]
    InvalidRequest(String),

    #[error("Plunk transport unsupported feature: {0}")]
    #[status(422)]
    UnsupportedFeature(String),

    #[error("Plunk API error ({status_code}, {code}): {message}")]
    #[status(502)]
    Api {
        status_code: u16,
        code: String,
        message: String,
        request_id: Option<String>,
        suggestion: Option<String>,
        field_errors: Vec<PlunkFieldError>,
    },

    #[error("Plunk HTTP request failed: {0}")]
    #[status(502)]
    Http(String),
}

use std::collections::BTreeMap;

use laravel::mail::{Email, SentMessage, Transport, TransportOption};
use serde::{Deserialize, Serialize};

use crate::client::{PlunkClient, text_to_html};
use crate::types::{PlunkError, PlunkSendRequest, PlunkSender};

/// Optional per-message Plunk option controlling contact subscription status.
///
/// ```
/// use laravel::mail::Message;
/// use laravel_rust_plunk::PlunkSubscribed;
///
/// let msg = Message::new()
///     .subject("Welcome")
///     .html("<p>Hello!</p>")
///     .with(PlunkSubscribed(false));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlunkSubscribed(pub bool);

impl TransportOption for PlunkSubscribed {
    const NAME: &'static str = "plunk.subscribed";
}

/// Laravel mail [`Transport`] backed by [`PlunkClient`] (`POST /v1/send`).
#[derive(Debug, Clone)]
pub struct PlunkTransport {
    client: PlunkClient,
}

impl PlunkTransport {
    #[must_use]
    pub fn new(client: PlunkClient) -> Self {
        Self { client }
    }
}

impl Transport for PlunkTransport {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        // Fail explicitly instead of silently dropping CC/BCC recipients or attachments that
        // Plunk Next's `/v1/send` API does not accept.
        if !email.cc().is_empty() || !email.bcc().is_empty() {
            return Err(PlunkError::UnsupportedFeature(
                "Plunk /v1/send does not support cc or bcc recipients.".into(),
            )
            .into());
        }
        if !email.attachments().is_empty() {
            return Err(PlunkError::UnsupportedFeature(
                "Plunk /v1/send does not support binary email attachments.".into(),
            )
            .into());
        }
        if email.reply_to().len() > 1 {
            return Err(PlunkError::UnsupportedFeature(
                "Plunk /v1/send supports at most one reply_to address.".into(),
            )
            .into());
        }

        let to: Vec<String> = email.to().iter().map(|a| a.email().to_owned()).collect();
        if to.is_empty() {
            return Err(PlunkError::InvalidRequest(
                "Email must have at least one recipient.".into(),
            )
            .into());
        }

        let body = if let Some(html) = email.html().filter(|h| !h.trim().is_empty()) {
            html.to_owned()
        } else if let Some(text) = email.text().filter(|t| !t.trim().is_empty()) {
            text_to_html(text)
        } else {
            return Err(PlunkError::InvalidRequest(
                "Email must have an HTML or plain-text body for Plunk.".into(),
            )
            .into());
        };

        let mut headers = BTreeMap::new();
        for (name, value) in email.headers() {
            headers.insert(name.clone(), value.clone());
        }

        let reply = email.reply_to().first().map(|a| a.email().to_owned());
        let subscribed = email.option::<PlunkSubscribed>()?.map(|opt| opt.0);
        let idempotency_key = (!email.id().trim().is_empty()).then(|| email.id().to_owned());

        let req = PlunkSendRequest {
            to,
            subject: email.subject().to_owned(),
            body,
            from: Some(PlunkSender::from_address(email.from())),
            reply,
            headers,
            subscribed,
            idempotency_key,
        };

        let result = self.client.send(&req).await?;
        Ok(match result.first_message_id() {
            Some(id) => SentMessage::new(id),
            None => SentMessage::default(),
        })
    }
}

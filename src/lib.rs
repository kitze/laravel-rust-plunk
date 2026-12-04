#![forbid(unsafe_code)]
//! Plunk Next HTTP mail transport, transactional client, events, and contacts for Laravel for Rust.
//!
//! Register [`PlunkServiceProvider`] in `src/app.rs` and set `MAIL_MAILER=plunk` +
//! `PLUNK_SECRET_KEY=...` to route all Laravel mailables (`VerificationEmail`,
//! `ResetPasswordEmail`, custom mailables, and queued mail) through Plunk Next (`POST /v1/send`).

pub mod client;
pub mod config;
pub mod transport;
pub mod types;

use laravel::config::mail::MailerConfig;
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

pub use crate::client::{PlunkClient, text_to_html};
pub use crate::config::{
    DEFAULT_PLUNK_API_URL, DEFAULT_PLUNK_TIMEOUT_SECS, PlunkConfig,
};
pub use crate::transport::{PlunkSubscribed, PlunkTransport};
pub use crate::types::{
    PlunkContact, PlunkContactRequest, PlunkError, PlunkFieldError, PlunkSendRequest,
    PlunkSendResult, PlunkSender, PlunkSentContact, PlunkSentEmail, PlunkTrackEventRequest,
    PlunkTrackEventResult,
};

/// Registers the `"plunk"` mail driver, `"plunk"` mailer definition, and [`PlunkClient`] singleton.
pub struct PlunkServiceProvider;

impl ServiceProvider for PlunkServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
        let mailer_name = config
            .section::<PlunkConfig>()
            .normalized_mailer_name()
            .to_owned();
        config
            .mail
            .add_mailer(mailer_name, MailerConfig::custom("plunk"));
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(async |app| {
            let config = app.config().section::<PlunkConfig>().clone();
            Ok(PlunkClient::new(config))
        });

        app.mail().extend("plunk", async |app, _definition| {
            let client = app.resolve::<PlunkClient>().await?;
            Ok(PlunkTransport::new((*client).clone()))
        });
    }
}

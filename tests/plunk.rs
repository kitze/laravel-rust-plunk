use laravel::http::client;
use laravel::mail::{self, Mailable, Message};
use laravel::testing::prelude::*;
use laravel_rust_plunk::{
    PlunkClient, PlunkConfig, PlunkContactRequest, PlunkError, PlunkSendRequest, PlunkSender,
    PlunkServiceProvider, PlunkSubscribed, PlunkTrackEventRequest, text_to_html,
};
use serde_json::{Value, json};

fn create() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(PlunkServiceProvider);
        })
        .with_envs([
            ("APP_NAME", "Flavors"),
            ("MAIL_MAILER", "plunk"),
            ("MAIL_FROM_ADDRESS", "hello@flavors.design"),
            ("MAIL_FROM_NAME", "Flavors"),
            ("PLUNK_SECRET_KEY", "sk_test_plunk_123"),
            ("PLUNK_API_URL", "https://next-api.useplunk.com"),
        ])
        .create()
}

struct WelcomeMail {
    html_only: bool,
    with_cc: bool,
}

impl Mailable for WelcomeMail {
    fn build(&self) -> laravel::Result<Message> {
        let mut msg = Message::new()
            .subject("Welcome to Flavors")
            .reply_to("support@flavors.design")
            .header("X-App", "flavors")
            .with(PlunkSubscribed(false));

        if self.html_only {
            msg = msg.html("<h1>Hello</h1>");
        } else {
            msg = msg.text("Plain <script>alert(1)</script> body & more");
        }

        if self.with_cc {
            msg = msg.cc("cc@example.com");
        }

        Ok(msg)
    }
}

#[test]
fn sender_normalization_and_text_escaping_work() {
    assert_eq!(
        PlunkSender::parse("Flavors <hello@flavors.design>"),
        PlunkSender::Named {
            email: "hello@flavors.design".into(),
            name: "Flavors".into(),
        }
    );
    assert_eq!(
        PlunkSender::parse("\"Flavors Team\" <hello@flavors.design>"),
        PlunkSender::Named {
            email: "hello@flavors.design".into(),
            name: "Flavors Team".into(),
        }
    );
    assert_eq!(
        PlunkSender::parse("hello@flavors.design"),
        PlunkSender::Email("hello@flavors.design".into())
    );

    let escaped = text_to_html("Hi <user> & \"friends\"");
    assert!(escaped.starts_with("<pre "));
    assert!(escaped.contains("&lt;user&gt; &amp; &quot;friends&quot;"));
    assert!(!escaped.contains("<user>"));
}

#[test]
fn config_validation_and_debug_redaction() {
    let mut cfg = PlunkConfig::new("sk_live_super_secret");
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains("sk_live_super_secret"));
    assert!(dbg.contains("[REDACTED]"));

    cfg.api_url = "http://evil.example.com".into();
    assert!(cfg.validated_api_url().is_err());

    cfg.api_url = "http://127.0.0.1:3005".into();
    assert!(cfg.validated_api_url().is_err());
    cfg.allow_insecure_api_url = true;
    assert_eq!(cfg.validated_api_url().unwrap(), "http://127.0.0.1:3005");

    cfg.api_url = "https://user:pass@next-api.useplunk.com".into();
    assert!(cfg.validated_api_url().is_err());
}

#[laravel::test(app = create)]
async fn laravel_mail_sends_through_plunk_transport_with_normalized_from_and_idempotency(
    _app: Application,
) -> laravel::Result<()> {
    let http = client::fake().with(
        "https://next-api.useplunk.com/v1/send",
        client::response().status(200).json(json!({
            "success": true,
            "data": {
                "emails": [{
                    "contact": { "id": "cnt_1", "email": "alice@example.com" },
                    "email": "eml_plunk_999"
                }],
                "timestamp": "2026-12-04T07:00:00Z"
            }
        })),
    );

    let sent = mail::to("alice@example.com")
        .send(WelcomeMail {
            html_only: true,
            with_cc: false,
        })
        .await?;
    assert_eq!(sent.id(), Some("eml_plunk_999"));

    let recorded = http.recorded();
    assert_eq!(recorded.len(), 1);
    let (req, _resp) = &recorded[0];
    assert_eq!(req.header("authorization"), Some("Bearer sk_test_plunk_123"));
    assert!(req.header("idempotency-key").is_some());

    let body: Value = serde_json::from_slice(req.body()).expect("json body");
    assert_eq!(body["to"], json!(["alice@example.com"]));
    assert_eq!(body["subject"], "Welcome to Flavors");
    assert_eq!(body["body"], "<h1>Hello</h1>");
    assert_eq!(
        body["from"],
        json!({ "email": "hello@flavors.design", "name": "Flavors" })
    );
    assert_eq!(body["reply"], "support@flavors.design");
    assert_eq!(body["headers"]["X-App"], "flavors");
    assert_eq!(body["subscribed"], false);

    Ok(())
}

#[laravel::test(app = create)]
async fn plain_text_mail_wraps_safely_and_cc_is_rejected_explicitly(
    _app: Application,
) -> laravel::Result<()> {
    let http = client::fake().with(
        "https://next-api.useplunk.com/v1/send",
        client::response().status(200).json(json!({
            "success": true,
            "data": {
                "emails": [{
                    "contact": { "id": "cnt_2", "email": "bob@example.com" },
                    "email": "eml_plunk_1000"
                }],
                "timestamp": "2026-12-04T07:00:00Z"
            }
        })),
    );

    mail::to("bob@example.com")
        .send(WelcomeMail {
            html_only: false,
            with_cc: false,
        })
        .await?;

    let body: Value = serde_json::from_slice(http.recorded()[0].0.body()).expect("json body");
    let html = body["body"].as_str().expect("html string");
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

    let err = mail::to("bob@example.com")
        .send(WelcomeMail {
            html_only: true,
            with_cc: true,
        })
        .await
        .expect_err("cc should fail explicitly");
    assert!(err.to_string().contains("cc or bcc"));

    Ok(())
}

#[laravel::test(app = create)]
async fn direct_client_events_contacts_and_error_envelopes_work(
    app: Application,
) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "https://next-api.useplunk.com/v1/send",
            client::response().status(422).json(json!({
                "success": false,
                "error": {
                    "code": "VALIDATION_ERROR",
                    "message": "Invalid sender domain",
                    "statusCode": 422,
                    "requestId": "req_123"
                }
            })),
        )
        .with(
            "https://next-api.useplunk.com/v1/track",
            client::response().status(200).json(json!({
                "success": true,
                "contact": "cnt_99",
                "event": "user.upgraded",
                "timestamp": "2026-12-04T07:00:00Z"
            })),
        )
        .with(
            "https://next-api.useplunk.com/v1/contacts",
            client::response().status(200).json(json!({
                "success": true,
                "data": {
                    "id": "cnt_99",
                    "email": "pro@example.com",
                    "subscribed": true,
                    "data": { "plan": "pro" }
                }
            })),
        )
        .with(
            "https://next-api.useplunk.com/v1/contacts/unsubscribe",
            client::response().status(200).json(json!({ "success": true })),
        );

    let plunk = app.resolve::<PlunkClient>().await;
    let send_err = plunk
        .send(&PlunkSendRequest::new(
            "bad@example.com",
            "Test",
            "<p>Hi</p>",
        ))
        .await
        .expect_err("422 error");
    match send_err {
        PlunkError::Api {
            status_code,
            code,
            request_id,
            ..
        } => {
            assert_eq!(status_code, 422);
            assert_eq!(code, "VALIDATION_ERROR");
            assert_eq!(request_id.as_deref(), Some("req_123"));
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let tracked = plunk
        .track_event(
            &PlunkTrackEventRequest::new("user.upgraded", "pro@example.com")
                .subscribed(true)
                .prop("plan", "pro"),
        )
        .await?;
    assert_eq!(tracked.event.as_deref(), Some("user.upgraded"));

    let contact = plunk
        .upsert_contact(&PlunkContactRequest::new("pro@example.com", true).prop("plan", "pro"))
        .await?;
    assert_eq!(contact.id, "cnt_99");
    assert!(contact.subscribed);

    plunk.unsubscribe("pro@example.com").await?;

    Ok(())
}

#[laravel::test(app = create)]
async fn rejects_success_false_envelopes_malformed_data_and_multiple_reply_to(
    app: Application,
) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "https://next-api.useplunk.com/v1/contacts/subscribe",
            client::response()
                .status(200)
                .json(json!({ "success": false })),
        )
        .with(
            "https://next-api.useplunk.com/v1/track",
            client::sequence()
                .push(client::response().status(200).json(json!({ "success": false })))
                .push(
                    client::response()
                        .status(200)
                        .json(json!({ "success": true, "data": { "contact": 123 } })),
                ),
        );

    let plunk = app.resolve::<PlunkClient>().await;

    // HTTP 200 with `{"success": false}` on subscribe must fail, never succeed.
    let sub_err = plunk
        .subscribe("alice@example.com")
        .await
        .expect_err("success=false must fail subscribe");
    assert!(matches!(
        sub_err,
        PlunkError::Api {
            status_code: 200,
            ref code,
            ..
        } if code == "API_FAILURE"
    ));

    // HTTP 200 with `{"success": false}` on track_event must fail, never fall back to empty flat result.
    let track_fail = plunk
        .track_event(&PlunkTrackEventRequest::new("signup", "alice@example.com"))
        .await
        .expect_err("success=false must fail track_event");
    assert!(matches!(
        track_fail,
        PlunkError::Api {
            status_code: 200,
            ref code,
            ..
        } if code == "API_FAILURE"
    ));

    // HTTP 200 with malformed `data` inside an envelope must fail, never fall back to empty flat result.
    let track_bad_data = plunk
        .track_event(&PlunkTrackEventRequest::new("signup", "alice@example.com"))
        .await
        .expect_err("malformed envelope data must fail track_event");
    assert!(matches!(
        track_bad_data,
        PlunkError::Api {
            status_code: 200,
            ref code,
            ..
        } if code == "UNEXPECTED_RESPONSE"
    ));

    // Multiple reply_to addresses on Laravel Message fail explicitly.
    let multi_reply_err = mail::to("alice@example.com")
        .send(
            Message::new()
                .subject("Multi reply-to")
                .text("Body")
                .reply_to("first@flavors.design")
                .reply_to("second@flavors.design"),
        )
        .await
        .expect_err("multiple reply_to must fail explicitly");
    assert!(multi_reply_err.to_string().contains("reply_to"));

    Ok(())
}

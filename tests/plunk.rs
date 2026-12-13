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

#[test]
fn sender_parse_decodes_rfc5322_quoted_pairs_and_first_message_id_skips_blank_entries() {
    use laravel_rust_plunk::{PlunkSendResult, PlunkSentContact, PlunkSentEmail};

    assert_eq!(
        PlunkSender::parse(r#""Alice \"AJ\" Smith" <alice@example.com>"#),
        PlunkSender::Named {
            email: "alice@example.com".into(),
            name: r#"Alice "AJ" Smith"#.into(),
        }
    );
    assert_eq!(
        PlunkSender::parse(r#""Alice \\ Bob" <alice@example.com>"#),
        PlunkSender::Named {
            email: "alice@example.com".into(),
            name: r#"Alice \ Bob"#.into(),
        }
    );
    assert_eq!(
        PlunkSender::parse(r#""Smith, Alice" <alice@example.com>"#),
        PlunkSender::Named {
            email: "alice@example.com".into(),
            name: "Smith, Alice".into(),
        }
    );
    assert_eq!(
        PlunkSender::parse(r#""Alice \"" <alice@example.com>"#),
        PlunkSender::Named {
            email: "alice@example.com".into(),
            name: r#"Alice ""#.into(),
        }
    );

    let empty = PlunkSendResult {
        emails: vec![],
        timestamp: String::new(),
    };
    assert_eq!(empty.first_message_id(), None);

    let all_blank = PlunkSendResult {
        emails: vec![PlunkSentEmail {
            contact: PlunkSentContact {
                id: "c1".into(),
                email: "a@example.com".into(),
            },
            email: "   ".into(),
        }],
        timestamp: String::new(),
    };
    assert_eq!(all_blank.first_message_id(), None);

    let blank_then_valid = PlunkSendResult {
        emails: vec![
            PlunkSentEmail {
                contact: PlunkSentContact {
                    id: "c1".into(),
                    email: "a@example.com".into(),
                },
                email: "  ".into(),
            },
            PlunkSentEmail {
                contact: PlunkSentContact {
                    id: "c2".into(),
                    email: "b@example.com".into(),
                },
                email: " eml_valid_2 ".into(),
            },
            PlunkSentEmail {
                contact: PlunkSentContact {
                    id: "c3".into(),
                    email: "c@example.com".into(),
                },
                email: "eml_valid_3".into(),
            },
        ],
        timestamp: String::new(),
    };
    assert_eq!(blank_then_valid.first_message_id(), Some("eml_valid_2"));
}

#[laravel::test(app = create)]
async fn subscription_rejects_incomplete_errors_malformed_json_and_accepts_204(
    app: Application,
) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "https://next-api.useplunk.com/v1/contacts/subscribe",
            client::sequence()
                .push(client::response().status(200).json(json!({
                    "success": false,
                    "error": { "message": "Contact not found" }
                })))
                .push(client::response().status(200).body("<html>gateway ok</html>"))
                .push(client::response().status(200).body(""))
                .push(client::response().status(200).json(json!({ "success": "true" })))
                .push(client::response().status(204).body("")),
        )
        .with(
            "https://next-api.useplunk.com/v1/contacts/unsubscribe",
            client::response().status(200).json(json!({
                "success": false,
                "error": { "message": "Already unsubscribed" }
            })),
        );

    let plunk = app.resolve::<PlunkClient>().await;

    let err = plunk.subscribe("a@example.com").await.expect_err("incomplete failure must fail");
    assert!(matches!(err, PlunkError::Api { ref message, .. } if message == "Contact not found"));

    let err = plunk.subscribe("a@example.com").await.expect_err("malformed json must fail");
    assert!(matches!(err, PlunkError::Api { ref code, .. } if code == "UNEXPECTED_RESPONSE"));

    let err = plunk.subscribe("a@example.com").await.expect_err("empty 200 must fail");
    assert!(matches!(err, PlunkError::Api { ref code, .. } if code == "UNEXPECTED_RESPONSE"));

    let err = plunk.subscribe("a@example.com").await.expect_err("non-bool success must fail");
    assert!(matches!(err, PlunkError::Api { ref code, .. } if code == "UNEXPECTED_RESPONSE"));

    plunk.subscribe("a@example.com").await?;

    let err = plunk
        .unsubscribe("a@example.com")
        .await
        .expect_err("unsubscribe incomplete failure must fail");
    assert!(matches!(err, PlunkError::Api { ref message, .. } if message == "Already unsubscribed"));

    Ok(())
}

#[laravel::test(app = create)]
async fn send_preserves_structured_errors_and_rejects_empty_or_missing_emails(
    app: Application,
) -> laravel::Result<()> {
    let _http = client::fake().with(
        "https://next-api.useplunk.com/v1/send",
        client::sequence()
            .push(client::response().status(422).json(json!({
                "success": false,
                "data": { "emails": "invalid" },
                "error": {
                    "code": "VALIDATION_ERROR",
                    "message": "Invalid recipient",
                    "requestId": "req_422_diag"
                }
            })))
            .push(client::response().status(200).json(json!({
                "success": true,
                "data": {}
            })))
            .push(client::response().status(200).json(json!({
                "success": true,
                "data": { "unexpected": true }
            })))
            .push(client::response().status(200).json(json!({
                "success": true,
                "data": { "emails": [], "timestamp": "2026-12-04T07:00:00Z" }
            }))),
    );

    let plunk = app.resolve::<PlunkClient>().await;
    let req = PlunkSendRequest::new("alice@example.com", "Hi", "<p>Hi</p>");

    let err = plunk.send(&req).await.expect_err("422 with diagnostic data must preserve error");
    assert!(matches!(
        err,
        PlunkError::Api {
            status_code: 422,
            ref code,
            ref request_id,
            ..
        } if code == "VALIDATION_ERROR" && request_id.as_deref() == Some("req_422_diag")
    ));

    let err = plunk.send(&req).await.expect_err("empty data object must fail");
    assert!(matches!(err, PlunkError::Api { ref code, .. } if code == "UNEXPECTED_RESPONSE"));

    let err = plunk.send(&req).await.expect_err("unrelated data object must fail");
    assert!(matches!(err, PlunkError::Api { ref code, .. } if code == "UNEXPECTED_RESPONSE"));

    let err = plunk.send(&req).await.expect_err("empty emails array must fail");
    assert!(matches!(err, PlunkError::Api { ref code, .. } if code == "MISSING_DELIVERY_RESULT"));

    Ok(())
}

#[laravel::test(app = create)]
async fn track_rejects_unrelated_objects_and_contacts_handle_flat_and_subscribed_strictly(
    app: Application,
) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "https://next-api.useplunk.com/v1/track",
            client::sequence()
                .push(client::response().status(200).json(json!({})))
                .push(client::response().status(200).json(json!({
                    "error": { "code": "INVALID_EVENT", "message": "Event rejected" }
                })))
                .push(client::response().status(200).json(json!({
                    "success": true,
                    "data": { "unexpected": "value" }
                })))
                .push(client::response().status(200).json(json!({
                    "success": true,
                    "data": { "event": "user.signed_up" }
                }))),
        )
        .with(
            "https://next-api.useplunk.com/v1/contacts",
            client::sequence()
                .push(client::response().status(200).json(json!({
                    "success": true,
                    "id": "cnt_flat_1",
                    "email": "alice@example.com",
                    "subscribed": true,
                    "data": { "plan": "pro" }
                })))
                .push(client::response().status(200).json(json!({
                    "success": true,
                    "id": "cnt_flat_2",
                    "email": "bob@example.com",
                    "subscribed": false,
                    "data": null
                })))
                .push(client::response().status(200).json(json!({
                    "id": "cnt_flat_3",
                    "email": "carol@example.com",
                    "subscribed": true
                })))
                .push(client::response().status(200).json(json!({
                    "id": "cnt_missing_sub",
                    "email": "dave@example.com"
                })))
                .push(client::response().status(200).json(json!({
                    "id": "cnt_null_sub",
                    "email": "eve@example.com",
                    "subscribed": null
                }))),
        );

    let plunk = app.resolve::<PlunkClient>().await;
    let track_req = PlunkTrackEventRequest::new("user.signed_up", "alice@example.com");

    assert!(plunk.track_event(&track_req).await.is_err());
    let err = plunk.track_event(&track_req).await.expect_err("error object on 200 must fail");
    assert!(matches!(err, PlunkError::Api { ref code, .. } if code == "INVALID_EVENT"));
    assert!(plunk.track_event(&track_req).await.is_err());
    let ok = plunk.track_event(&track_req).await?;
    assert_eq!(ok.event.as_deref(), Some("user.signed_up"));

    let c1 = plunk
        .upsert_contact(&PlunkContactRequest::new("alice@example.com", true))
        .await?;
    assert_eq!(c1.id, "cnt_flat_1");
    assert!(c1.subscribed);
    assert_eq!(c1.data["plan"], "pro");

    let c2 = plunk
        .upsert_contact(&PlunkContactRequest::new("bob@example.com", false))
        .await?;
    assert_eq!(c2.id, "cnt_flat_2");
    assert!(!c2.subscribed);
    assert!(c2.data.is_null());

    let c3 = plunk
        .upsert_contact(&PlunkContactRequest::new("carol@example.com", true))
        .await?;
    assert_eq!(c3.id, "cnt_flat_3");
    assert!(c3.subscribed);

    // Omitted or null `subscribed` must not silently deserialize as `false`.
    assert!(
        plunk
            .upsert_contact(&PlunkContactRequest::new("dave@example.com", true))
            .await
            .is_err()
    );
    assert!(
        plunk
            .upsert_contact(&PlunkContactRequest::new("eve@example.com", true))
            .await
            .is_err()
    );

    Ok(())
}

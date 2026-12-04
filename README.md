# laravel-rust-plunk

Plunk Next HTTP mail transport, transactional client, events, and contacts for **Laravel for Rust** (`laravel-rust >= 0.2.0`).

## Features

- Native `laravel::mail::Transport` (`PlunkTransport`) registered under the `"plunk"` driver — set `MAIL_MAILER=plunk` and every Laravel mailable (`VerificationEmail`, `ResetPasswordEmail`, queued mail, failover mailers) delivers through Plunk Next (`POST /v1/send`).
- Automatic RFC 5322 sender normalization (`"Flavors <hello@flavors.design>"` → `{ "email": "...", "name": "..." }`) so Plunk Next never rejects display-name senders with HTTP 422.
- Automatic `Idempotency-Key` forwarding from `email.id()` so queued mail retries never double-send.
- Safe HTML-escaped `<pre>` fallback (`text_to_html`) for plain-text emails, plus explicit failure on unsupported `cc`/`bcc`/attachments instead of silent data loss.
- Direct `PlunkClient` methods for `send`, `track_event` (`POST /v1/track`), `upsert_contact` (`POST /v1/contacts`), `subscribe`, and `unsubscribe`.
- Self-hosted Plunk support via `PLUNK_API_URL` (strict HTTPS enforcement; opt-in loopback HTTP via `PLUNK_ALLOW_INSECURE_API_URL=true`).
- Redacted `Debug` implementations and `#![forbid(unsafe_code)]`.

## Install

```toml
[dependencies]
laravel-rust-plunk = { git = "https://github.com/kitze/laravel-rust-plunk", tag = "v0.2.0" }
```

Register `PlunkServiceProvider` in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_rust_plunk::PlunkServiceProvider);
    })
```

Then set your environment variables:

```env
MAIL_MAILER=plunk
MAIL_FROM_ADDRESS=hello@example.com
MAIL_FROM_NAME="My App"
PLUNK_SECRET_KEY=sk_...
PLUNK_API_URL=https://next-api.useplunk.com
```

## Configuration

| Variable | Default | Notes |
| --- | --- | --- |
| `PLUNK_SECRET_KEY` | — | Plunk secret API key (`Authorization: Bearer`). |
| `PLUNK_API_URL` | `https://next-api.useplunk.com` | Plunk Next cloud or self-hosted HTTPS API origin. |
| `PLUNK_ALLOW_INSECURE_API_URL` | `false` | Allow `http://` only for loopback hosts in local dev/tests. |
| `PLUNK_TIMEOUT_SECS` | `15` | Request timeout in seconds (`1..=120`). |
| `PLUNK_MAILER_NAME` | `plunk` | Mailer key registered automatically on `config.mail`. |

## License

MIT — see [LICENSE](LICENSE).

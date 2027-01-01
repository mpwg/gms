<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# OpenID Connect for Quick Connect

GMS can use one OpenID Connect provider to approve a media device for an
[existing local account](development.md#account-activation). The client must
support [Quick Connect](../contracts/reference/accounts.md#quick-connect).
These pages only confirm a link or a device. They provide no media portal
and issue no browser API token or administrator session.

## Enable the provider

Set `GMS_PUBLIC_ORIGIN` to the canonical public HTTPS origin, for example
`https://media.example`. Even loopback requires HTTPS for OpenID Connect.
Mount a private, read-only file in the server container and set
`GMS_OIDC_FILE` to its container path, such as `/run/secrets/oidc.json`.
Use at most 16 KiB of JSON with exactly these three string fields.

```json
{
  "issuer": "https://login.example/realm",
  "client_id": "media",
  "client_secret": "replace-with-the-private-client-secret"
}
```

Keep the file outside the checkout. Restart GMS after changes. GMS checks
the file at startup and contacts the provider only when a browser starts
a request. Leave `GMS_OIDC_FILE` unset to disable these routes.

The registered redirect URI must be `{origin}/oidc/callback`, here
`https://media.example/oidc/callback`. The client uses the authorization
code flow with `openid`, PKCE `S256`, `client_secret_basic` and the default
query response (`response_mode=query`). Copy the issuer exactly, including any
trailing slash. Discovery, authorization, signing keys and token exchange
must share the issuer's HTTPS origin.

In the admin console, open **Server** and select **Check discovery and
signing keys**. This checks provider metadata and key retrieval. Complete
a sign-in to verify the client credentials and registered redirect URI.
The console shows only the latest manual result since startup.

GMS contacts the provider over HTTP/1.1 and TLS 1.3 with bundled WebPKI
roots. [rustls-pure 0.15.6](https://docs.rs/rustls-pure/latest/rustls_pure/)
rejects RSA server keys and RSA-signed TLS certificate chains. Its authors report
no external security audit. Server requests reject redirects and allow
10 seconds and 1 MiB per response.

GMS checks the public `Host` and, on form submissions, the browser's
`Origin`. Preserve both at the proxy. Exclude callback query strings,
cookies, authorization headers and form bodies from logs. Route each
attempt to one GMS process.

## Link once and approve each device

1. Open `/oidc/link` on the public GMS origin. Sign in at the provider,
   then enter the existing local username and password on GMS. GMS stores
   the verified issuer and subject (`iss`, `sub`). It never links by email.
   A changed email does not affect the link. A different issuer or subject
   does not inherit it. Only one subject per issuer can link to each account.
2. Start Quick Connect on your device. Open `/oidc/login` in a browser,
   sign in with the linked identity and enter only the six-digit code
   shown on your own device. The device completes sign-in.

Stay in the same browser with cookies enabled (`Secure`, `HttpOnly`,
`SameSite=Lax`). Starting another request in that browser replaces the
current one. Each browser step expires after five minutes in memory.
The device code has its own five-minute lifetime. After cancellation,
expiry or a server restart, start the pending flow again. Completed links
survive restarts. Local password sign-in remains available during a
provider outage.

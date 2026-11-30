# Native app sign-in (plan)

Status: DRAFT (D-139, 2026-12-01). No native code is planned now; this page exists so that no web-first choice blocks a native client later.

## What is reusable and what is not

The JSON API is reusable as it is: the same routes, the same error envelope, the same scopes and the same per-route identity decisions. What a native client cannot use as built:

| Piece | Today (web) | Problem for native |
|---|---|---|
| Session | `__Host-session` cookie set by `POST /auth/sign-in`, idle 12 h, absolute 30 d | a native client has no browser cookie jar policy to rely on; 12 h idle makes a phone sign in daily |
| CSRF | a token derived from the session token, sent with unsafe methods (D-74) | not needed without cookies, and must not be required of a native client |
| Reading ticket | `X-Reader-Ticket: <ticket_id>.<secret>` kept in memory | works unchanged |
| Reader package | one JSON file per open (up to about 100 MiB), rendered by the web renderer | offline reading needs the package stored on the device: allowed only with a policy for read-once books and for revocation |
| Downloads and Kindle | session plus scope | work unchanged |

## Proposed design (to be approved before any code)

1. **Client kind at sign-in.** `POST /auth/sign-in` takes `client: "web" | "native"` (default `web`). For `native` the session token is returned in the response body and is sent as `Authorization: Bearer <token>`; no cookie is set and no CSRF token is issued. The server stores the token's SHA-256 only, as it does today.
2. **Same session table, a kind column.** A native session has its own limits: idle 30 days, absolute 180 days (my proposal; the web's stay 12 h and 30 d). `TOTP` is checked at sign-in exactly as for the web (the pending-session step is unchanged).
3. **Gateway.** `authorize` accepts either the cookie (with CSRF) or the bearer token (without); the stamped `X-User-Id` and scopes are the same. A bearer token in a cookie-less request never needs an `Origin` check; a request that carries both is refused.
4. **Device list.** `GET /me/sessions` lists the user's sessions (kind, created, last used, a device label the client sends) and `DELETE /me/sessions/{id}` revokes one; admin disable and password change revoke all, as now.
5. **Refresh.** No separate refresh token: a native session is a long-lived opaque token that rotates when used after a day (the response carries the new token; the old one stays valid for 5 minutes so a lost response is not a sign-out). A stolen token is cut off by the device list, a password change or an admin action.
6. **Storage on the device.** The token lives in the platform's secure store (Keychain or Keystore), never in logs; the app asks for the screen lock before showing the library (the app's own choice).
7. **Offline reading (later, separate decision).** The package would be stored encrypted on the device with the ticket's version and expiry; read-once books are never stored; an unpublish or a revoked grant removes the package at the next contact. This needs its own requirements and is not designed here.

## Open points for the owner (ask when native work is scheduled)

- Native session lifetimes (idle 30 d and absolute 180 d proposed).
- Whether offline reading is wanted at all, and for which books.
- Which platforms (Android first is assumed) and whether a store release is planned (store review brings its own privacy rules).
- Push notifications: none planned; mail stays the only channel.

## What the web build must keep true meanwhile

No route may read the session from anywhere but the gateway's stamped headers; no route may depend on cookies for its own meaning; every sign-in reply keeps its session information in one place so a second client kind adds a branch, not a rewrite.

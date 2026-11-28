# Gate and CI waivers

Status: DRAFT

Kept from v1; the six-service rewrite adds no waiver. A waiver is a dated, owned, expiring exception (expiry at most 30 days). Expired waivers fail the plan check at the next gate. A lint suppression in code needs a matching unexpired entry here (INV-PLT-014); a function above the shape caps needs one too (INV-PLT-012, D-19).

| Date | Gate/Check | What is waived | Why | Owner | Expires | Resolution |
|---|---|---|---|---|---|---|
| 2026-11-20 | Q5 deny (licenses) | `deny.toml` allow list gains `0BSD` and `CDLA-Permissive-2.0` | `lettre` with rustls needs `quoted_printable` (0BSD) and `webpki-roots` (CDLA-Permissive-2.0); both permissive | owner | 2026-12-20 | permanent by D-103; delete this row once the plan check no longer needs it |
| 2026-11-29 | Q5 deny (licenses) | `deny.toml` gains MPL-2.0 exceptions for exactly `cssparser` and `dtoa-short` (not a global allow) | `ammonia` (D-119) depends on `cssparser` 0.38, which depends on `dtoa-short` 0.3.5; MPL-2.0 is file-level copyleft and AGPL-compatible | owner | 2026-12-29 | permanent by D-120; delete this row once the plan check no longer needs it |

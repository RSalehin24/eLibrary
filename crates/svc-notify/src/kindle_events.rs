//! Stores one `kindle.requested` event (catalog, version 1) as a queued Kindle delivery. The
//! event carries ids only; the address is read from identity when the mail is sent. Events of
//! other types and payloads we cannot read are skipped, and a repeated event changes nothing.

use platform_time::Instant;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::puller::{Event, PullError, text};

const KINDLE_EVENT: &str = "kindle.requested";

/// The ids a delivery needs.
struct Request {
    event_id: Uuid,
    id: Uuid,
    user_id: Uuid,
    book_id: Uuid,
    version_id: Uuid,
    address_index: i32,
}

/// Inserts the delivery an event asks for; returns how many rows were added (0 or 1).
pub(crate) async fn insert(
    connection: &mut PgConnection,
    now: Instant,
    event: &Event,
) -> Result<usize, PullError> {
    let Some(request) = request_of(event) else {
        return Ok(0);
    };
    let done = sqlx::query(
        "insert into kindle_deliveries (id, event_id, user_id, book_id, version_id, address_index,
                                        state, attempts, next_attempt_at, next_report_at,
                                        created_at, updated_at)
         values ($1, $2, $3, $4, $5, $6, 'queued', 0, to_timestamp($7), to_timestamp($7),
                 to_timestamp($7), to_timestamp($7))
         on conflict do nothing",
    )
    .bind(request.id)
    .bind(request.event_id)
    .bind(request.user_id)
    .bind(request.book_id)
    .bind(request.version_id)
    .bind(request.address_index)
    .bind(now.unix_seconds())
    .execute(connection)
    .await?;
    Ok(usize::try_from(done.rows_affected()).unwrap_or(0))
}

fn request_of(event: &Event) -> Option<Request> {
    if event.kind != KINDLE_EVENT || event.v != 1 {
        return None;
    }
    let payload = &event.payload;
    let index = payload.get("address_index")?.as_i64()?;
    Some(Request {
        event_id: Uuid::parse_str(&event.id).ok()?,
        id: uuid_field(payload, "request_id")?,
        user_id: uuid_field(payload, "user_id")?,
        book_id: uuid_field(payload, "book_id")?,
        version_id: uuid_field(payload, "version_id")?,
        address_index: i32::try_from(index).ok().filter(|index| *index >= 0)?,
    })
}

fn uuid_field(payload: &serde_json::Value, key: &str) -> Option<Uuid> {
    Uuid::parse_str(text(payload, key)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "00000000-0000-7000-8000-000000000001";

    fn event(kind: &str, v: i64, index: &serde_json::Value) -> Event {
        Event {
            id: ID.to_owned(),
            kind: kind.to_owned(),
            v,
            payload: json!({"request_id": ID, "user_id": ID, "book_id": ID, "version_id": ID,
                            "address_index": index}),
        }
    }

    #[test]
    fn a_well_formed_event_is_read() {
        assert!(request_of(&event("kindle.requested", 1, &json!(0))).is_some());
        assert!(request_of(&event("kindle.requested", 1, &json!(4))).is_some());
    }

    #[test]
    fn other_types_versions_and_bad_indexes_are_skipped() {
        assert!(request_of(&event("book.published", 1, &json!(0))).is_none());
        assert!(request_of(&event("kindle.requested", 2, &json!(0))).is_none());
        assert!(request_of(&event("kindle.requested", 1, &json!(-1))).is_none());
        assert!(request_of(&event("kindle.requested", 1, &json!("0"))).is_none());
        assert!(request_of(&event("kindle.requested", 1, &json!(1.5))).is_none());
        assert!(request_of(&event("kindle.requested", 1, &json!(3_000_000_000_i64))).is_none());
    }

    #[test]
    fn a_missing_or_bad_id_is_skipped() {
        let mut broken = event("kindle.requested", 1, &json!(0));
        broken.payload = json!({"request_id": "nope", "user_id": ID, "book_id": ID,
                                "version_id": ID, "address_index": 0});
        assert!(request_of(&broken).is_none());
    }
}

//! The request state machine (state machines section 1) as a pure function: from the current
//! status and outcome and an event, the next status and outcome, or the events that would have
//! been allowed. No database, no clock. The SQL side is `requests.rs`.

/// Where the work is (`requests.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    AwaitingCredential,
    NeedsReview,
    Done,
    Failed,
    Cancelled,
}

const STATUSES: [(Status, &str); 7] = [
    (Status::Queued, "queued"),
    (Status::Running, "running"),
    (Status::AwaitingCredential, "awaiting_credential"),
    (Status::NeedsReview, "needs_review"),
    (Status::Done, "done"),
    (Status::Failed, "failed"),
    (Status::Cancelled, "cancelled"),
];

impl Status {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        STATUSES
            .iter()
            .find(|(status, _)| *status == self)
            .map_or("", |(_, name)| name)
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        STATUSES
            .iter()
            .find(|(_, name)| *name == text)
            .map(|(status, _)| *status)
    }

    /// Counts toward the one active request per source URL.
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::AwaitingCredential | Self::NeedsReview
        )
    }
}

/// What happened to the book build (`requests.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Built,
    NeedsReview,
    Duplicate,
    Failed,
    Published,
}

const OUTCOMES: [(Outcome, &str); 5] = [
    (Outcome::Built, "built"),
    (Outcome::NeedsReview, "needs_review"),
    (Outcome::Duplicate, "duplicate"),
    (Outcome::Failed, "failed"),
    (Outcome::Published, "published"),
];

impl Outcome {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        OUTCOMES
            .iter()
            .find(|(outcome, _)| *outcome == self)
            .map_or("", |(_, name)| name)
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        OUTCOMES
            .iter()
            .find(|(_, name)| *name == text)
            .map(|(outcome, _)| *outcome)
    }
}

/// What can happen to a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A job of the request was claimed.
    Claimed,
    /// A retryable or rate-limited error with attempts left; the job is queued again.
    RetryLater,
    /// A step succeeded and the next job was inserted.
    StepDone,
    AuthRequired,
    CredentialRestored,
    /// Review items or an unclear duplicate need a person.
    NeedsReview,
    /// A permanent error, or the attempts ran out.
    Failed,
    /// The build gate passed.
    Built,
    /// Catalog accepted the publish call.
    Published,
    /// Catalog refused the publish call with a 4xx.
    CatalogRejected,
    /// A review item was resolved.
    ReviewResolved,
    ConfirmDuplicate,
    /// Duplicate review: `create_new` or `create_as_new_edition`.
    CreateNew,
    /// The operator asked to cancel; a running request only gets its flag.
    CancelRequested,
    /// A running request honored the flag.
    CancelHonored,
    Retry,
    Reprocess,
    Discard,
}

const EVENTS: [(Event, &str); 18] = [
    (Event::Claimed, "claimed"),
    (Event::RetryLater, "retry_later"),
    (Event::StepDone, "step_done"),
    (Event::AuthRequired, "auth_required"),
    (Event::CredentialRestored, "credential_restored"),
    (Event::NeedsReview, "needs_review"),
    (Event::Failed, "failed"),
    (Event::Built, "built"),
    (Event::Published, "published"),
    (Event::CatalogRejected, "catalog_rejected"),
    (Event::ReviewResolved, "review_resolved"),
    (Event::ConfirmDuplicate, "confirm_duplicate"),
    (Event::CreateNew, "create_new"),
    (Event::CancelRequested, "cancel_requested"),
    (Event::CancelHonored, "cancel_honored"),
    (Event::Retry, "retry"),
    (Event::Reprocess, "reprocess"),
    (Event::Discard, "discard"),
];

impl Event {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        EVENTS
            .iter()
            .find(|(event, _)| *event == self)
            .map_or("", |(_, name)| name)
    }

    /// The previous error no longer describes the request.
    #[must_use]
    pub fn clears_error(self) -> bool {
        matches!(
            self,
            Self::StepDone
                | Self::Built
                | Self::Published
                | Self::ReviewResolved
                | Self::CreateNew
                | Self::CredentialRestored
                | Self::Retry
                | Self::Reprocess
        )
    }
}

/// The part of a request the state machine looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub status: Status,
    pub outcome: Option<Outcome>,
    /// A discarded request is cancelled for good: it cannot be retried.
    pub discarded: bool,
}

/// What an event does to the outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Out {
    Keep,
    Clear,
    Set(Outcome),
}

/// One row of the transition table: the statuses an event may start from (a `Done` row names
/// the outcomes it applies to; an empty list means any) and what it does.
struct Rule {
    event: Event,
    from: &'static [(Status, &'static [Outcome])],
    to: Status,
    out: Out,
    /// `Some` sets or clears `cancel_requested`.
    cancel_flag: Option<bool>,
    discards: bool,
}

const fn rule(
    event: Event,
    from: &'static [(Status, &'static [Outcome])],
    to: (Status, Out),
) -> Rule {
    Rule {
        event,
        from,
        to: to.0,
        out: to.1,
        cancel_flag: None,
        discards: false,
    }
}

const RUNNING: &[(Status, &[Outcome])] = &[(Status::Running, &[])];
const REVIEW: &[(Status, &[Outcome])] = &[(Status::NeedsReview, &[])];
const RESTARTABLE: &[(Status, &[Outcome])] = &[
    (Status::Failed, &[]),
    (Status::AwaitingCredential, &[]),
    (Status::Cancelled, &[]),
];
const CANCELLABLE: &[(Status, &[Outcome])] = &[
    (Status::Queued, &[]),
    (Status::AwaitingCredential, &[]),
    (Status::NeedsReview, &[]),
];
const REPROCESSABLE: &[(Status, &[Outcome])] = &[
    (Status::NeedsReview, &[]),
    (Status::Failed, &[]),
    (
        Status::Done,
        &[Outcome::Built, Outcome::Duplicate, Outcome::Published],
    ),
];
const DISCARDABLE: &[(Status, &[Outcome])] = &[
    (Status::Failed, &[]),
    (Status::Cancelled, &[]),
    (Status::NeedsReview, &[]),
    (Status::Done, &[Outcome::Duplicate]),
];

const QUEUED: (Status, Out) = (Status::Queued, Out::Clear);
const HELD: (Status, Out) = (Status::NeedsReview, Out::Set(Outcome::NeedsReview));

const RULES: [Rule; 18] = [
    rule(
        Event::Claimed,
        &[(Status::Queued, &[])],
        (Status::Running, Out::Clear),
    ),
    rule(Event::RetryLater, RUNNING, QUEUED),
    rule(Event::StepDone, RUNNING, QUEUED),
    rule(
        Event::AuthRequired,
        RUNNING,
        (Status::AwaitingCredential, Out::Clear),
    ),
    rule(
        Event::CredentialRestored,
        &[(Status::AwaitingCredential, &[])],
        QUEUED,
    ),
    rule(Event::NeedsReview, RUNNING, HELD),
    rule(Event::CatalogRejected, RUNNING, HELD),
    rule(
        Event::Failed,
        RUNNING,
        (Status::Failed, Out::Set(Outcome::Failed)),
    ),
    rule(
        Event::Built,
        RUNNING,
        (Status::Running, Out::Set(Outcome::Built)),
    ),
    rule(
        Event::Published,
        RUNNING,
        (Status::Done, Out::Set(Outcome::Published)),
    ),
    rule(Event::ReviewResolved, REVIEW, QUEUED),
    rule(Event::CreateNew, REVIEW, QUEUED),
    rule(
        Event::ConfirmDuplicate,
        REVIEW,
        (Status::Done, Out::Set(Outcome::Duplicate)),
    ),
    // A running request only gets the flag; it honors it between steps.
    Rule {
        cancel_flag: Some(true),
        ..rule(
            Event::CancelRequested,
            RUNNING,
            (Status::Running, Out::Keep),
        )
    },
    Rule {
        cancel_flag: Some(true),
        ..rule(
            Event::CancelRequested,
            CANCELLABLE,
            (Status::Cancelled, Out::Clear),
        )
    },
    Rule {
        cancel_flag: Some(true),
        ..rule(
            Event::CancelHonored,
            RUNNING,
            (Status::Cancelled, Out::Clear),
        )
    },
    Rule {
        cancel_flag: Some(false),
        ..rule(Event::Retry, RESTARTABLE, QUEUED)
    },
    Rule {
        cancel_flag: Some(false),
        ..rule(Event::Reprocess, REPROCESSABLE, QUEUED)
    },
];

const DISCARD: Rule = Rule {
    discards: true,
    ..rule(Event::Discard, DISCARDABLE, (Status::Cancelled, Out::Clear))
};

/// What the event changes: the new state, and the cancel flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Next {
    pub snapshot: Snapshot,
    /// `Some` sets or clears `cancel_requested`; `None` leaves it.
    pub cancel_flag: Option<bool>,
}

fn applies(rule: &Rule, from: Snapshot) -> bool {
    rule.from.iter().any(|(status, outcomes)| {
        *status == from.status
            && (outcomes.is_empty() || from.outcome.is_some_and(|o| outcomes.contains(&o)))
    })
}

/// The next state, or `None` when the event is not allowed from `from`. A discarded request
/// allows nothing but a repeated discard.
#[must_use]
pub fn next(from: Snapshot, event: Event) -> Option<Next> {
    if from.discarded && event != Event::Discard {
        return None;
    }
    let found = RULES
        .iter()
        .chain(std::iter::once(&DISCARD))
        .find(|rule| rule.event == event && applies(rule, from))?;
    let outcome = match found.out {
        Out::Keep => from.outcome,
        Out::Clear => None,
        Out::Set(outcome) => Some(outcome),
    };
    Some(Next {
        snapshot: Snapshot {
            status: found.to,
            outcome,
            discarded: found.discards,
        },
        cancel_flag: found.cancel_flag,
    })
}

/// The names of the events allowed from `from` (the `details.allowed` of a 409).
#[must_use]
pub fn allowed(from: Snapshot) -> Vec<&'static str> {
    EVENTS
        .iter()
        .filter(|(event, _)| next(from, *event).is_some())
        .map(|(_, name)| *name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Status; 7] = [
        Status::Queued,
        Status::Running,
        Status::AwaitingCredential,
        Status::NeedsReview,
        Status::Done,
        Status::Failed,
        Status::Cancelled,
    ];

    fn snap(status: Status, outcome: Option<Outcome>) -> Snapshot {
        Snapshot {
            status,
            outcome,
            discarded: false,
        }
    }

    fn go(
        status: Status,
        outcome: Option<Outcome>,
        event: Event,
    ) -> Option<(Status, Option<Outcome>)> {
        next(snap(status, outcome), event).map(|n| (n.snapshot.status, n.snapshot.outcome))
    }

    #[test]
    fn names_round_trip() {
        let statuses = STATUSES
            .iter()
            .all(|(status, name)| Status::parse(name) == Some(*status) && status.as_str() == *name);
        let outcomes = OUTCOMES
            .iter()
            .all(|(outcome, name)| Outcome::parse(name) == Some(*outcome));
        assert!(statuses && outcomes);
        assert_eq!(Status::parse("nope"), None);
    }

    #[test]
    fn the_happy_path_ends_published() {
        assert_eq!(
            go(Status::Queued, None, Event::Claimed),
            Some((Status::Running, None))
        );
        assert_eq!(
            go(Status::Running, None, Event::StepDone),
            Some((Status::Queued, None))
        );
        assert_eq!(
            go(Status::Running, None, Event::Built),
            Some((Status::Running, Some(Outcome::Built)))
        );
        assert_eq!(
            go(Status::Running, Some(Outcome::Built), Event::Published),
            Some((Status::Done, Some(Outcome::Published)))
        );
    }

    #[test]
    fn no_event_leaves_done_published_except_reprocess() {
        let from = snap(Status::Done, Some(Outcome::Published));
        assert_eq!(allowed(from), vec!["reprocess"]);
    }

    #[test]
    fn cancel_is_refused_once_done() {
        assert!(
            go(
                Status::Done,
                Some(Outcome::Published),
                Event::CancelRequested
            )
            .is_none()
        );
        assert!(
            go(
                Status::Done,
                Some(Outcome::Duplicate),
                Event::CancelRequested
            )
            .is_none()
        );
    }

    #[test]
    fn a_running_request_only_gets_the_flag() {
        let moved = next(snap(Status::Running, None), Event::CancelRequested);
        assert_eq!(
            moved.map(|n| (n.snapshot.status, n.cancel_flag)),
            Some((Status::Running, Some(true)))
        );
        assert_eq!(
            go(Status::Running, None, Event::CancelHonored),
            Some((Status::Cancelled, None))
        );
    }

    #[test]
    fn a_discarded_request_cannot_be_retried() {
        let discarded = Snapshot {
            status: Status::Cancelled,
            outcome: None,
            discarded: true,
        };
        assert!(next(discarded, Event::Retry).is_none());
        assert!(next(snap(Status::Cancelled, None), Event::Retry).is_some());
        let moved = next(snap(Status::Failed, Some(Outcome::Failed)), Event::Discard);
        assert_eq!(moved.map(|n| n.snapshot.discarded), Some(true));
    }

    #[test]
    fn retry_and_reprocess_clear_the_outcome_and_the_flag() {
        let from = snap(Status::Failed, Some(Outcome::Failed));
        let result = [Event::Retry, Event::Reprocess]
            .map(|event| next(from, event).map(|n| (n.snapshot.outcome, n.cancel_flag)));
        assert_eq!(result, [Some((None, Some(false))); 2]);
    }

    #[test]
    fn a_duplicate_review_has_three_ways_out() {
        let from = snap(Status::NeedsReview, Some(Outcome::NeedsReview));
        assert_eq!(
            go(from.status, from.outcome, Event::ConfirmDuplicate),
            Some((Status::Done, Some(Outcome::Duplicate)))
        );
        assert_eq!(
            go(from.status, from.outcome, Event::CreateNew),
            Some((Status::Queued, None))
        );
        assert_eq!(
            go(from.status, from.outcome, Event::Discard),
            Some((Status::Cancelled, None))
        );
    }

    fn list_agrees(from: Snapshot) -> bool {
        let names = allowed(from);
        EVENTS
            .iter()
            .all(|(event, name)| names.contains(name) == next(from, *event).is_some())
    }

    #[test]
    fn the_allowed_list_matches_next() {
        assert!(ALL.iter().all(|status| list_agrees(snap(*status, None))));
    }
}

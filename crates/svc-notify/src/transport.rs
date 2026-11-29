//! How a mail leaves the service: a trait with an SMTP implementation (`smtp`) and an in-memory
//! sink for dev and tests. A failure carries only a class, never an address or a link.

use std::future::Future;
use std::sync::{Arc, Mutex};

/// One mail, fully rendered. Lives in memory only for the duration of one send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingMail {
    pub to: String,
    pub subject: String,
    pub text: String,
}

/// One Kindle mail: a short note and the EPUB as the only attachment. The bytes live in memory
/// for the duration of one send (REQ-NTF-007).
#[derive(Clone, PartialEq, Eq)]
pub struct KindleMail {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub filename: String,
    pub epub: Vec<u8>,
}

impl std::fmt::Debug for KindleMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KindleMail")
            .field("attachment_bytes", &self.epub.len())
            .finish_non_exhaustive()
    }
}

/// Why a send failed; the class decides whether it is retried (REQ-NTF-008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// Worth trying again later (connection, timeout, 4xx).
    Retryable,
    /// Never worth retrying (bad address, 5xx rejection).
    Permanent,
}

/// Sends mails. Implementations must apply their own timeout.
pub trait MailTransport: Send + Sync {
    fn send(&self, mail: &OutgoingMail) -> impl Future<Output = Result<(), SendError>> + Send;

    /// Sends a mail with one EPUB attached; takes the mail so the file is never copied.
    fn send_kindle(&self, mail: KindleMail) -> impl Future<Output = Result<(), SendError>> + Send;
}

/// Keeps every mail in memory; for dev and tests. It can be told to fail.
#[derive(Debug, Clone, Default)]
pub struct SinkTransport {
    sent: Arc<Mutex<Vec<OutgoingMail>>>,
    kindle: Arc<Mutex<Vec<KindleMail>>>,
    failure: Arc<Mutex<Option<SendError>>>,
}

impl SinkTransport {
    /// Every mail accepted so far.
    #[must_use]
    pub fn sent(&self) -> Vec<OutgoingMail> {
        self.sent
            .lock()
            .map_or_else(|_| Vec::new(), |list| list.clone())
    }

    /// Every Kindle mail accepted so far.
    #[must_use]
    pub fn sent_kindle(&self) -> Vec<KindleMail> {
        self.kindle
            .lock()
            .map_or_else(|_| Vec::new(), |list| list.clone())
    }

    /// Makes the next sends fail with `error` (`None` to succeed again).
    pub fn fail_with(&self, error: Option<SendError>) {
        set(&self.failure, error);
    }
}

fn set(slot: &Mutex<Option<SendError>>, error: Option<SendError>) {
    match slot.lock() {
        Ok(mut guard) => *guard = error,
        Err(poisoned) => *poisoned.into_inner() = error,
    }
}

fn record(list: &Mutex<Vec<OutgoingMail>>, mail: &OutgoingMail) {
    match list.lock() {
        Ok(mut guard) => guard.push(mail.clone()),
        Err(poisoned) => poisoned.into_inner().push(mail.clone()),
    }
}

impl SinkTransport {
    fn deliver(&self, mail: &OutgoingMail) -> Result<(), SendError> {
        let failure = self.failure.lock().map_or(None, |slot| *slot);
        failure
            .map_or(Ok(()), Err)
            .inspect(|()| record(&self.sent, mail))
    }
}

fn record_owned(list: &Mutex<Vec<KindleMail>>, mail: KindleMail) {
    match list.lock() {
        Ok(mut guard) => guard.push(mail),
        Err(poisoned) => poisoned.into_inner().push(mail),
    }
}

impl SinkTransport {
    fn deliver_kindle(&self, mail: KindleMail) -> Result<(), SendError> {
        let failure = self.failure.lock().map_or(None, |slot| *slot);
        failure
            .map_or(Ok(()), Err)
            .inspect(|()| record_owned(&self.kindle, mail))
    }
}

impl MailTransport for SinkTransport {
    fn send(&self, mail: &OutgoingMail) -> impl Future<Output = Result<(), SendError>> + Send {
        std::future::ready(self.deliver(mail))
    }

    fn send_kindle(&self, mail: KindleMail) -> impl Future<Output = Result<(), SendError>> + Send {
        std::future::ready(self.deliver_kindle(mail))
    }
}

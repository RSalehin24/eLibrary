//! Host commands of identity: run on the host by someone with host access, never over HTTP
//! (REQ-IDN-032, INV-IDN-032). `seed-first-admin` creates the first administrator without a
//! password and returns a one-time setup link instead.

use domain_credentials::Email;
use domain_text::DisplayText;
use platform_random::{OsRandom, uuid_v7};
use platform_time::Instant;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::admin_change::Request;
use crate::links::{LinkError, Purpose, issue_for_host};

/// Key of the transaction-level advisory lock that keeps two seed runs apart.
const SEED_LOCK: i64 = 0x6964_6e5f_7365_6564;

/// The audit actor of every host command run.
pub const HOST_ACTOR: &str = "host:seed-first-admin";

/// The checked arguments of `seed-first-admin`.
pub struct SeedRequest {
    pub email: Email,
    pub display_name: DisplayText,
    pub language: &'static str,
}

/// The run failed for a reason outside the checks; nothing was committed.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    #[error("could not create the setup link: {0}")]
    Link(String),
}

impl From<LinkError> for SeedError {
    fn from(error: LinkError) -> Self {
        Self::Link(error.to_string())
    }
}

impl From<platform_random::RandomError> for SeedError {
    fn from(error: platform_random::RandomError) -> Self {
        Self::Link(error.to_string())
    }
}

/// How a run ended, apart from infrastructure failures.
#[derive(Debug, PartialEq, Eq)]
pub enum SeedOutcome {
    /// Dry run: nothing was written; an apply run would create this account.
    Planned,
    /// The admin exists in the `invited` state; the token is the one-time setup link's secret.
    Created { user: Uuid, token: String },
    /// An admin account already exists (in any state): the command refuses.
    AdminExists,
    /// The address already has an account.
    EmailTaken,
}

async fn admin_exists(connection: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select exists (select 1 from users where role = 'admin')")
        .fetch_one(connection)
        .await
}

async fn email_taken(connection: &mut PgConnection, email: &Email) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select exists (select 1 from users where lower(email) = lower($1))")
        .bind(email.as_str())
        .fetch_one(connection)
        .await
}

/// The dry-run answer: what an apply run would find, with nothing written.
async fn plan(connection: &mut PgConnection, email: &Email) -> Result<SeedOutcome, sqlx::Error> {
    Ok(if admin_exists(connection).await? {
        SeedOutcome::AdminExists
    } else if email_taken(connection, email).await? {
        SeedOutcome::EmailTaken
    } else {
        SeedOutcome::Planned
    })
}

/// Creates the first admin once. Without `apply` it only checks and reports.
///
/// # Errors
/// The database, randomness or link storage failed; nothing is committed then.
pub async fn seed_first_admin(
    pool: &PgPool,
    now: Instant,
    args: &SeedArgs,
) -> Result<SeedOutcome, SeedError> {
    let SeedArgs { request, apply } = args;
    let apply = *apply;
    if !apply {
        let mut connection = pool.acquire().await?;
        return Ok(plan(&mut connection, &request.email).await?);
    }
    let mut transaction = pool.begin().await?;
    // why: the lock makes the check and the insert one step even for two parallel runs.
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(SEED_LOCK)
        .execute(&mut *transaction)
        .await?;
    match plan(&mut transaction, &request.email).await? {
        SeedOutcome::Planned => {}
        refused @ (SeedOutcome::Created { .. }
        | SeedOutcome::AdminExists
        | SeedOutcome::EmailTaken) => return Ok(refused),
    }
    let created = create_admin(&mut transaction, (pool, now), request).await?;
    transaction.commit().await?;
    Ok(created)
}

/// Inserts the invited admin, its setup link and the audit row in the caller's transaction.
async fn create_admin(
    connection: &mut PgConnection,
    context: (&PgPool, Instant),
    request: &SeedRequest,
) -> Result<SeedOutcome, SeedError> {
    let (pool, now) = context;
    let user = uuid_v7(now.unix_millis(), &OsRandom)?;
    insert_admin(connection, now, (user, request)).await?;
    let link = Request {
        pool,
        now,
        actor: user,
        target: user,
    };
    let token = issue_for_host(connection, link, Purpose::Invite).await?;
    record(connection, now, user).await?;
    Ok(SeedOutcome::Created { user, token })
}

async fn insert_admin(
    connection: &mut PgConnection,
    now: Instant,
    account: (Uuid, &SeedRequest),
) -> Result<(), sqlx::Error> {
    let (id, request) = account;
    sqlx::query(
        "insert into users (id, email, display_name, language, status, role, totp_required, created_at, updated_at)
         values ($1, $2, $3, $4, 'invited', 'admin', true, $5, $5)",
    )
    .bind(id)
    .bind(request.email.as_str())
    .bind(request.display_name.as_str())
    .bind(request.language)
    .bind(now.to_offset_date_time())
    .execute(connection)
    .await
    .map(drop)
}

async fn record(
    connection: &mut PgConnection,
    now: Instant,
    user: Uuid,
) -> Result<(), sqlx::Error> {
    let subject = contracts_ids::UserId::from_uuid(user).to_string();
    let entry = crate::audit::AuditEntry {
        at: now,
        actor: HOST_ACTOR,
        subject: Some(&subject),
        action: "first_admin_seeded",
        address: None,
    };
    crate::audit::record(connection, entry).await
}

/// What the command line asked for.
pub struct SeedArgs {
    pub request: SeedRequest,
    pub apply: bool,
}

/// The command line was not understood; the text says what to fix.
#[derive(Debug, PartialEq, Eq)]
pub struct Usage(pub &'static str);

/// The flags as read, before the address and name are checked.
struct Flags<'a> {
    email: Option<&'a String>,
    name: Option<&'a String>,
    language: &'static str,
    apply: bool,
}

fn language(value: Option<&String>) -> Result<&'static str, Usage> {
    match value.map(String::as_str) {
        Some("bn") => Ok("bn"),
        Some("en") => Ok("en"),
        _ => Err(Usage("--language is bn or en")),
    }
}

fn read_flags(args: &[String]) -> Result<Flags<'_>, Usage> {
    let mut flags = Flags {
        email: None,
        name: None,
        language: "bn",
        apply: false,
    };
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        match flag.as_str() {
            "--apply" => flags.apply = true,
            "--email" => flags.email = Some(rest.next().ok_or(Usage("--email needs a value"))?),
            "--name" => flags.name = Some(rest.next().ok_or(Usage("--name needs a value"))?),
            "--language" => flags.language = language(rest.next())?,
            _ => return Err(Usage("unknown argument")),
        }
    }
    Ok(flags)
}

/// Reads `--email <address> [--name <text>] [--language bn|en] [--apply]`.
///
/// # Errors
/// [`Usage`] for an unknown flag, a missing value, a bad address or language.
pub fn parse_seed_args(args: &[String]) -> Result<SeedArgs, Usage> {
    let flags = read_flags(args)?;
    let email = flags.email.ok_or(Usage("--email is required"))?;
    let email = Email::parse(email).map_err(|_| Usage("--email is not a valid address"))?;
    let display_name = DisplayText::new(flags.name.map_or("Administrator", String::as_str));
    if display_name.as_str().is_empty() || display_name.as_str().chars().count() > 100 {
        return Err(Usage("--name must be 1 to 100 characters"));
    }
    let request = SeedRequest {
        email,
        display_name,
        language: flags.language,
    };
    Ok(SeedArgs {
        request,
        apply: flags.apply,
    })
}

#[cfg(test)]
mod tests {
    use super::{Usage, parse_seed_args};

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn defaults_to_a_dry_run() {
        let parsed = parse_seed_args(&args(&["--email", "Owner@Example.org"]));
        assert!(parsed.is_ok_and(|parsed| !parsed.apply
            && parsed.request.email.as_str() == "owner@example.org"
            && parsed.request.language == "bn"));
    }

    #[test]
    fn apply_is_explicit() {
        let parsed = parse_seed_args(&args(&["--email", "a@example.org", "--apply"]));
        assert!(parsed.is_ok_and(|parsed| parsed.apply));
    }

    #[test]
    fn refuses_what_it_does_not_understand() {
        let bad = [
            args(&[]),
            args(&["--email"]),
            args(&["--email", "not-an-address"]),
            args(&["--email", "a@example.org", "--password", "x"]),
            args(&["--email", "a@example.org", "--language", "fr"]),
        ];
        assert!(
            bad.iter()
                .all(|case| matches!(parse_seed_args(case), Err(Usage(_))))
        );
    }
}

//! The `seed-first-admin` command line: connects like the service does, runs the command and
//! prints the plan or the one-time setup link on stdout (never to the JSON log).

use std::io::Write;

use platform_config::{ConfigError, DatabaseConfig, EnvSource, PublicOrigin};
use platform_db::{DbError, connect, ensure_schema_current};
use platform_time::{Clock, SystemClock};

use crate::MIGRATIONS;
use crate::host_commands::{
    SeedArgs, SeedError, SeedOutcome, Usage, parse_seed_args, seed_first_admin,
};

/// The command name as typed after the binary.
pub const SEED_COMMAND: &str = "seed-first-admin";

/// Why the command did not complete; the text is printed on stderr.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error(
        "usage: {SEED_COMMAND} --email <address> [--name <text>] [--language bn|en] [--apply]: {0}"
    )]
    Usage(&'static str),
    #[error("configuration: {0}")]
    Config(#[from] ConfigError),
    #[error("database: {0}")]
    Database(#[from] DbError),
    #[error("{0}")]
    Seed(#[from] SeedError),
    #[error("could not write the result: {0}")]
    Output(#[from] std::io::Error),
    #[error("an admin account already exists; nothing was changed")]
    AdminExists,
    #[error("that address already has an account; nothing was changed")]
    EmailTaken,
}

impl From<Usage> for CommandError {
    fn from(usage: Usage) -> Self {
        Self::Usage(usage.0)
    }
}

/// Runs `seed-first-admin` with the arguments after the command name.
///
/// # Errors
/// [`CommandError`] for bad arguments or settings, a failed check or a database failure.
pub async fn run_seed_first_admin(args: &[String]) -> Result<(), CommandError> {
    let parsed = parse_seed_args(args)?;
    let origin = PublicOrigin::load(&EnvSource)?;
    let pool = connect(&DatabaseConfig::load(&EnvSource)?).await?;
    ensure_schema_current(&pool, &MIGRATIONS).await?;
    let outcome = seed_first_admin(&pool, SystemClock.now(), &parsed).await?;
    report(&mut std::io::stdout(), &origin, (&parsed, outcome))
}

/// Writes the plan or the one-time link; the token goes to the output only, never to the log.
fn report(
    out: &mut impl Write,
    origin: &PublicOrigin,
    result: (&SeedArgs, SeedOutcome),
) -> Result<(), CommandError> {
    let (parsed, outcome) = result;
    match outcome {
        SeedOutcome::AdminExists => Err(CommandError::AdminExists),
        SeedOutcome::EmailTaken => Err(CommandError::EmailTaken),
        SeedOutcome::Planned => {
            writeln!(
                out,
                "dry run: would create admin {} (language {}) with no password and print a one-time setup link valid for 7 days; run again with --apply",
                parsed.request.email.as_str(),
                parsed.request.language
            )?;
            Ok(())
        }
        SeedOutcome::Created { token, .. } => {
            let link = origin.url(&format!("/accept-invite?token={token}"));
            writeln!(
                out,
                "admin created. Open this one-time link (valid 7 days), set a password, then enrol TOTP:\n{link}"
            )?;
            Ok(())
        }
    }
}

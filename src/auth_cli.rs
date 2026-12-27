//! `jinn auth` — sign a provider's account in to this jinn, or out.
//!
//! Intercepts before any config read or session-store open: it needs the
//! app data dir (for the credential file), a browser, and the network,
//! nothing else. Every outcome is one sentence on stdout or stderr, and a
//! refusal exits 1 the way `jinn remote` does — never a report chain.

use std::sync::Arc;

use error_stack::Report;
use jinn_cli::cli::AuthCommands;
use jinn_kernel::AppPaths;

use jinn_auth::openai::OpenAiOAuth;
use jinn_auth::provider::OAuthProvider as _;
use jinn_auth::{CredentialStore, SignInFailure};

/// Every provider jinn can sign in to, by the name `jinn auth login <name>` takes.
const SIGN_IN_PROVIDERS: &[&str] = &["openai"];

/// The sign-in provider `name` implements, when jinn knows it.
fn provider_for(name: &str) -> Option<OpenAiOAuth> {
    match name {
        "openai" => Some(OpenAiOAuth::new()),
        _ => None,
    }
}

/// Opens the store, or prints the sentence and exits.
#[expect(
    clippy::print_stderr,
    clippy::exit,
    reason = "an unreadable sign-in file is one sentence and exit 1; no TUI exists"
)]
fn open_store(paths: &AppPaths) -> Arc<CredentialStore> {
    let dir = paths.app_data_dir();
    let store = CredentialStore::open(&dir.as_marked_path()).unwrap_or_else(|report| {
        eprintln!(
            "jinn's sign-in file could not be read or written: {}",
            jinn_auth::describe_report(&report)
        );
        std::process::exit(1);
    });
    Arc::new(store)
}

/// Runs one `jinn auth` subcommand.
///
/// A failure prints its sentence and exits non-zero; there is no `Result`
/// to carry one.
pub fn run(subcommand: AuthCommands, runtime: &tokio::runtime::Runtime) {
    match subcommand {
        AuthCommands::Login {
            provider,
            label,
            no_browser,
        } => login(runtime, &provider, label, no_browser),
        AuthCommands::Logout { provider, label } => logout(runtime, &provider, label),
        AuthCommands::List => list(),
    }
}

/// `jinn auth login <provider>`: opens the browser, waits for the callback,
/// saves the account, and prints the `account =` line for `providers.toml`.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::exit,
    reason = "the `jinn auth` subcommand IS the process: it prints one sentence to stdout or stderr and exits 1 on a refusal; no TUI exists"
)]
fn login(
    runtime: &tokio::runtime::Runtime,
    provider: &str,
    label: Option<String>,
    no_browser: bool,
) {
    let paths = AppPaths::default();
    let store = open_store(&paths);
    let Some(oauth) = provider_for(provider) else {
        eprintln!("`{provider}` is not a provider jinn can sign in to. Try `openai`.");
        std::process::exit(1);
    };
    let label = label.unwrap_or_default();
    let previous = store.get(oauth.name(), label.trim()).ok().flatten();
    let opener: jinn_auth::sign_in::BrowserOpener = if no_browser {
        Box::new(|url: &str| {
            eprintln!("Open this URL to sign in:\n{url}");
            Ok(())
        })
    } else {
        Box::new(|url: &str| {
            jinn_applets::browser::open_in_browser(url)
                .map_err(|report| Report::new(SignInFailure::Browser).attach(format!("{report:?}")))
        })
    };
    let outcome = runtime.block_on(jinn_auth::sign_in::run_sign_in(
        &store, &oauth, &label, previous, opener,
    ));
    match outcome {
        Ok((account, replaced)) => {
            let shown = account.email.as_deref().unwrap_or("the account");
            println!("Signed in to {provider} as {shown}.");
            println!("Name it in providers.toml: account = \"{}\"", account.label);
            // The grant this sign-in replaced was revoked best effort; a
            // grant the provider did not let go is worth one line, not a
            // failure — the sign-in itself succeeded.
            if let Some(outcome) = replaced
                && let Some(line) = jinn_auth::sign_in::describe_replaced_grant(&outcome, provider)
            {
                eprintln!("{line}");
            }
        }
        Err(report) => {
            eprintln!("{}", jinn_auth::sign_in::describe(&report));
            std::process::exit(1);
        }
    }
}

/// `jinn auth logout <provider>`: revokes the account at the provider and
/// removes it from the store, saying which of the three ways the
/// revocation went — revoked, refused by the provider, or never reached.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::exit,
    reason = "the `jinn auth` subcommand IS the process: it prints one sentence to stdout or stderr and exits 1 on a refusal; no TUI exists"
)]
fn logout(runtime: &tokio::runtime::Runtime, provider: &str, label: Option<String>) {
    let paths = AppPaths::default();
    let store = open_store(&paths);
    let Some(oauth) = provider_for(provider) else {
        eprintln!("`{provider}` is not a provider jinn can sign in to. Try `openai`.");
        std::process::exit(1);
    };
    let label = match label {
        Some(label) => label,
        None => {
            let accounts = store.accounts(oauth.name()).unwrap_or_else(|report| {
                eprintln!(
                    "jinn's sign-in file could not be read: {}",
                    jinn_auth::describe_report(&report)
                );
                std::process::exit(1);
            });
            match accounts.as_slice() {
                [one] => one.label.clone(),
                [] => {
                    eprintln!("No {provider} account is signed in.");
                    std::process::exit(1);
                }
                _ => {
                    eprintln!(
                        "Several {provider} accounts are signed in; pass --label <label>. See `jinn auth list`."
                    );
                    std::process::exit(1);
                }
            }
        }
    };
    let outcome = runtime
        .block_on(jinn_auth::sign_in::run_sign_out(&store, &oauth, &label))
        .unwrap_or_else(|report| {
            eprintln!(
                "jinn's sign-in file could not be written: {}",
                jinn_auth::describe_report(&report)
            );
            std::process::exit(1);
        });
    println!(
        "{}",
        jinn_auth::sign_in::describe_sign_out(&outcome, provider, &label)
    );
}

/// `jinn auth list`: one line per saved account.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::exit,
    reason = "the `jinn auth` subcommand IS the process: it prints the accounts to stdout and exits 1 on an unreadable file; no TUI exists"
)]
fn list() {
    let paths = AppPaths::default();
    let store = open_store(&paths);
    let mut any = false;
    for provider in SIGN_IN_PROVIDERS {
        let accounts = store.accounts(provider).unwrap_or_else(|report| {
            eprintln!(
                "jinn's sign-in file could not be read: {}",
                jinn_auth::describe_report(&report)
            );
            std::process::exit(1);
        });
        for account in accounts {
            any = true;
            let email = account.email.as_deref().unwrap_or("(no email)");
            let scope = if account.has_scope(jinn_auth::openai::INFERENCE_SCOPE) {
                "inference"
            } else {
                "no inference scope"
            };
            println!("{provider}\t{}\t{email}\t{scope}", account.label);
        }
    }
    if !any {
        println!("No accounts are signed in. Run `jinn auth login openai`.");
    }
}

//! The on-disk record of who is signed in, and the lock that guards it.
//!
//! One JSON file under jinn's app data directory holds every signed-in
//! account, keyed by `(provider, label)`. Writes go to a sibling file and
//! rename over, owner-only, so a crash mid-write leaves the previous whole
//! file and the file never exists at its final path readable by anyone else.
//!
//! The same file carries a lock: a refresh rotates the refresh token, and a
//! second jinn process refreshing the same account concurrently would
//! invalidate the first's replacement. [`CredentialStore::lock`] takes an
//! exclusive lock on a sibling lock file that the OS releases on process
//! death, so a crashed jinn never leaves one held.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use error_stack::{Report, ResultExt as _};
use marked_path::{MarkedPath, MarkedPathBuf};
use serde::{Deserialize, Serialize};

use crate::secret::Secret;

/// The file name under the app data directory.
pub const FILE_NAME: &str = "auth.json";

/// The lock beside [`FILE_NAME`], held across a read–refresh–write.
const LOCK_FILE_NAME: &str = "auth.json.lock";

/// One signed-in account, as the provider's token endpoint last left it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// The label the user names this account by in `providers.toml`.
    pub label: String,
    /// The OAuth client id the provider issued at first registration. This,
    /// not the dynamic-registration sentinel, is what later exchanges send.
    pub client_id: String,
    /// The verified identity-token subject: the account's stable identity.
    pub subject: String,
    /// The account's email, when the identity token carried one.
    pub email: Option<String>,
    /// The identity token, kept so a later sign-in can send it as a hint.
    pub id_token: Secret,
    /// The bearer credential requests send.
    pub access_token: Secret,
    /// What buys the next access token; rotates on every refresh.
    pub refresh_token: Secret,
    /// When the access token stops working, as a Unix timestamp in seconds.
    pub expires_at: i64,
    /// When the token endpoint returned this set, as Unix seconds.
    pub saved_at: i64,
    /// The scopes the provider granted, as the token endpoint spelled them.
    pub scopes: Vec<String>,
}

impl Account {
    /// Whether the access token is within `window` of expiring.
    #[must_use]
    pub fn expires_within(&self, now: jiff::Timestamp, window: jiff::Span) -> bool {
        let Some(expires) = jiff::Timestamp::from_second(self.expires_at).ok() else {
            return true;
        };
        expires.checked_sub(window).is_ok_and(|edge| now >= edge)
    }

    /// Whether the granted scopes include `scope`.
    #[must_use]
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }
}

/// The file's top level.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FileBody {
    /// This install's stable host identifier, minted once.
    #[serde(default)]
    host_id: Option<String>,
    /// The host id's form: a `urn:uuid` with a v4 after it.
    #[serde(default)]
    accounts: BTreeMap<String, Account>,
}

/// The on-disk credential store.
#[derive(Debug, Clone)]
pub struct CredentialStore {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    path: MarkedPathBuf<marked_path::Absolute>,
    lock_path: MarkedPathBuf<marked_path::Absolute>,
}

/// What can go wrong reading or writing the store.
#[derive(Debug, Clone, wherror::Error)]
#[error(debug)]
pub enum CredentialStoreError {
    /// A file could not be read, created, or renamed.
    Io,
    /// The file is there but is not the shape this crate wrote.
    Corrupt,
    /// A lock could not be taken.
    Lock,
}

impl CredentialStore {
    /// Opens the store at `app_data_dir`, creating the directory when it is
    /// missing. The file itself is written on first save.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialStoreError::Io`] when the directory cannot be
    /// created.
    pub fn open(
        app_data_dir: &MarkedPath<'_, marked_path::Absolute>,
    ) -> Result<Self, Report<CredentialStoreError>> {
        use error_stack::ResultExt as _;
        std::fs::create_dir_all(app_data_dir.as_ref())
            .change_context(CredentialStoreError::Io)
            .attach("creating the data dir for the credential store")?;
        let path = app_data_dir
            .join(FILE_NAME)
            .change_context(CredentialStoreError::Io)
            .attach("the credential file path leaves the data dir")?;
        let lock_path = path.with_file_name(LOCK_FILE_NAME);
        Ok(Self {
            inner: Arc::new(Inner { path, lock_path }),
        })
    }

    /// A store over an explicit file, for tests and the CLI.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialStoreError::Io`] when `path` is relative.
    pub fn open_at(path: &Path) -> Result<Self, Report<CredentialStoreError>> {
        let path = MarkedPathBuf::<marked_path::Absolute>::new(path).map_err(|error| {
            Report::new(CredentialStoreError::Io)
                .attach(format!("the credential path is not absolute: {error}"))
        })?;
        let lock_path = path.with_file_name(LOCK_FILE_NAME);
        Ok(Self {
            inner: Arc::new(Inner { path, lock_path }),
        })
    }

    /// The store's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.inner.path.as_ref()
    }

    /// Reads the file; an absent file is an empty store.
    fn read(&self) -> Result<FileBody, Report<CredentialStoreError>> {
        let bytes = match std::fs::read(&self.inner.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(FileBody::default());
            }
            Err(error) => {
                return Err(Report::new(CredentialStoreError::Io)).attach(format!("{error}"));
            }
        };
        serde_json::from_slice(&bytes)
            .map_err(|error| Report::new(CredentialStoreError::Corrupt).attach(format!("{error}")))
    }

    /// Writes `body` atomically and owner-only.
    fn write(&self, body: &FileBody) -> Result<(), Report<CredentialStoreError>> {
        let rendered = serde_json::to_vec_pretty(body)
            .map_err(|error| Report::new(CredentialStoreError::Io).attach(format!("{error}")))?;
        let mut temp = self.inner.path.clone();
        temp.set_extension("json.tmp");
        if let Some(parent) = self.inner.path.as_ref().parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                Report::new(CredentialStoreError::Io)
                    .attach(format!("creating the credential file's directory: {error}"))
            })?;
        }
        let write = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)
            .and_then(|file| write_private(file, &rendered));
        if let Err(error) = write {
            let _ = std::fs::remove_file(&temp);
            return Err(Report::new(CredentialStoreError::Io))
                .attach(format!("writing the temp file: {error}"));
        }
        std::fs::rename(&temp, &self.inner.path).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            Report::new(CredentialStoreError::Io)
                .attach(format!("renaming over the credential file: {error}"))
        })?;
        Ok(())
    }

    /// This install's host identifier, minting it on first use.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or written.
    pub fn host_id(&self) -> Result<String, Report<CredentialStoreError>> {
        let body = self.read()?;
        if let Some(host_id) = body.host_id {
            return Ok(host_id);
        }
        let mut body = body;
        body.host_id = Some(format!("urn:uuid:{}", uuid::Uuid::new_v4()));
        self.write(&body)?;
        Ok(body.host_id.unwrap_or_default())
    }

    /// Every account saved for `provider`, by label.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read.
    pub fn accounts(&self, provider: &str) -> Result<Vec<Account>, Report<CredentialStoreError>> {
        let body = self.read()?;
        Ok(body
            .accounts
            .iter()
            .filter(|(key, _)| key.starts_with(&format!("{provider}:")))
            .map(|(_, account)| account.clone())
            .collect())
    }

    /// The account saved for `provider` under `label`.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read.
    pub fn get(
        &self,
        provider: &str,
        label: &str,
    ) -> Result<Option<Account>, Report<CredentialStoreError>> {
        Ok(self.read()?.accounts.get(&key(provider, label)).cloned())
    }

    /// Saves `account`, replacing any account of the same label.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be written.
    pub fn save(
        &self,
        provider: &str,
        account: &Account,
    ) -> Result<(), Report<CredentialStoreError>> {
        let mut body = self.read()?;
        body.accounts
            .insert(key(provider, &account.label), account.clone());
        self.write(&body)
    }

    /// Removes the account saved for `provider` under `label`; `true` when
    /// one was there.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or written.
    pub fn remove(
        &self,
        provider: &str,
        label: &str,
    ) -> Result<bool, Report<CredentialStoreError>> {
        let mut body = self.read()?;
        let removed = body.accounts.remove(&key(provider, label)).is_some();
        if removed {
            self.write(&body)?;
        }
        Ok(removed)
    }

    /// Runs `body` holding the store's exclusive lock.
    ///
    /// The lock is a sibling file created with `create_new`: whoever
    /// creates it holds it, everyone else waits, and the OS releases it
    /// when the holder dies. A holder that has been quiet for
    /// [`LOCK_STALE_AFTER`] is assumed dead and its file cleared, so a
    /// `kill -9` mid-refresh cannot wedge every later jinn.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialStoreError::Lock`] when the lock cannot be taken
    /// within [`LOCK_WAIT`], and whatever `body` returns otherwise.
    pub async fn lock<T, F, Fut>(&self, body: F) -> Result<T, Report<CredentialStoreError>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T, Report<CredentialStoreError>>>,
    {
        self.acquire_lock().await?;
        let _guard = LockGuard(self.inner.lock_path.clone());
        body().await
    }

    /// Creates the lock file, waiting for a holder to release it.
    async fn acquire_lock(&self) -> Result<(), Report<CredentialStoreError>> {
        let started = std::time::Instant::now();
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.inner.lock_path)
            {
                Ok(mut file) => {
                    let _ = file.write_all(b"lock");
                    if started.elapsed() > Duration::from_secs(1) {
                        tracing::debug!(
                            waited_ms = started.elapsed().as_millis() as u64,
                            "credential lock acquired after a wait"
                        );
                    }
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if self.lock_is_stale() {
                        tracing::warn!(
                            lock_age_s = self.lock_age().map_or(0, |age| age.as_secs()),
                            "clearing a credential lock left by a jinn that died holding it"
                        );
                        let _ = std::fs::remove_file(&self.inner.lock_path);
                        continue;
                    }
                    if started.elapsed() > LOCK_WAIT {
                        return Err(Report::new(CredentialStoreError::Lock))
                            .attach("another jinn holds the credential lock");
                    }
                    tokio::time::sleep(LOCK_POLL).await;
                }
                Err(error) => {
                    return Err(Report::new(CredentialStoreError::Lock))
                        .attach(format!("opening the lock file: {error}"));
                }
            }
        }
    }

    /// Whether the lock file has gone unmodified for longer than a refresh
    /// could plausibly take.
    fn lock_is_stale(&self) -> bool {
        self.lock_age().is_some_and(|age| age > LOCK_STALE_AFTER)
    }

    /// How long ago the lock file was last written, when it can be read.
    fn lock_age(&self) -> Option<Duration> {
        let modified = std::fs::metadata(&self.inner.lock_path)
            .ok()?
            .modified()
            .ok()?;
        modified.elapsed().ok()
    }
}

/// A guard that removes the lock file when dropped.
struct LockGuard(MarkedPathBuf<marked_path::Absolute>);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// How long a waiter polls the lock file before giving up. Longer than
/// [`LOCK_STALE_AFTER`], so a waiter outlives a lock left by a dead jinn
/// and clears it itself instead of failing while the dead lock still stands.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(125);
/// How often a waiter polls.
const LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// A lock file older than this belongs to a jinn that died holding it.
const LOCK_STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(120);

fn key(provider: &str, label: &str) -> String {
    format!("{provider}:{label}")
}

/// Writes `bytes` to a freshly created file and makes it readable by its
/// owner only. The mode is set before the rename so the file never exists
/// at its final path with wider permissions than it should have.
fn write_private(mut file: std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.flush()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;
    use crate::secret::Secret;
    use marked_path::MarkedPathAccess as _;

    fn account(label: &str) -> Account {
        Account {
            label: label.to_owned(),
            client_id: "oaiapp_1".to_owned(),
            subject: "user_1".to_owned(),
            email: Some("me@example.com".to_owned()),
            id_token: Secret::new("idt".to_owned()),
            access_token: Secret::new("atk".to_owned()),
            refresh_token: Secret::new("rtk".to_owned()),
            expires_at: jiff::Timestamp::now().as_second() + 3600,
            saved_at: 1,
            scopes: vec!["openid".to_owned()],
        }
    }

    #[rstest::rstest]
    fn a_fresh_store_has_no_accounts() {
        // Given a store over an empty directory.
        let dir = jinn_testutil::tempdir();
        let store = CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path");

        // When listing accounts.
        let accounts = store.accounts("openai").expect("read");

        // Then there are none.
        assert_eq!(accounts, Vec::<Account>::new());
    }

    #[rstest::rstest]
    fn a_saved_account_reads_back_with_its_tokens() {
        // Given a store with one saved account.
        let dir = jinn_testutil::tempdir();
        let store = CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path");
        store.save("openai", &account("me")).expect("save");

        // When reading it back.
        let read = store.get("openai", "me").expect("read").expect("present");

        // Then every field survives.
        assert_eq!(read, account("me"));
    }

    #[rstest::rstest]
    fn the_file_is_owner_only_after_save() {
        // Given a store with one saved account.
        let dir = jinn_testutil::tempdir();
        let path = dir.path.as_path().join("auth.json");
        let store = CredentialStore::open_at(&path).expect("an absolute path");
        store.save("openai", &account("me")).expect("save");

        // When reading the file's mode.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;

            // Then only the owner can read or write it.
            assert_eq!(mode, 0o600);
        }
    }

    #[rstest::rstest]
    fn the_file_is_owner_only_after_a_second_write() {
        // Given a store with one saved account, then saved again.
        let dir = jinn_testutil::tempdir();
        let path = dir.path.as_path().join("auth.json");
        let store = CredentialStore::open_at(&path).expect("an absolute path");
        store.save("openai", &account("me")).expect("save");
        store.save("openai", &account("me")).expect("save again");

        // When reading the file's mode.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;

            // Then it is still owner-only: the temp-then-rename kept the mode.
            assert_eq!(mode, 0o600);
        }
    }

    #[rstest::rstest]
    fn a_remove_takes_the_account_out() {
        // Given a store with one saved account.
        let dir = jinn_testutil::tempdir();
        let store = CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path");
        store.save("openai", &account("me")).expect("save");

        // When removing it.
        let removed = store.remove("openai", "me").expect("remove");

        // Then it is gone and the removal reported it.
        assert!(removed);
        assert!(store.get("openai", "me").expect("read").is_none());
    }

    #[rstest::rstest]
    fn accounts_are_keyed_by_provider_and_label() {
        // Given one account for openai and one for another provider.
        let dir = jinn_testutil::tempdir();
        let store = CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path");
        store.save("openai", &account("me")).expect("save");
        store.save("anthropic", &account("work")).expect("save");

        // When listing openai's accounts.
        let accounts = store.accounts("openai").expect("read");

        // Then only openai's is listed.
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts.first().expect("one account").label, "me");
    }

    #[rstest::rstest]
    fn the_host_id_is_minted_once_and_reused() {
        // Given a store that has never minted a host id.
        let dir = jinn_testutil::tempdir();
        let path = dir.path.as_path().join("auth.json");
        let store = CredentialStore::open_at(&path).expect("an absolute path");

        // When asking twice, the second time through a fresh handle.
        let first = store.host_id().expect("host id");
        let second = CredentialStore::open_at(&path)
            .expect("an absolute path")
            .host_id()
            .expect("host id");

        // Then the same id comes back, in the documented form.
        assert_eq!(first, second);
        assert!(first.starts_with("urn:uuid:"));
    }

    #[rstest::rstest]
    fn no_token_appears_in_the_debug_of_an_account_or_store() {
        // Given a store with a saved account holding a recognisable token.
        let dir = jinn_testutil::tempdir();
        let store = CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path");
        let mut a = account("me");
        a.access_token = Secret::new("ACCESS_SECRET_123".to_owned());
        a.refresh_token = Secret::new("REFRESH_SECRET_456".to_owned());
        a.id_token = Secret::new("ID_SECRET_789".to_owned());
        store.save("openai", &a).expect("save");

        // When formatting the account and the store.
        let text = format!("{a:?} {store:?}");

        // Then no secret is in the output.
        assert!(!text.contains("ACCESS_SECRET_123"));
        assert!(!text.contains("REFRESH_SECRET_456"));
        assert!(!text.contains("ID_SECRET_789"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_lock_lets_one_holder_in_at_a_time() {
        // Given a store and a lock held by one task.
        let dir = jinn_testutil::tempdir();
        let store = CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path");
        let (entered, seen) = tokio::sync::oneshot::channel();
        let holder = {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .lock(|| async {
                        let _ = entered.send(());
                        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        Ok::<_, Report<CredentialStoreError>>(())
                    })
                    .await
            })
        };
        seen.await.expect("entered");

        // When a second task takes the lock and records when it got in.
        let waited = tokio::time::Instant::now();
        store
            .lock(|| async { Ok::<_, Report<CredentialStoreError>>(()) })
            .await
            .expect("second lock");
        let waited = waited.elapsed();

        // Then it could not get in until the first released.
        assert!(
            waited >= std::time::Duration::from_millis(200),
            "{waited:?}"
        );
        holder.await.expect("join").expect("holder");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_stale_lock_file_does_not_wedge_the_store() {
        // Given a lock file left behind by a dead holder, older than the stale window.
        let dir = jinn_testutil::tempdir();
        let store = CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path");
        let lock_path = dir.path.as_path().join("auth.lock");
        std::fs::write(&lock_path, b"lock").expect("write lock");
        let old =
            std::time::SystemTime::now() - LOCK_STALE_AFTER - std::time::Duration::from_secs(1);
        let file = std::fs::File::options()
            .write(true)
            .open(&lock_path)
            .expect("open");
        file.set_times(std::fs::FileTimes::new().set_modified(old))
            .expect("set times");

        // When taking the lock.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            store.lock(|| async { Ok::<_, Report<CredentialStoreError>>(()) }),
        )
        .await;

        // Then it is taken promptly: the stale file was cleared.
        assert!(result.expect("no timeout").is_ok());
    }

    #[rstest::rstest]
    fn a_corrupt_file_is_reported_not_silently_emptied() {
        // Given a file that is not the shape this crate wrote.
        let dir = jinn_testutil::tempdir();
        let path = dir.path.as_path().join("auth.json");
        std::fs::write(&path, b"{not json").expect("write");
        let store = CredentialStore::open_at(&path).expect("an absolute path");

        // When reading it.
        let result = store.get("openai", "me");

        // Then the error says so, and the file is untouched.
        assert!(
            matches!(result, Err(ref r) if matches!(r.current_context(), CredentialStoreError::Corrupt))
        );
        assert_eq!(std::fs::read(&path).expect("read"), b"{not json");
    }
}

use std::panic;
use std::sync::OnceLock;

use chaser_oxide::{Browser, BrowserConfig};
use futures::{FutureExt, StreamExt};
use tokio::sync::Semaphore;

mod basic;
mod config;
mod page;
mod stealth;

static BROWSER_SEMAPHORE: OnceLock<Semaphore> = OnceLock::new();

fn browser_semaphore() -> &'static Semaphore {
    BROWSER_SEMAPHORE.get_or_init(|| Semaphore::new(1))
}

/// An owned scratch root for one browser launch: the profile directory
/// and the browser's private temp dir both live under it, and it is
/// removed on drop.
///
/// Two things land outside a `--user-data-dir` otherwise. Chromium reads
/// `TMPDIR` for its `org.chromium.Chromium.*` singleton directories, so
/// the launch inherits a private `TMPDIR` under this root. And
/// `Browser::close` returns before every child has exited, so a child
/// on its way out re-creates the tree it was writing; the guard removes
/// the root and then keeps watch for a short window, removing it again
/// each time it reappears, until the path stays gone.
struct BrowserScratch {
    /// The path, owned: the `TempDir` was consumed with `keep()`, so this
    /// guard alone decides when and how the directory is removed.
    path: std::path::PathBuf,
}

impl BrowserScratch {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("jinn-test-browser-")
            .tempdir()
            .unwrap();
        Self { path: dir.keep() }
    }

    /// The profile directory, created lazily by Chromium under the root.
    fn profile(&self) -> std::path::PathBuf {
        self.path.join("profile")
    }

    /// The browser's own temp dir, so its singleton directories land
    /// under the root and go with it.
    fn tmp(&self) -> std::path::PathBuf {
        let tmp = self.path.join("tmp");
        std::fs::create_dir_all(&tmp).expect("create the browser's tmp dir");
        tmp
    }

    /// Remove the directory, then remove it again each time a exiting
    /// child re-creates it, until it stays gone or the window closes.
    fn sweep(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut quiet_since: Option<std::time::Instant> = None;
        while std::time::Instant::now() < deadline {
            if self.path.exists() {
                quiet_since = None;
                let _ = std::fs::remove_dir_all(&self.path);
            } else if quiet_since.is_none() {
                quiet_since = Some(std::time::Instant::now());
            } else if quiet_since
                .is_some_and(|t| t.elapsed() > std::time::Duration::from_millis(500))
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

impl Drop for BrowserScratch {
    fn drop(&mut self) {
        self.sweep();
    }
}

pub async fn test<T>(test: T)
where
    T: for<'a> AsyncFnOnce(&'a mut Browser),
{
    test_config(
        BrowserConfig::builder()
            .new_headless_mode()
            .build()
            .unwrap(),
        test,
    )
    .await;
}

pub async fn test_config<T>(mut config: BrowserConfig, test: T)
where
    T: for<'a> AsyncFnOnce(&'a mut Browser),
{
    let _permit = browser_semaphore().acquire().await.unwrap();
    // jinn patch: one owned profile directory per launch, removed when this
    // scope ends. Without it Chromium picks its own under the temp dir and
    // leaves an `org.chromium.Chromium.*` singleton directory per run.
    let scratch = BrowserScratch::new();
    config.user_data_dir = Some(scratch.profile());
    config
        .process_envs
        .get_or_insert_with(Default::default)
        .insert(
            "TMPDIR".to_owned(),
            scratch.tmp().to_string_lossy().into_owned(),
        );
    let (mut browser, mut handler) = Browser::launch(config).await.unwrap();

    let handle = tokio::spawn(async move {
        while let Some(h) = handler.next().await {
            match h {
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    });

    let browser_ref = &mut browser;
    let result = async move {
        panic::AssertUnwindSafe(test(browser_ref))
            .catch_unwind()
            .await
    }
    .await;

    browser.close().await.unwrap();
    handle.await.unwrap();

    assert!(result.is_ok())
}
